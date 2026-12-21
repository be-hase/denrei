//! Attempts end to end: two instances in one process on the loopback interface, which only a
//! test configuration can enable.

use std::collections::VecDeque;
use std::net::{SocketAddr, UdpSocket};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use denrei_proto::rtc::{FLAG_FIRST, Ice};

use crate::config::TestOptions;
use crate::guard::{BUDGET_PER_MINUTE, Dropped, Verdict};
use crate::{AttemptId, Config, Error, Event, EventKind, Reason, Role, Rtc};

const WAIT: Duration = Duration::from_secs(10);
/// How long a test waits for an event or a probe's answer before it fails: well past every
/// deadline, as a debug build on a loaded machine can be slow to move megabytes.
const EVENT_WAIT: Duration = Duration::from_secs(60);

pub(crate) fn test_config() -> Config {
    Config {
        stun: Vec::new(),
        interfaces: Some(vec!["lo0".into()]),
        port_mapping: false,
        test: TestOptions {
            allow_unsignaled_classes_for_tests: true,
            ice_controlling: None,
            port_mapping_gateway: None,
        },
        #[cfg(feature = "e2e-unsignaled-classes")]
        e2e_allow_unsignaled_classes: false,
    }
}

pub(crate) struct Side {
    pub rtc: Rtc,
    rx: Receiver<Event>,
    held: VecDeque<Event>,
}

impl Side {
    pub fn new(config: Config) -> Side {
        let (rtc, rx) = Rtc::new(config).unwrap();
        Side {
            rtc,
            rx,
            held: VecDeque::new(),
        }
    }

    /// The next event for `attempt` that `pick` accepts. Other events are kept for later
    /// waits, in order; a `closed` nobody waits for fails the test.
    #[track_caller]
    pub fn wait<T>(
        &mut self,
        attempt: AttemptId,
        mut pick: impl FnMut(&EventKind) -> Option<T>,
    ) -> T {
        let deadline = Instant::now() + EVENT_WAIT;
        if let Some(pos) = self
            .held
            .iter()
            .position(|e| e.attempt == attempt && pick(&e.kind).is_some())
        {
            let e = self.held.remove(pos).unwrap();
            return pick(&e.kind).unwrap();
        }
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(e) if e.attempt == attempt => {
                    if let Some(t) = pick(&e.kind) {
                        return t;
                    }
                    if let EventKind::Closed { reason, detail } = &e.kind {
                        panic!("attempt {attempt} closed early: {reason:?} {detail}");
                    }
                    self.held.push_back(e);
                }
                Ok(e) => self.held.push_back(e),
                Err(RecvTimeoutError::Timeout) => {
                    let held: Vec<String> = self
                        .held
                        .iter()
                        .map(|e| match &e.kind {
                            EventKind::Frame(f) => format!("{} frame {}", e.attempt, f.len()),
                            k => format!("{} {k:?}", e.attempt),
                        })
                        .collect();
                    panic!("timed out waiting on {attempt}; held: {held:?}")
                }
                Err(RecvTimeoutError::Disconnected) => panic!("instance gone"),
            }
        }
    }

    #[track_caller]
    pub fn gathered(&mut self, a: AttemptId) -> Ice {
        let json = self.wait(a, |k| match k {
            EventKind::Gathered(j) => Some(j.clone()),
            _ => None,
        });
        Ice::parse(json.as_bytes()).unwrap()
    }

    #[track_caller]
    pub fn open(&mut self, a: AttemptId) -> String {
        self.wait(a, |k| match k {
            EventKind::Open(p) => Some(p.clone()),
            _ => None,
        })
    }

    #[track_caller]
    pub fn closed(&mut self, a: AttemptId) -> (Reason, String) {
        self.wait(a, |k| match k {
            EventKind::Closed { reason, detail } => Some((*reason, detail.clone())),
            _ => None,
        })
    }

    #[track_caller]
    pub fn frame(&mut self, a: AttemptId) -> Vec<u8> {
        self.wait(a, |k| match k {
            EventKind::Frame(f) => Some(f.clone()),
            _ => None,
        })
    }
}

fn pair(device: Config, host: Config) -> (Side, Side) {
    (Side::new(device), Side::new(host))
}

/// The device offers, the host answers, and both channels open.
fn connect(dev: &mut Side, host: &mut Side) -> (AttemptId, AttemptId) {
    let d = dev.rtc.begin(Role::Device, WAIT).unwrap();
    let offer = dev.gathered(d);
    let h = host.rtc.begin(Role::Host, WAIT).unwrap();
    host.rtc.apply_remote(h, &offer, WAIT).unwrap();
    let answer = host.gathered(h);
    dev.rtc.apply_remote(d, &answer, WAIT).unwrap();
    let p = dev.open(d);
    assert!(p.starts_with("host "), "{p}");
    host.open(h);
    (d, h)
}

fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

#[test]
fn loopback_frames_both_ways() {
    let (mut dev, mut host) = pair(test_config(), test_config());
    let (d, h) = connect(&mut dev, &mut host);
    let sizes = [
        0,
        1,
        65534,
        65535,
        65536,
        131070,
        131071,
        300_000,
        512 * 1024,
    ];
    for (i, &n) in sizes.iter().enumerate() {
        dev.rtc.send(d, pattern(n, i as u8)).unwrap();
        host.rtc.send(h, pattern(n, 100 + i as u8)).unwrap();
    }
    for (i, &n) in sizes.iter().enumerate() {
        assert_eq!(
            host.frame(h),
            pattern(n, i as u8),
            "device -> host, {n} bytes"
        );
        host.rtc.consumed(h, 1).unwrap();
        assert_eq!(
            dev.frame(d),
            pattern(n, 100 + i as u8),
            "host -> device, {n} bytes"
        );
        dev.rtc.consumed(d, 1).unwrap();
    }
    let total = sizes.len() as u64;
    dev.wait(d, |k| {
        matches!(k, EventKind::Written(n) if *n == total).then_some(())
    });
    // More frames than the receive bound, in windows the way the channel's acknowledgements
    // pace them: what the caller consumes no longer counts.
    for round in 0..6u32 {
        for i in 0..200u32 {
            dev.rtc
                .send(d, (round * 1000 + i).to_be_bytes().to_vec())
                .unwrap();
        }
        for i in 0..200u32 {
            assert_eq!(host.frame(h), (round * 1000 + i).to_be_bytes());
            host.rtc.consumed(h, 1).unwrap();
        }
    }
    dev.rtc.close(d).unwrap();
    assert_eq!(dev.closed(d).0, Reason::Local);
    assert_eq!(host.closed(h).0, Reason::PeerClosed);
    assert_eq!(dev.rtc.send(d, vec![]), Err(Error::Closed));
    assert_eq!(dev.rtc.close(d), Err(Error::Closed));
}

#[test]
fn both_sides_start_controlling() {
    let mut host_cfg = test_config();
    host_cfg.test.ice_controlling = Some(true);
    let (mut dev, mut host) = pair(test_config(), host_cfg);
    // The conflict is resolved by ICE; DTLS and SCTP keep the device as the client, so the
    // channel opens and carries frames.
    let (d, h) = connect(&mut dev, &mut host);
    dev.rtc.send(d, b"m1".to_vec()).unwrap();
    assert_eq!(host.frame(h), b"m1");
}

#[test]
fn wrong_fingerprint_fails() {
    let (mut dev, mut host) = pair(test_config(), test_config());
    let d = dev.rtc.begin(Role::Device, WAIT).unwrap();
    let offer = dev.gathered(d);
    let h = host.rtc.begin(Role::Host, WAIT).unwrap();
    host.rtc.apply_remote(h, &offer, WAIT).unwrap();
    let mut answer = host.gathered(h);
    answer.fingerprint[0] ^= 1;
    dev.rtc.apply_remote(d, &answer, WAIT).unwrap();
    let (reason, detail) = dev.closed(d);
    assert_eq!(reason, Reason::Fingerprint, "{detail}");
}

/// The host checks the device's certificate too: an offer whose fingerprint isn't the
/// device's own closes the host's attempt rather than open it.
#[test]
fn wrong_device_fingerprint_fails_at_the_host() {
    let (mut dev, mut host) = pair(test_config(), test_config());
    let d = dev.rtc.begin(Role::Device, WAIT).unwrap();
    let mut offer = dev.gathered(d);
    offer.fingerprint[0] ^= 1;
    let h = host.rtc.begin(Role::Host, WAIT).unwrap();
    host.rtc.apply_remote(h, &offer, WAIT).unwrap();
    let answer = host.gathered(h);
    dev.rtc.apply_remote(d, &answer, WAIT).unwrap();
    let (reason, detail) = host.closed(h);
    assert_eq!(reason, Reason::Fingerprint, "{detail}");
    // Nor was it open before.
    assert!(
        !host
            .held
            .iter()
            .any(|e| e.attempt == h && matches!(e.kind, EventKind::Open(_)))
    );
}

#[test]
fn datagrams_from_unvalidated_sources_never_reach_dtls() {
    let (mut dev, mut host) = pair(test_config(), test_config());
    let d = dev.rtc.begin(Role::Device, WAIT).unwrap();
    let offer = dev.gathered(d);
    let h = host.rtc.begin(Role::Host, WAIT).unwrap();
    host.rtc.apply_remote(h, &offer, WAIT).unwrap();
    let answer = host.gathered(h);
    let targets: Vec<SocketAddr> = offer
        .usable_candidates(true)
        .into_iter()
        .chain(answer.usable_candidates(true))
        .map(|c| c.addr)
        .collect();
    // Plaintext DTLS alerts, fatal and close_notify, from sockets that never ran a check,
    // before and during both handshakes.
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let spray = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let v4 = UdpSocket::bind("127.0.0.1:0").unwrap();
            let v6 = UdpSocket::bind("[::1]:0").unwrap();
            let alerts: [&[u8]; 2] = [
                &[21, 0xfe, 0xfd, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 2, 40],
                &[21, 0xfe, 0xfd, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 1, 0],
            ];
            let mut sent = 0;
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                for t in &targets {
                    let s = if t.is_ipv6() { &v6 } else { &v4 };
                    for a in alerts {
                        let _ = s.send_to(a, t);
                        sent += 1;
                    }
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            sent
        })
    };
    std::thread::sleep(Duration::from_millis(200));
    dev.rtc.apply_remote(d, &answer, WAIT).unwrap();
    dev.open(d);
    host.open(h);
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(spray.join().unwrap() > 100);
    dev.rtc.send(d, b"still here".to_vec()).unwrap();
    assert_eq!(host.frame(h), b"still here");
}

/// The attempt's `open_by`, read on the worker thread after the commands sent before it.
fn open_by(side: &Side, a: AttemptId) -> Instant {
    let (tx, rx) = std::sync::mpsc::channel();
    side.rtc
        .shared()
        .probe(move |w| {
            let _ = tx.send(w.attempts.get(&a).map(|a| a.test_open_by()));
        })
        .unwrap();
    rx.recv_timeout(EVENT_WAIT)
        .unwrap()
        .expect("the attempt is open")
}

/// Lets the worker reach `at` for `a`, whatever the clock says, as a late step would.
fn step_at(side: &Side, a: AttemptId, at: Instant) {
    side.rtc
        .shared()
        .probe(move |w| w.with_attempt_at(a, at, |_, _| {}))
        .unwrap();
}

#[test]
fn deadlines() {
    let mut dev = Side::new(test_config());
    // No answer: the worker's own timer closes the attempt.
    let t = Instant::now();
    let a = dev
        .rtc
        .begin(Role::Device, Duration::from_millis(300))
        .unwrap();
    let (reason, detail) = dev.closed(a);
    assert_eq!(reason, Reason::NotConnected);
    assert!(detail.contains("never arrived"), "{detail}");
    assert!(t.elapsed() >= Duration::from_millis(300));
    // The rest read `open_by` and step the attempt to it, so a slow worker changes nothing:
    // an `apply_remote` it took after a short deadline would find the attempt closed.
    // `apply_remote` can't extend the deadline...
    let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    let ice = Ice {
        ufrag: "abcd".into(),
        pwd: "abcdefghijklmnopqrstuv".into(),
        fingerprint: [1; 32],
        candidates: vec![format!("1 1 2130706431 127.0.0.1 {port} host")],
    };
    let a = dev.rtc.begin(Role::Device, WAIT).unwrap();
    let begun = Instant::now();
    dev.rtc
        .apply_remote(a, &ice, Duration::from_secs(30))
        .unwrap();
    let by = open_by(&dev, a);
    assert!(by <= begun + WAIT, "{:?} late", by - begun);
    step_at(&dev, a, by);
    let (reason, detail) = dev.closed(a);
    assert_eq!(reason, Reason::NotConnected);
    assert!(detail.contains("no candidate pair answered"), "{detail}");
    // ...only make it earlier.
    let a = dev.rtc.begin(Role::Host, Duration::from_secs(30)).unwrap();
    dev.rtc.apply_remote(a, &ice, WAIT).unwrap();
    let applied = Instant::now();
    let by = open_by(&dev, a);
    assert!(by <= applied + WAIT, "{:?} late", by - applied);
    step_at(&dev, a, by);
    let (reason, detail) = dev.closed(a);
    assert_eq!(reason, Reason::NotConnected);
    assert!(detail.contains("no candidate pair answered"), "{detail}");
    // No family in common.
    let a = dev.rtc.begin(Role::Host, WAIT).unwrap();
    let none = Ice {
        candidates: vec![],
        ..ice
    };
    dev.rtc
        .apply_remote(a, &none, Duration::from_secs(30))
        .unwrap();
    step_at(&dev, a, open_by(&dev, a));
    let (reason, detail) = dev.closed(a);
    assert_eq!(reason, Reason::NotConnected);
    assert!(detail.contains("no address family in common"), "{detail}");
    assert!(detail.contains("the peer none"), "{detail}");
}

#[test]
fn argument_and_state_checks() {
    let mut dev = Side::new(test_config());
    let a = dev.rtc.begin(Role::Device, WAIT).unwrap();
    let good = dev.gathered(a);
    let bad = Ice {
        ufrag: "x".into(),
        ..good.clone()
    };
    assert_eq!(dev.rtc.apply_remote(a, &bad, WAIT), Err(Error::Invalid));
    let too_many = Ice {
        candidates: vec!["1 1 1 8.8.8.8 1 host".into(); 9],
        ..good.clone()
    };
    assert_eq!(
        dev.rtc.apply_remote(a, &too_many, WAIT),
        Err(Error::Invalid)
    );
    assert_eq!(dev.rtc.send(a, vec![1]), Err(Error::Refused), "not open");
    assert_eq!(
        dev.rtc.send(a, vec![0; 512 * 1024 + 1]),
        Err(Error::Invalid)
    );
    let peer = Ice {
        candidates: vec![],
        ..good.clone()
    };
    dev.rtc.apply_remote(a, &peer, WAIT).unwrap();
    assert_eq!(dev.rtc.apply_remote(a, &peer, WAIT), Err(Error::Refused));
    assert_eq!(dev.rtc.close(999_999_999), Err(Error::Closed));
    assert_eq!(dev.rtc.consumed(999_999_999, 1), Err(Error::Closed));
    dev.rtc.close(a).unwrap();
    assert_eq!(dev.closed(a).0, Reason::Local);
}

#[test]
fn unconsumed_frames_are_flooding() {
    let (mut dev, mut host) = pair(test_config(), test_config());
    let (d, h) = connect(&mut dev, &mut host);
    for i in 0..300u32 {
        host.rtc.send(h, i.to_be_bytes().to_vec()).unwrap();
    }
    let (reason, _) = dev.wait(d, |k| match k {
        EventKind::Closed { reason, detail } => Some((*reason, detail.clone())),
        _ => None,
    });
    assert_eq!(reason, Reason::Flooding);
    assert_eq!(host.closed(h).0, Reason::PeerClosed);
}

#[test]
fn unconsumed_bytes_are_flooding() {
    let (mut dev, mut host) = pair(test_config(), test_config());
    let (d, h) = connect(&mut dev, &mut host);
    for _ in 0..9 {
        host.rtc.send(h, vec![7; 512 * 1024]).unwrap();
    }
    let reason = dev.wait(d, |k| match k {
        EventKind::Closed { reason, .. } => Some(*reason),
        _ => None,
    });
    assert_eq!(reason, Reason::Flooding);
}

#[test]
fn send_queue_full_closes() {
    let (mut dev, mut host) = pair(test_config(), test_config());
    let (d, _h) = connect(&mut dev, &mut host);
    // Queue more frames than fit, with no I/O in between.
    dev.rtc
        .shared()
        .probe(move |w| {
            w.with_attempt(d, |a, ctx| {
                for _ in 0..400 {
                    a.send(ctx, vec![0; 64 * 1024]);
                }
            })
        })
        .unwrap();
    let reason = dev.wait(d, |k| match k {
        EventKind::Closed { reason, .. } => Some(*reason),
        _ => None,
    });
    assert_eq!(reason, Reason::SendQueueFull);
}

#[test]
fn sctp_message_limit_is_65536() {
    let (mut dev, mut host) = pair(test_config(), test_config());
    let (d, h) = connect(&mut dev, &mut host);
    let (tx, rx) = std::sync::mpsc::channel();
    dev.rtc
        .shared()
        .probe(move |w| {
            w.with_attempt(d, |a, ctx| {
                let (rtc, chan) = a.test_rtc();
                let mut ch = rtc.channel(chan.unwrap()).unwrap();
                let too_big = ch.write(true, &vec![FLAG_FIRST; 65537]);
                let mut max = vec![0u8; 65536];
                max[0] = FLAG_FIRST;
                let fits = ch.write(true, &max);
                let _ = tx.send((too_big.is_err(), fits.ok()));
                a.drain(ctx);
            })
        })
        .unwrap();
    assert_eq!(rx.recv_timeout(EVENT_WAIT).unwrap(), (true, Some(true)));
    assert_eq!(host.frame(h).len(), 65535);
}

#[test]
fn open_channel_is_outside_the_budget_for_dtls_only() {
    let (mut dev, mut host) = pair(test_config(), test_config());
    let (d, h) = connect(&mut dev, &mut host);
    let (tx, rx) = std::sync::mpsc::channel();
    dev.rtc
        .shared()
        .probe(move |w| {
            let now = Instant::now();
            for ip in ["127.0.0.1", "::1"] {
                for _ in 0..BUDGET_PER_MINUTE {
                    w.budget.allow(ip.parse().unwrap(), now);
                }
            }
            let budget = &mut w.budget;
            let a = w.attempts.get_mut(&d).unwrap();
            let l: SocketAddr = a.socks[0].local;
            let r: SocketAddr = SocketAddr::new(l.ip(), 9);
            let stun = crate::stun::binding_request([1; 12]);
            let v = a.test_guard_mut().outbound(l, r, &stun, now, budget);
            let _ = tx.send(v);
        })
        .unwrap();
    assert_eq!(
        rx.recv_timeout(EVENT_WAIT).unwrap(),
        Verdict::Drop(Dropped::Budget)
    );
    // DTLS still flows on the open channel.
    for i in 0..40u8 {
        dev.rtc.send(d, vec![i; 60_000]).unwrap();
    }
    for i in 0..40u8 {
        assert_eq!(host.frame(h), vec![i; 60_000]);
        host.rtc.consumed(h, 1).unwrap();
    }
}

#[test]
fn gathers_server_reflexive_candidates() {
    // A STUN server on loopback: it first answers with a wrong transaction id, then right.
    let server = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    let mapped: SocketAddr = "8.8.4.4:4242".parse().unwrap();
    std::thread::spawn(move || {
        let mut buf = [0u8; 1500];
        for _ in 0..8 {
            let Ok((n, from)) = server.recv_from(&mut buf) else {
                return;
            };
            let Some((_, id)) = crate::stun::header(&buf[..n]) else {
                continue;
            };
            let mut wrong = id;
            wrong[0] ^= 1;
            let _ = server.send_to(&crate::stun::binding_success(wrong, mapped), from);
            let _ = server.send_to(&crate::stun::binding_success(id, mapped), from);
        }
    });
    let mut cfg = test_config();
    cfg.stun = vec![crate::StunServer::parse(&format!("stun:127.0.0.1:{port}")).unwrap()];
    let mut dev = Side::new(cfg);
    let t = Instant::now();
    let a = dev.rtc.begin(Role::Device, WAIT).unwrap();
    let ice = dev.gathered(a);
    // The IPv6 socket has no server of its family, and the IPv4 one got its answer: gathering
    // ends before the 2 s limit.
    assert!(
        t.elapsed() < Duration::from_millis(1500),
        "{:?}",
        t.elapsed()
    );
    assert!(
        ice.candidates[0].ends_with(" 8.8.4.4 4242 srflx"),
        "{:?}",
        ice.candidates
    );
    assert!(ice.candidates.iter().any(|c| c.contains(" 127.0.0.1 ")));
    assert!(ice.candidates.iter().any(|c| c.contains(" ::1 ")));
}

#[test]
fn gathering_ends_soon_after_the_first_server_reflexive_candidate() {
    // The IPv4 server answers; the IPv6 one never does.
    let server = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    let silent = UdpSocket::bind("[::1]:0").unwrap();
    let silent_port = silent.local_addr().unwrap().port();
    let mapped: SocketAddr = "8.8.4.4:4242".parse().unwrap();
    server
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    std::thread::spawn(move || {
        let mut buf = [0u8; 1500];
        while let Ok((n, from)) = server.recv_from(&mut buf) {
            if let Some((_, id)) = crate::stun::header(&buf[..n]) {
                let _ = server.send_to(&crate::stun::binding_success(id, mapped), from);
            }
        }
    });
    let mut cfg = test_config();
    cfg.stun = vec![
        crate::StunServer::parse(&format!("stun:127.0.0.1:{port}")).unwrap(),
        crate::StunServer::parse(&format!("stun:[::1]:{silent_port}")).unwrap(),
    ];
    let mut dev = Side::new(cfg);
    let t = Instant::now();
    let a = dev.rtc.begin(Role::Device, WAIT).unwrap();
    let ice = dev.gathered(a);
    let took = t.elapsed();
    // Not the 1.75 s of the IPv6 socket's retransmits, nor the 2 s limit.
    assert!(
        took >= crate::attempt::GATHER_GRACE && took < Duration::from_millis(1000),
        "{took:?}"
    );
    assert!(
        ice.candidates[0].ends_with(" 8.8.4.4 4242 srflx"),
        "{:?}",
        ice.candidates
    );
    assert!(ice.candidates.iter().any(|c| c.contains(" ::1 ")));
    drop(silent);
}

#[test]
fn an_answer_that_cannot_be_the_sockets_address_is_passed_over() {
    let server = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut buf = [0u8; 1500];
        if let Ok((n, from)) = server.recv_from(&mut buf) {
            let (_, id) = crate::stun::header(&buf[..n]).unwrap();
            // No port, then the other family, then a usable address.
            for mapped in ["8.8.4.4:0", "[2606:4700::1]:4242", "8.8.4.4:4242"] {
                let answer = crate::stun::binding_success(id, mapped.parse().unwrap());
                let _ = server.send_to(&answer, from);
            }
        }
    });
    let mut cfg = test_config();
    cfg.stun = vec![crate::StunServer::parse(&format!("stun:127.0.0.1:{port}")).unwrap()];
    let mut dev = Side::new(cfg);
    let a = dev.rtc.begin(Role::Device, WAIT).unwrap();
    let ice = dev.gathered(a);
    assert!(
        ice.candidates[0].ends_with(" 8.8.4.4 4242 srflx"),
        "{:?}",
        ice.candidates
    );
}

#[test]
fn gathering_ends_after_two_seconds_without_answers() {
    let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    let mut cfg = test_config();
    cfg.stun = vec![crate::StunServer::parse(&format!("stun:127.0.0.1:{port}")).unwrap()];
    let mut dev = Side::new(cfg);
    let t = Instant::now();
    let a = dev.rtc.begin(Role::Device, WAIT).unwrap();
    let ice = dev.gathered(a);
    let took = t.elapsed();
    assert!(
        took >= Duration::from_millis(1900) && took < Duration::from_secs(3),
        "{took:?}"
    );
    assert!(ice.candidates.iter().all(|c| c.ends_with(" host")));
    // The request and its retransmits, 250, 500 and 1000 ms apart, until the limit. Each one is
    // timed from the one before, so on a loaded machine the last can fall past the limit; none
    // goes out after it.
    silent
        .set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    let mut n = 0;
    let mut buf = [0u8; 100];
    while silent.recv_from(&mut buf).is_ok() {
        n += 1;
    }
    assert!((2..=4).contains(&n), "{n} requests");
    silent
        .set_read_timeout(Some(Duration::from_millis(1500)))
        .unwrap();
    assert!(
        silent.recv_from(&mut buf).is_err(),
        "a request after the limit"
    );
}

#[test]
fn unsignaled_classes_need_the_test_option() {
    // Without it, the loopback interface yields no socket at all.
    let mut cfg = test_config();
    cfg.test.allow_unsignaled_classes_for_tests = false;
    let mut dev = Side::new(cfg);
    let a = dev.rtc.begin(Role::Device, WAIT).unwrap();
    assert_eq!(dev.closed(a).0, Reason::NoCandidates);
}

#[test]
fn a_panic_poisons_the_instance() {
    let mut dev = Side::new(test_config());
    let a = dev.rtc.begin(Role::Device, WAIT).unwrap();
    dev.gathered(a);
    dev.rtc.shared().probe(|_| panic!("injected")).unwrap();
    assert_eq!(dev.closed(a).0, Reason::Internal);
    assert_eq!(dev.rtc.begin(Role::Device, WAIT), Err(Error::Poisoned));
    assert_eq!(dev.rtc.close(a), Err(Error::Poisoned));
    let Side { rtc, rx, .. } = dev;
    drop(rtc);
    let last = rx.recv_timeout(EVENT_WAIT).unwrap();
    assert_eq!(last.kind, EventKind::Released);
}

#[test]
fn shutdown_closes_every_admitted_attempt() {
    let (rtc, rx) = Rtc::new(test_config()).unwrap();
    let mut ids = Vec::new();
    for _ in 0..20 {
        ids.push(rtc.begin(Role::Device, WAIT).unwrap());
    }
    drop(rtc);
    let mut closed = Vec::new();
    loop {
        let e = rx.recv_timeout(EVENT_WAIT).unwrap();
        match e.kind {
            EventKind::Closed { .. } => closed.push(e.attempt),
            EventKind::Released => break,
            _ => {}
        }
    }
    closed.sort();
    assert_eq!(closed, ids);
    assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
}

/// Hands the device's attempt an ICE state change, as str0m reports it.
fn ice_state(side: &Side, a: AttemptId, state: str0m::IceConnectionState) {
    side.rtc
        .shared()
        .probe(move |w| {
            w.with_attempt(a, |att, ctx| {
                att.test_event(ctx, str0m::Event::IceConnectionStateChange(state))
            })
        })
        .unwrap();
}

#[test]
fn a_lost_path_must_come_back_within_10_s() {
    use str0m::IceConnectionState::{Connected, Disconnected};
    let (mut dev, mut host) = pair(test_config(), test_config());
    let (d, _h) = connect(&mut dev, &mut host);
    let t = Instant::now();
    ice_state(&dev, d, Disconnected);
    std::thread::sleep(Duration::from_secs(2));
    // Back in time: the limit starts over at the next loss.
    ice_state(&dev, d, Connected);
    std::thread::sleep(Duration::from_secs(1));
    ice_state(&dev, d, Disconnected);
    let (reason, detail) = dev.closed(d);
    assert_eq!(reason, Reason::Disconnected, "{detail}");
    let took = t.elapsed();
    assert!(
        took >= Duration::from_secs(13) && took < Duration::from_secs(15),
        "{took:?}"
    );
}

#[test]
fn an_unfinished_frame_is_a_protocol_error() {
    let (mut dev, mut host) = pair(test_config(), test_config());
    let (d, h) = connect(&mut dev, &mut host);
    dev.rtc
        .shared()
        .probe(move |w| {
            w.with_attempt(d, |a, ctx| {
                let (rtc, chan) = a.test_rtc();
                let first = [
                    denrei_proto::rtc::FLAG_FIRST | denrei_proto::rtc::FLAG_MORE,
                    1,
                    2,
                ];
                assert!(
                    rtc.channel(chan.unwrap())
                        .unwrap()
                        .write(true, &first)
                        .unwrap()
                );
                a.drain(ctx);
            })
        })
        .unwrap();
    let t = Instant::now();
    let (reason, detail) = host.closed(h);
    assert_eq!(reason, Reason::Protocol, "{detail}");
    let took = t.elapsed();
    assert!(
        took >= Duration::from_secs(9) && took < Duration::from_secs(12),
        "{took:?}"
    );
}

#[test]
fn keepalive_refreshes_the_mapping_until_the_answer() {
    let server = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = count.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 1500];
        while let Ok((n, from)) = server.recv_from(&mut buf) {
            let Some((_, id)) = crate::stun::header(&buf[..n]) else {
                continue;
            };
            seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mapped: SocketAddr = "8.8.4.4:4242".parse().unwrap();
            let _ = server.send_to(&crate::stun::binding_success(id, mapped), from);
        }
    });
    let mut cfg = test_config();
    cfg.stun = vec![crate::StunServer::parse(&format!("stun:127.0.0.1:{port}")).unwrap()];
    let mut dev = Side::new(cfg);
    let a = dev
        .rtc
        .begin(Role::Device, Duration::from_secs(30))
        .unwrap();
    let ice = dev.gathered(a);
    let load = || count.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(load(), 1, "answered at once, no retransmits");
    std::thread::sleep(Duration::from_millis(10_500));
    assert_eq!(load(), 2, "one keepalive after 10 s");
    // The answer ends the keepalive.
    dev.rtc
        .apply_remote(
            a,
            &Ice {
                candidates: vec![],
                ..ice
            },
            Duration::from_secs(30),
        )
        .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    dev.rtc
        .shared()
        .probe(move |w| {
            let _ = tx.send(w.attempts.get(&a).map(|a| a.test_keepalive_due()));
        })
        .unwrap();
    assert_eq!(rx.recv_timeout(EVENT_WAIT).unwrap(), Some(None));
}

#[test]
fn gathering_waits_for_every_socket_s_servers() {
    // One STUN server, a literal of the family of the attempt's second socket: the first
    // socket has none, and must not end gathering before the second has sent to it.
    let probe = Side::new(test_config());
    let a = probe.rtc.begin(Role::Device, WAIT).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    probe
        .rtc
        .shared()
        .probe(move |w| {
            let att = w.attempts.get(&a).unwrap();
            let _ = tx.send(
                att.socks
                    .iter()
                    .map(|s| s.local.is_ipv6())
                    .collect::<Vec<_>>(),
            );
        })
        .unwrap();
    let families = rx.recv_timeout(EVENT_WAIT).unwrap();
    assert_eq!(families.len(), 2, "lo0 has 127.0.0.1 and ::1");
    let v6 = families[1];
    let (bind, mapped, url) = if v6 {
        ("[::1]:0", "[2606:4700::1]:4242", "[::1]")
    } else {
        ("127.0.0.1:0", "8.8.4.4:4242", "127.0.0.1")
    };
    let server = UdpSocket::bind(bind).unwrap();
    let port = server.local_addr().unwrap().port();
    let mapped: SocketAddr = mapped.parse().unwrap();
    std::thread::spawn(move || {
        let mut buf = [0u8; 1500];
        while let Ok((n, from)) = server.recv_from(&mut buf) {
            if let Some((_, id)) = crate::stun::header(&buf[..n]) {
                let _ = server.send_to(&crate::stun::binding_success(id, mapped), from);
            }
        }
    });
    let mut cfg = test_config();
    cfg.stun = vec![crate::StunServer::parse(&format!("stun:{url}:{port}")).unwrap()];
    let mut dev = Side::new(cfg);
    let a = dev.rtc.begin(Role::Device, WAIT).unwrap();
    let ice = dev.gathered(a);
    let want = format!(" {} {} srflx", mapped.ip(), mapped.port());
    assert!(
        ice.candidates.iter().any(|c| c.ends_with(&want)),
        "{:?}",
        ice.candidates
    );
}

/// The events of `a` from now until its `closed`, which must come within `WAIT`.
fn events_until_closed(side: &mut Side, a: AttemptId) -> Vec<EventKind> {
    let mut seen = Vec::new();
    let deadline = Instant::now() + WAIT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let e = side.rx.recv_timeout(left).expect("no closed");
        if e.attempt != a {
            continue;
        }
        let done = matches!(e.kind, EventKind::Closed { .. });
        seen.push(e.kind);
        if done {
            return seen;
        }
    }
}

#[test]
fn nothing_follows_closed() {
    // A silent STUN server keeps gathering open; then the last socket fails fatally in the
    // middle of a gathering step.
    let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    let mut cfg = test_config();
    cfg.stun = vec![crate::StunServer::parse(&format!("stun:127.0.0.1:{port}")).unwrap()];
    let mut dev = Side::new(cfg);
    let a = dev.rtc.begin(Role::Device, WAIT).unwrap();
    dev.rtc
        .shared()
        .probe(move |w| {
            w.with_attempt(a, |att, ctx| {
                let v6 = att.socks.iter().position(|s| s.local.is_ipv6()).unwrap();
                let v4 = att.socks.iter().position(|s| s.local.is_ipv4()).unwrap();
                att.drop_socket(ctx, v6, "test");
                // A send to the limited broadcast address fails with EACCES, a socket error.
                att.dns_done(ctx, v4, vec!["255.255.255.255:9".parse().unwrap()]);
            })
        })
        .unwrap();
    let seen = events_until_closed(&mut dev, a);
    assert!(
        matches!(
            seen.last(),
            Some(EventKind::Closed {
                reason: Reason::NoCandidates,
                ..
            })
        ),
        "{seen:?}"
    );
    std::thread::sleep(Duration::from_millis(2500));
    assert!(
        dev.rx.try_iter().all(|e| e.attempt != a),
        "an event after closed"
    );
}

#[test]
fn a_channel_that_opens_after_the_deadline_is_refused() {
    let mut dev = Side::new(test_config());
    let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    let ice = Ice {
        ufrag: "abcd".into(),
        pwd: "abcdefghijklmnopqrstuv".into(),
        fingerprint: [1; 32],
        candidates: vec![format!("1 1 2130706431 127.0.0.1 {port} host")],
    };
    let a = dev.rtc.begin(Role::Device, WAIT).unwrap();
    dev.gathered(a);
    dev.rtc.apply_remote(a, &ice, WAIT).unwrap();
    let t = Instant::now();
    // str0m reports the open while the thread handles input that arrived just in time, but is
    // processed after the deadline.
    dev.rtc
        .shared()
        .probe(move |w| {
            w.with_attempt(a, |att, ctx| {
                let chan = att.test_rtc().1.unwrap();
                ctx.now += WAIT + Duration::from_secs(1);
                att.test_event(ctx, str0m::Event::ChannelOpen(chan, "denrei/1".into()));
            })
        })
        .unwrap();
    let seen = events_until_closed(&mut dev, a);
    assert!(
        matches!(
            seen.as_slice(),
            [EventKind::Closed {
                reason: Reason::NotConnected,
                ..
            }]
        ),
        "{seen:?}"
    );
    assert!(t.elapsed() < Duration::from_secs(3));
    // Input processed after the deadline doesn't reach the attempt at all.
    let a = dev.rtc.begin(Role::Device, WAIT).unwrap();
    dev.gathered(a);
    let (tx, rx) = std::sync::mpsc::channel();
    dev.rtc
        .shared()
        .probe(move |w| {
            let mut ran = false;
            w.with_attempt_at(a, Instant::now() + WAIT + Duration::from_secs(1), |_, _| {
                ran = true
            });
            let _ = tx.send(ran);
        })
        .unwrap();
    assert!(!rx.recv_timeout(EVENT_WAIT).unwrap());
    assert_eq!(dev.closed(a).0, Reason::NotConnected);
}

#[test]
fn a_path_back_after_the_limit_comes_too_late() {
    use str0m::IceConnectionState::{Connected, Disconnected};
    let (mut dev, mut host) = pair(test_config(), test_config());
    let (d, _h) = connect(&mut dev, &mut host);
    ice_state(&dev, d, Disconnected);
    let t = Instant::now();
    dev.rtc
        .shared()
        .probe(move |w| {
            w.with_attempt(d, |att, ctx| {
                ctx.now += Duration::from_secs(11);
                att.test_event(ctx, str0m::Event::IceConnectionStateChange(Connected));
            })
        })
        .unwrap();
    assert_eq!(dev.closed(d).0, Reason::Disconnected);
    assert!(t.elapsed() < Duration::from_secs(3));
}

#[test]
fn destination_errors_count_and_drop_the_socket() {
    // Both sockets are bound to lo0: a send to 8.8.8.8 or 2001:db8::1 fails with a
    // destination error (EADDRNOTAVAIL, EHOSTUNREACH) every time.
    let mut dev = Side::new(test_config());
    let a = dev
        .rtc
        .begin(Role::Device, Duration::from_secs(30))
        .unwrap();
    let good = dev.gathered(a);
    let ice = Ice {
        candidates: vec![
            "1 1 2130706431 8.8.8.8 9 host".into(),
            "2 1 2130706431 2001:db8::1 9 host".into(),
        ],
        ..good
    };
    let t = Instant::now();
    dev.rtc
        .apply_remote(a, &ice, Duration::from_secs(30))
        .unwrap();
    let (reason, detail) = dev.closed(a);
    assert_eq!(reason, Reason::NoCandidates, "{detail}");
    assert!(detail.contains("every destination failed"), "{detail}");
    // The fifth of str0m's checks to each, at about 3.75 s.
    assert!(t.elapsed() < Duration::from_secs(6), "{:?}", t.elapsed());
}

#[test]
fn a_failed_destination_leaves_str0m_s_pairs() {
    // One destination fails, another (silent) takes datagrams: the socket stays, and str0m
    // stops checking the failed one after 5 failures.
    let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    let mut dev = Side::new(test_config());
    let a = dev
        .rtc
        .begin(Role::Device, Duration::from_secs(30))
        .unwrap();
    let good = dev.gathered(a);
    let bad: SocketAddr = "8.8.8.8:9".parse().unwrap();
    let ice = Ice {
        candidates: vec![
            "1 1 2130706431 8.8.8.8 9 host".into(),
            format!("2 1 2130706431 127.0.0.1 {port} host"),
        ],
        ..good
    };
    dev.rtc
        .apply_remote(a, &ice, Duration::from_secs(30))
        .unwrap();
    let read = |dev: &Side| {
        let (tx, rx) = std::sync::mpsc::channel();
        dev.rtc
            .shared()
            .probe(move |w| {
                let att = w.attempts.get(&a).unwrap();
                let v4 = att.socks.iter().position(|s| s.local.is_ipv4()).unwrap();
                let _ = tx.send((
                    att.socks[v4].dead,
                    att.test_failures(v4, bad),
                    att.test_forgotten(bad),
                ));
            })
            .unwrap();
        rx.recv_timeout(EVENT_WAIT).unwrap()
    };
    // str0m's checks go out at 0, 0.25, 0.75, 1.75 and 3.75 s, and again at 6.75 s.
    std::thread::sleep(Duration::from_millis(5000));
    assert_eq!(read(&dev), (false, Some(5), true));
    std::thread::sleep(Duration::from_millis(3000));
    assert_eq!(read(&dev), (false, Some(5), true), "no more checks to it");
    dev.rtc.close(a).unwrap();
}

#[test]
fn consumed_needs_no_room_in_the_command_queue() {
    let (mut dev, mut host) = pair(test_config(), test_config());
    let (d, h) = connect(&mut dev, &mut host);
    for i in 0..250u32 {
        host.rtc.send(h, i.to_be_bytes().to_vec()).unwrap();
    }
    for i in 0..250u32 {
        assert_eq!(dev.frame(d), i.to_be_bytes());
    }
    // The thread is busy and its queue full when the caller acknowledges.
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();
    dev.rtc
        .shared()
        .probe(move |_| {
            let _ = ready_tx.send(());
            let _ = release_rx.recv_timeout(EVENT_WAIT);
        })
        .unwrap();
    ready_rx.recv_timeout(EVENT_WAIT).unwrap();
    while dev.rtc.set_interfaces(vec![]) != Err(Error::Busy) {}
    dev.rtc.consumed(d, 250).unwrap();
    for i in 0..100u32 {
        host.rtc.send(h, (1000 + i).to_be_bytes().to_vec()).unwrap();
    }
    std::thread::sleep(Duration::from_millis(300));
    release_tx.send(()).unwrap();
    for i in 0..100u32 {
        assert_eq!(dev.frame(d), (1000 + i).to_be_bytes());
    }
}

#[test]
fn no_event_before_begin_returns_even_when_it_stalls() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let published = std::sync::Arc::new(AtomicBool::new(false));
    let early = std::sync::Arc::new(AtomicBool::new(false));
    let (tx, rx) = std::sync::mpsc::channel();
    let rtc = {
        let (published, early) = (published.clone(), early.clone());
        Rtc::with_sink(test_config(), move |e: Event| {
            if e.attempt != 0 && !published.load(Ordering::SeqCst) {
                early.store(true, Ordering::SeqCst);
            }
            let _ = tx.send(e);
        })
        .unwrap()
    };
    // The attempt closes at once (its deadline is now), while `begin` takes 1.5 s to return.
    let p = published.clone();
    let a = rtc
        .begin_with(Role::Device, Duration::ZERO, move |_| {
            std::thread::sleep(Duration::from_millis(1500));
            p.store(true, Ordering::SeqCst);
        })
        .unwrap();
    let e = rx.recv_timeout(EVENT_WAIT).unwrap();
    assert_eq!(e.attempt, a);
    assert!(matches!(
        e.kind,
        EventKind::Closed {
            reason: Reason::NotConnected,
            ..
        }
    ));
    assert!(!early.load(Ordering::SeqCst));
}

/// The device's attempt socket of each family, by index.
fn socket_of(side: &Side, a: AttemptId, v6: bool) -> usize {
    let (tx, rx) = std::sync::mpsc::channel();
    side.rtc
        .shared()
        .probe(move |w| {
            let att = w.attempts.get(&a).unwrap();
            let _ = tx.send(att.socks.iter().position(|s| s.local.is_ipv6() == v6));
        })
        .unwrap();
    rx.recv_timeout(EVENT_WAIT).unwrap().unwrap()
}

#[test]
fn a_forged_check_from_the_nominated_address_validates_nothing() {
    let (mut dev, mut host) = pair(test_config(), test_config());
    let (d, _h) = connect(&mut dev, &mut host);
    let (tx, rx) = std::sync::mpsc::channel();
    dev.rtc
        .shared()
        .probe(move |w| {
            w.with_attempt(d, |att, ctx| {
                let (local, remote) = att.test_nominated().unwrap();
                let a = att.socks.iter().position(|s| s.local == local).unwrap();
                let b = 1 - a;
                // From the nominated address, on the other socket: str0m's `accepts` takes it
                // without a look at its integrity, which is wrong.
                // A well-formed check (USERNAME, PRIORITY, ICE-CONTROLLED) with the wrong key.
                let user = format!("{}:abcd", att.test_local_ufrag());
                let forged = crate::stun::signed(
                    crate::stun::BINDING_REQUEST,
                    crate::stun::random_txid(),
                    &[
                        (0x0006, user.as_bytes()),
                        (0x0024, &0x6e00_01ffu32.to_be_bytes()),
                        (0x8029, &[1, 2, 3, 4, 5, 6, 7, 8]),
                    ],
                    b"not the password",
                );
                att.input(ctx, b, remote, &forged);
                let alert = [21u8, 0xfe, 0xfd, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 2, 40];
                att.input(ctx, b, remote, &alert);
                let _ = tx.send((att.test_validated(a, remote), att.test_validated(b, remote)));
            })
        })
        .unwrap();
    assert_eq!(rx.recv_timeout(EVENT_WAIT).unwrap(), (true, false));
    dev.rtc.send(d, b"still open".to_vec()).unwrap();
    dev.wait(d, |k| matches!(k, EventKind::Written(1)).then_some(()));
}

#[test]
fn a_mapping_after_the_gathering_limit_is_ignored() {
    let server = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = server.local_addr().unwrap();
    let mut cfg = test_config();
    cfg.stun = vec![crate::StunServer::parse(&format!("stun:{addr}")).unwrap()];
    let mut dev = Side::new(cfg);
    let a = dev.rtc.begin(Role::Device, WAIT).unwrap();
    let mut buf = [0u8; 1500];
    let (n, _) = server.recv_from(&mut buf).unwrap();
    let (_, txid) = crate::stun::header(&buf[..n]).unwrap();
    let v4 = socket_of(&dev, a, false);
    // The answer arrives in time for the step, but is applied after the 2 s limit.
    dev.rtc
        .shared()
        .probe(move |w| {
            w.with_attempt(a, |att, ctx| {
                ctx.now += Duration::from_secs(3);
                let answer = crate::stun::binding_success(txid, "8.8.4.4:4242".parse().unwrap());
                att.input(ctx, v4, addr, &answer);
            })
        })
        .unwrap();
    let ice = dev.gathered(a);
    assert!(
        ice.candidates.iter().all(|c| c.ends_with(" host")),
        "{:?}",
        ice.candidates
    );
}

#[test]
fn deadlines_use_the_clock_of_the_event() {
    use str0m::IceConnectionState::{Connected, Disconnected};
    // The step starts before `open_by`; the channel opens after it.
    let mut dev = Side::new(test_config());
    let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    let ice = Ice {
        ufrag: "abcd".into(),
        pwd: "abcdefghijklmnopqrstuv".into(),
        fingerprint: [1; 32],
        candidates: vec![format!("1 1 2130706431 127.0.0.1 {port} host")],
    };
    // Gathering has the whole of `WAIT`; the answer brings `open_by` close.
    let a = dev.rtc.begin(Role::Device, WAIT).unwrap();
    dev.gathered(a);
    dev.rtc
        .apply_remote(a, &ice, Duration::from_millis(1500))
        .unwrap();
    dev.rtc
        .shared()
        .probe(move |w| {
            w.with_attempt(a, |att, ctx| {
                let chan = att.test_rtc().1.unwrap();
                let late = att.test_open_by() + Duration::from_millis(200);
                std::thread::sleep(late.saturating_duration_since(Instant::now()));
                att.test_event(ctx, str0m::Event::ChannelOpen(chan, "denrei/1".into()));
            })
        })
        .unwrap();
    let seen = events_until_closed(&mut dev, a);
    assert!(
        matches!(
            seen.as_slice(),
            [EventKind::Closed {
                reason: Reason::NotConnected,
                ..
            }]
        ),
        "{seen:?}"
    );
    // The step starts before the reconnect limit; the path comes back after it.
    let (mut dev, mut host) = pair(test_config(), test_config());
    let (d, _h) = connect(&mut dev, &mut host);
    dev.rtc
        .shared()
        .probe(move |w| {
            w.with_attempt(d, |att, ctx| {
                let start = ctx.now;
                ctx.now = start.checked_sub(Duration::from_millis(9800)).unwrap();
                att.test_event(ctx, str0m::Event::IceConnectionStateChange(Disconnected));
                ctx.now = start;
                std::thread::sleep(Duration::from_millis(400));
                att.test_event(ctx, str0m::Event::IceConnectionStateChange(Connected));
            })
        })
        .unwrap();
    assert_eq!(dev.closed(d).0, Reason::Disconnected);
}

#[test]
fn a_failed_peer_reflexive_destination_leaves_str0m() {
    // A STUN server that answers keeps the IPv4 socket's other destination working.
    let server = UdpSocket::bind("127.0.0.1:0").unwrap();
    let saddr = server.local_addr().unwrap();
    std::thread::spawn(move || {
        let mut buf = [0u8; 1500];
        while let Ok((n, from)) = server.recv_from(&mut buf) {
            if let Some((_, id)) = crate::stun::header(&buf[..n]) {
                let mapped: SocketAddr = "8.8.4.4:4242".parse().unwrap();
                let _ = server.send_to(&crate::stun::binding_success(id, mapped), from);
            }
        }
    });
    let mut cfg = test_config();
    cfg.stun = vec![crate::StunServer::parse(&format!("stun:{saddr}")).unwrap()];
    let mut dev = Side::new(cfg);
    let a = dev
        .rtc
        .begin(Role::Device, Duration::from_secs(30))
        .unwrap();
    let offer = dev.gathered(a);
    let peer = Ice {
        ufrag: "abcd".into(),
        pwd: "abcdefghijklmnopqrstuv".into(),
        fingerprint: [1; 32],
        candidates: vec![],
    };
    dev.rtc
        .apply_remote(a, &peer, Duration::from_secs(30))
        .unwrap();
    // A check from an address the peer never signaled: str0m learns it as peer-reflexive and
    // checks it in turn.
    let target = offer
        .usable_candidates(true)
        .into_iter()
        .find(|c| c.addr.is_ipv4() && c.kind == denrei_proto::rtc::CandidateType::Host)
        .unwrap()
        .addr;
    let prflx = UdpSocket::bind("127.0.0.1:0").unwrap();
    let paddr = prflx.local_addr().unwrap();
    let user = format!("{}:abcd", offer.ufrag);
    let check = crate::stun::signed(
        crate::stun::BINDING_REQUEST,
        crate::stun::random_txid(),
        &[
            (0x0006, user.as_bytes()),
            (0x0024, &0x6e00_01ffu32.to_be_bytes()),
            (0x8029, &[1, 2, 3, 4, 5, 6, 7, 8]),
        ],
        offer.pwd.as_bytes(),
    );
    prflx.send_to(&check, target).unwrap();
    prflx
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let mut buf = [0u8; 1500];
    let t = Instant::now();
    let mut checked = false;
    while !checked && t.elapsed() < Duration::from_secs(3) {
        if let Ok((n, _)) = prflx.recv_from(&mut buf) {
            checked = crate::stun::header(&buf[..n])
                .is_some_and(|(k, _)| k == crate::stun::BINDING_REQUEST);
        }
    }
    assert!(checked, "str0m checks the peer-reflexive address");
    let v4 = socket_of(&dev, a, false);
    let (tx, rx) = std::sync::mpsc::channel();
    dev.rtc
        .shared()
        .probe(move |w| {
            w.with_attempt(a, |att, ctx| {
                att.test_fail_destination(ctx, v4, paddr);
                let _ = tx.send((att.socks[v4].dead, att.test_forgotten(paddr)));
            })
        })
        .unwrap();
    assert_eq!(rx.recv_timeout(EVENT_WAIT).unwrap(), (false, true));
    // In flight before the probe, at most.
    std::thread::sleep(Duration::from_millis(100));
    while prflx.recv_from(&mut buf).is_ok() {}
    // str0m has dropped the pair: no more checks, not even the once-a-second retry.
    let t = Instant::now();
    let mut more = 0;
    while t.elapsed() < Duration::from_secs(3) {
        if prflx.recv_from(&mut buf).is_ok() {
            more += 1;
        }
    }
    assert_eq!(more, 0);
    dev.rtc.close(a).unwrap();
}

#[test]
fn an_explicit_close_wins_over_a_deadline() {
    // Each attempt's step runs at a time past its `open_by`, after the caller closed it or
    // shut the instance down: both end with `local`. The time is given, not waited for, so
    // load can't change the outcome.
    let mut dev = Side::new(test_config());
    let a = dev.rtc.begin(Role::Device, WAIT).unwrap();
    let b = dev.rtc.begin(Role::Device, WAIT).unwrap();
    dev.gathered(a);
    dev.gathered(b);
    let shared = dev.rtc.shared().clone();
    dev.rtc
        .shared()
        .probe(move |w| {
            let late = Instant::now() + WAIT + Duration::from_secs(1);
            shared.close(a).unwrap();
            w.with_attempt_at(a, late, |_, _| {});
            shared.shutdown();
            w.with_attempt_at(b, late, |_, _| {});
        })
        .unwrap();
    assert_eq!(
        dev.closed(a),
        (Reason::Local, "closed by the caller".into())
    );
    assert_eq!(dev.closed(b), (Reason::Local, "the instance closed".into()));
}

#[test]
fn a_handoff_that_panics_abandons_the_attempt() {
    use std::sync::atomic::{AtomicU64, Ordering};
    let (tx, rx) = std::sync::mpsc::channel();
    let rtc = Rtc::with_sink(test_config(), move |e: Event| {
        let _ = tx.send(e);
    })
    .unwrap();
    let lost = std::sync::Arc::new(AtomicU64::new(0));
    let l = lost.clone();
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        rtc.begin_with(Role::Device, WAIT, move |id| {
            l.store(id, Ordering::SeqCst);
            panic!("the caller's handoff fails");
        })
    }));
    assert!(r.is_err());
    let lost = lost.load(Ordering::SeqCst);
    assert_ne!(lost, 0);
    // The instance carries on, and stops without waiting for the abandoned attempt.
    let a = rtc.begin(Role::Device, WAIT).unwrap();
    drop(rtc);
    let mut seen = Vec::new();
    loop {
        let e = rx.recv_timeout(EVENT_WAIT).expect("released");
        if e.kind == EventKind::Released {
            break;
        }
        seen.push(e.attempt);
    }
    assert!(!seen.contains(&lost), "an event for an id nobody got");
    assert!(seen.contains(&a));
}

#[test]
fn a_frame_finished_after_its_10_s_is_refused() {
    let (mut dev, mut host) = pair(test_config(), test_config());
    let (_d, h) = connect(&mut dev, &mut host);
    // The step starts before the frame's deadline; its last message is handled after it.
    host.rtc
        .shared()
        .probe(move |w| {
            w.with_attempt(h, |att, ctx| {
                let id = att.test_rtc().1.unwrap();
                let msg = |data: Vec<u8>| {
                    str0m::Event::ChannelData(str0m::channel::ChannelData {
                        id,
                        binary: true,
                        data,
                    })
                };
                // The first message came 9.8 s ago.
                let start = ctx.now;
                ctx.now = start.checked_sub(Duration::from_millis(9800)).unwrap();
                let first = denrei_proto::rtc::FLAG_FIRST | denrei_proto::rtc::FLAG_MORE;
                att.test_message(ctx, &[first, 1, 2]);
                ctx.now = start;
                std::thread::sleep(Duration::from_millis(400));
                att.test_event(ctx, msg(vec![0, 3]));
            })
        })
        .unwrap();
    let seen = events_until_closed(&mut host, h);
    assert!(
        matches!(
            seen.as_slice(),
            [EventKind::Closed {
                reason: Reason::Protocol,
                ..
            }]
        ),
        "{seen:?}"
    );
}

/// A router on loopback that maps every request: by PCP, or (`pmp_only`) by NAT-PMP alone,
/// as a router that doesn't know PCP answers. Returns its address and the requests it got.
fn fake_router(
    pmp_only: bool,
    external: std::net::SocketAddrV4,
) -> (SocketAddr, Receiver<Vec<u8>>) {
    use crate::portmap::tests::{pcp_answer, pmp_answer};
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    sock.set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    let addr = sock.local_addr().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = [0u8; 1500];
        loop {
            let Ok((n, from)) = sock.recv_from(&mut buf) else {
                // Until the test is over.
                if tx.send(Vec::new()).is_err() {
                    return;
                }
                continue;
            };
            let req = buf[..n].to_vec();
            let answers = if pmp_only {
                vec![pmp_answer(&req, external, 3600)]
            } else if req[0] == 2 {
                let lifetime = u32::from_be_bytes(req[4..8].try_into().unwrap());
                vec![pcp_answer(&req, 0, external, lifetime)]
            } else {
                Vec::new()
            };
            for a in answers {
                let _ = sock.send_to(&a, from);
            }
            if tx.send(req).is_err() {
                return;
            }
        }
    });
    (addr, rx)
}

/// The requests the router got within `within` (the empty ones mark its quiet moments).
fn requests(rx: &Receiver<Vec<u8>>, within: Duration) -> Vec<Vec<u8>> {
    let until = Instant::now() + within;
    let mut out = Vec::new();
    while let Ok(r) = rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
        if !r.is_empty() {
            out.push(r);
        }
    }
    out
}

#[test]
fn a_port_mapping_is_signaled_and_deleted_on_close() {
    for pmp_only in [false, true] {
        let external = "203.0.113.7:41000".parse().unwrap();
        let (router, rx) = fake_router(pmp_only, external);
        let mut cfg = test_config();
        cfg.test.port_mapping_gateway = Some(router);
        let (mut dev, mut host) = pair(test_config(), cfg);
        let d = dev.rtc.begin(Role::Device, WAIT).unwrap();
        let offer = dev.gathered(d);
        let h = host.rtc.begin(Role::Host, WAIT).unwrap();
        host.rtc.apply_remote(h, &offer, WAIT).unwrap();
        let answer = host.gathered(h);
        assert!(
            answer
                .candidates
                .iter()
                .any(|c| c.ends_with(" 203.0.113.7 41000 srflx")),
            "{:?}",
            answer.candidates
        );
        // The mapped address isn't reachable here; the host candidates are.
        dev.rtc.apply_remote(d, &answer, WAIT).unwrap();
        dev.open(d);
        let path = host.open(h);
        assert!(
            path.contains("(mapped 203.0.113.7:41000)") || path.contains("::1"),
            "{path}"
        );
        let asked = requests(&rx, Duration::from_millis(300));
        assert!(!asked.is_empty());
        host.rtc.close(h).unwrap();
        host.closed(h);
        let deleted = requests(&rx, Duration::from_secs(2));
        let delete = deleted.last().unwrap_or_else(|| panic!("no delete"));
        if pmp_only {
            assert_eq!(&delete[..2], &[0, 1], "a NAT-PMP UDP mapping");
            assert_eq!(&delete[6..12], &[0, 0, 0, 0, 0, 0], "port and lifetime 0");
        } else {
            assert_eq!(&delete[..2], &[2, 1], "a PCP MAP");
            assert_eq!(&delete[4..8], &[0, 0, 0, 0], "lifetime 0");
        }
        assert_eq!(dev.closed(d).0, Reason::PeerClosed);
    }
}

#[test]
fn a_silent_router_delays_gathering_only_briefly() {
    // Nothing listens there.
    let gone = UdpSocket::bind("127.0.0.1:0").unwrap();
    let silent = gone.local_addr().unwrap();
    let mut cfg = test_config();
    cfg.test.port_mapping_gateway = Some(silent);
    let mut host = Side::new(cfg);
    let started = Instant::now();
    let h = host.rtc.begin(Role::Host, WAIT).unwrap();
    let ice = host.gathered(h);
    assert!(started.elapsed() < crate::attempt::GATHER_LIMIT + Duration::from_millis(500));
    assert!(!ice.candidates.iter().any(|c| c.ends_with(" srflx")));
    host.rtc.close(h).unwrap();
}
