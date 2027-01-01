//! The internet path against a stand-in for `denrei-rtc`, with offers sent through the relay
//! service as the gateway would hand them over: offers and their checks and limits, answers
//! as replies, the channel over the data channel, revocation, and pairing with its
//! reservation.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::AtomicU64;
use std::task::Poll;

use denrei_proto::handshake::{Channel, DeviceAuth, DeviceHandshake, Ephemeral, pairing_proof};
use denrei_proto::ids::{id_of, pub_bytes};
use denrei_proto::rng::OsRng;
use denrei_proto::{AppInfo, ClientMessage, Hello, Resume, Want};
use denrei_rtc::Reason;
use p256::SecretKey;
use p256::ecdsa::SigningKey;
use p256::elliptic_curve::Generate;
use rand_core::Rng;

use super::*;
use crate::pairing::{PairEvent, PairRequest, PairResponse};
use crate::relay::tests::{Device, Fixture, signal};

const WAIT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq)]
enum Call {
    Begin(AttemptId, Duration),
    Apply(AttemptId, Ice, Duration),
    Close(AttemptId),
}

/// Where the frames sent on attempts go.
type Sent = mpsc::UnboundedSender<(AttemptId, Vec<u8>)>;

/// `denrei-rtc` as the daemon sees it: it hands out ids, records the calls, passes frames sent
/// on to the test, and delivers what a real instance would for sends and closes.
#[derive(Default)]
struct FakeRtc {
    next: AtomicU64,
    calls: Mutex<Vec<Call>>,
    consumed: AtomicU64,
    /// Per attempt: frames sent, and whether it closed.
    attempts: Mutex<HashMap<AttemptId, (u64, bool)>>,
    out: Mutex<Option<Sent>>,
    events: Mutex<Option<mpsc::UnboundedSender<Event>>>,
}

impl FakeRtc {
    fn emit(&self, attempt: AttemptId, kind: EventKind) {
        if let Some(tx) = self.events.lock().unwrap().as_ref() {
            let _ = tx.send(Event { attempt, kind });
        }
    }
}

impl Backend for FakeRtc {
    fn begin(&self, open_within: Duration) -> Result<AttemptId, denrei_rtc::Error> {
        let id = 100 + self.next.fetch_add(1, Ordering::SeqCst);
        self.attempts.lock().unwrap().insert(id, (0, false));
        self.calls
            .lock()
            .unwrap()
            .push(Call::Begin(id, open_within));
        Ok(id)
    }

    fn apply_remote(
        &self,
        id: AttemptId,
        ice: &Ice,
        open_within: Duration,
    ) -> Result<(), denrei_rtc::Error> {
        self.calls
            .lock()
            .unwrap()
            .push(Call::Apply(id, ice.clone(), open_within));
        Ok(())
    }

    fn send(&self, id: AttemptId, frame: Vec<u8>) -> Result<(), denrei_rtc::Error> {
        let n = {
            let mut a = self.attempts.lock().unwrap();
            let Some((n, false)) = a.get_mut(&id) else {
                return Err(denrei_rtc::Error::Closed);
            };
            *n += 1;
            *n
        };
        if let Some(tx) = self.out.lock().unwrap().as_ref() {
            let _ = tx.send((id, frame));
        }
        self.emit(id, EventKind::Written(n));
        Ok(())
    }

    fn consumed(&self, _id: AttemptId, n: u32) -> Result<(), denrei_rtc::Error> {
        self.consumed.fetch_add(u64::from(n), Ordering::SeqCst);
        Ok(())
    }

    fn close(&self, id: AttemptId) {
        let first = match self.attempts.lock().unwrap().get_mut(&id) {
            Some((_, closed)) if !*closed => {
                *closed = true;
                true
            }
            _ => false,
        };
        if first {
            self.calls.lock().unwrap().push(Call::Close(id));
            self.emit(
                id,
                EventKind::Closed {
                    reason: Reason::Local,
                    detail: "closed by the caller".into(),
                },
            );
        }
    }
}

/// What the relay service answered to a relayed message: the sealed reply, or none.
type Reply = Option<String>;

struct Harness {
    fx: Fixture,
    i: Internet,
    rtc: Arc<FakeRtc>,
    frames: mpsc::UnboundedReceiver<(AttemptId, Vec<u8>)>,
    replies_tx: mpsc::UnboundedSender<Reply>,
    replies: Mutex<mpsc::UnboundedReceiver<Reply>>,
}

/// A well-formed `ice` with one global candidate per address family.
fn ice(seed: u8) -> Ice {
    Ice {
        ufrag: format!("uf{seed:02}"),
        pwd: format!("{:0>22}", seed),
        fingerprint: [seed; 32],
        candidates: vec![
            format!("1 1 2130706431 8.8.4.{seed} 50000 host"),
            format!("2 1 2130706175 2606:4700::{seed} 50001 host"),
        ],
    }
}

/// Waits (within `WAIT`) for `cond`, which the attempts' own task makes true: a fixed
/// sleep would race it on a loaded machine.
async fn until(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while !cond() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn random16() -> [u8; 16] {
    let mut a = [0u8; 16];
    OsRng.fill_bytes(&mut a);
    a
}

impl Harness {
    async fn new() -> Self {
        let fx = Fixture::new();
        let rtc = Arc::new(FakeRtc::default());
        let ctx = Arc::new(LinkCtx {
            engine: fx.engine.clone(),
            keys: fx.keys.clone(),
            pairing: fx.pairing.clone(),
            channels: Default::default(),
            desk: None,
        });
        let i = Internet::new(ctx, fx.relay.clone(), rtc.clone(), false);
        let (tx, rx) = mpsc::unbounded_channel();
        let (out_tx, frames) = mpsc::unbounded_channel();
        *rtc.events.lock().unwrap() = Some(tx);
        *rtc.out.lock().unwrap() = Some(out_tx);
        tokio::spawn(Internet::run(i.downgrade(), rx));
        let (replies_tx, replies) = mpsc::unbounded_channel();
        Self {
            fx,
            i,
            rtc,
            frames,
            replies_tx,
            replies: Mutex::new(replies),
        }
    }

    fn device(&self, name: &str) -> Device {
        self.fx.pair(name)
    }

    fn calls(&self) -> Vec<Call> {
        std::mem::take(&mut *self.rtc.calls.lock().unwrap())
    }

    fn begun(&self) -> Vec<AttemptId> {
        self.calls()
            .into_iter()
            .filter_map(|c| match c {
                Call::Begin(id, _) => Some(id),
                _ => None,
            })
            .collect()
    }

    /// Something of attempt `id`, if it is still there.
    fn attempt<T>(&self, id: AttemptId, f: impl FnOnce(&Attempt) -> T) -> Option<T> {
        self.i.state().attempts.get(&id).map(f)
    }

    /// Waits until the rtc stand-in was told to close `id` (the calls before it are taken).
    async fn closed(&self, id: AttemptId) {
        let mut seen = Vec::new();
        until("the attempt to be closed", || {
            seen.extend(self.calls());
            seen.contains(&Call::Close(id))
        })
        .await;
    }

    fn event(&self, id: AttemptId, kind: EventKind) {
        self.rtc.emit(id, kind);
    }

    fn offer(&self, attempt: [u8; 16], ice: &Ice, extra: Value) -> Value {
        let mut m = signal(
            "rtc.offer",
            self.fx.now() + 60,
            json!({"attempt": b64(&attempt), "ice": ice.to_value()}),
        );
        for (k, v) in extra.as_object().unwrap() {
            m[k] = v.clone();
        }
        m
    }

    /// Sends `msg` from `d` under its grant.
    async fn send(&self, d: &Device, msg: &Value) {
        self.relay("peer", d.sender(), d.message(&self.fx.keys, msg))
            .await;
    }

    /// Hands a relayed message to the relay service, as the connection does. What it does
    /// before it first waits is done when this returns; its reply comes later, to
    /// [`Self::replies`].
    async fn relay(&self, purpose: &'static str, sender: String, message: String) {
        let relay = self.fx.relay.clone();
        let mut handling = Box::pin(async move { relay.handle(purpose, &sender, &message).await });
        let tx = self.replies_tx.clone();
        match std::future::poll_fn(|cx| Poll::Ready(handling.as_mut().poll(cx))).await {
            Poll::Ready(reply) => {
                let _ = tx.send(reply);
            }
            Poll::Pending => {
                tokio::spawn(async move {
                    let _ = tx.send(handling.await);
                });
            }
        }
    }

    /// The next `want` replies, with or without a message: within `WAIT` of the longest
    /// wait for an answer.
    async fn raw_replies(&self, want: usize) -> Vec<Reply> {
        let deadline = tokio::time::Instant::now() + ANSWER_WITHIN + WAIT;
        let mut got = Vec::new();
        while got.len() < want {
            if let Ok(r) = self.replies.lock().unwrap().try_recv() {
                got.push(r);
                continue;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "{} of {want} replies",
                got.len()
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        got
    }

    /// The next `want` replies that carry a message, opened by `d`; replies without one
    /// are skipped.
    async fn replies(&self, d: &Device, want: usize) -> Vec<Value> {
        let deadline = tokio::time::Instant::now() + WAIT;
        let mut got = Vec::new();
        while got.len() < want {
            if let Ok(r) = self.replies.lock().unwrap().try_recv() {
                got.extend(r.map(|r| d.open(&self.fx.keys, &r)));
                continue;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "{} of {want} replies",
                got.len()
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        got
    }

    /// No reply with a message comes within a moment.
    async fn no_reply(&self) {
        tokio::time::sleep(Duration::from_millis(200)).await;
        while let Ok(r) = self.replies.lock().unwrap().try_recv() {
            assert!(r.is_none(), "a reply came");
        }
    }

    async fn frame(&mut self) -> (AttemptId, Vec<u8>) {
        timeout(WAIT, self.frames.recv())
            .await
            .expect("a frame in time")
            .expect("frames")
    }

    /// Starts an attempt for `d` and answers it: the attempt and the host's `ice`.
    async fn answered(&self, d: &Device, attempt: [u8; 16]) -> (AttemptId, Ice) {
        self.send(d, &self.offer(attempt, &ice(1), json!({}))).await;
        let [id] = self.begun()[..] else {
            panic!("one attempt")
        };
        let host = ice(200);
        self.event(id, EventKind::Gathered(host.to_json()));
        let answers = self.replies(d, 1).await;
        assert_eq!(answers[0]["t"], "rtc.answer");
        (id, host)
    }

    /// The device side of the channel handshake on attempt `id`, in device mode.
    async fn handshake(&mut self, id: AttemptId, d: &Device) -> Channel {
        let (hs, m1) = DeviceHandshake::start(
            denrei_proto::handshake::Mode::Device,
            *self.fx.keys.sign.verifying_key(),
            id_of(d.sign.verifying_key()),
            Ephemeral::random(&mut OsRng),
        );
        self.event(id, EventKind::Frame(m1));
        let (on, m2) = self.frame().await;
        assert_eq!(on, id);
        let (m3, ch) = hs.finish(&m2, DeviceAuth::Key(&d.sign)).unwrap();
        self.event(id, EventKind::Frame(m3));
        ch
    }

    /// The next application message on the channel.
    async fn message(&mut self, ch: &mut Channel) -> Value {
        loop {
            let (_, f) = self.frame().await;
            if let Some(pt) = ch.open(&f).unwrap()
                && !pt.is_empty()
            {
                return serde_json::from_slice(&pt).unwrap();
            }
        }
    }
}

fn hello() -> Vec<u8> {
    serde_json::to_vec(&ClientMessage::Hello(Hello {
        app: AppInfo {
            version: "0".into(),
            build: None,
        },
        clock: crate::util::now_ms(),
        resume: Resume::default(),
        want: Want::default(),
        rev: None,
        min_rev: None,
    }))
    .unwrap()
}

#[tokio::test]
async fn an_offer_is_answered_and_the_channel_runs_on_the_data_channel() {
    let mut h = Harness::new().await;
    let d = h.device("phone");
    let attempt = random16();
    let offer = h.offer(attempt, &ice(1), json!({}));
    h.send(&d, &offer).await;
    let calls = h.calls();
    let [
        Call::Begin(id, within),
        Call::Apply(applied, remote, within2),
    ] = &calls[..]
    else {
        panic!("{calls:?}")
    };
    assert_eq!((applied, remote), (id, &ice(1)));
    // The offer's expiry, at most 60 s ahead.
    assert!(*within <= Duration::from_secs(60) && *within >= Duration::from_secs(59));
    assert_eq!(within, within2);

    // The reply waits for the answer.
    h.no_reply().await;
    let host = ice(200);
    h.event(*id, EventKind::Gathered(host.to_json()));
    let msg = h.replies(&d, 1).await.remove(0);
    assert_eq!(msg["t"], "rtc.answer");
    assert_eq!(msg["attempt"], b64(&attempt));
    assert_eq!(msg["expires"], offer["expires"]);
    assert_eq!(Ice::from_value(&msg["ice"]).unwrap(), host);
    assert_ne!(msg["id"], offer["id"]);

    h.event(*id, EventKind::Open("host 1.2.3.4".into()));
    let mut ch = h.handshake(*id, &d).await;
    h.event(*id, EventKind::Frame(ch.seal(&hello()).unwrap()));
    let welcome = h.message(&mut ch).await;
    assert_eq!(welcome["t"], "welcome", "{welcome}");
    // Every frame was taken in: m1, m3 and the hello.
    assert!(h.rtc.consumed.load(Ordering::SeqCst) >= 3);
    let st = h.i.status();
    assert_eq!(st.attempts, 1);
    assert_eq!(st.last.as_ref().map(|l| l.result), Some("connected"));

    // The attempt closes: so does the channel, and later offers for it are dropped.
    h.rtc.close(*id);
    until("the attempt to go", || h.i.status().attempts == 0).await;
    let again = h.offer(attempt, &ice(1), json!({}));
    h.send(&d, &again).await;
    assert!(h.begun().is_empty());
    assert_eq!(h.raw_replies(1).await, vec![None]);
}

#[tokio::test]
async fn a_repeated_offer_gets_the_kept_answer_and_other_ice_is_dropped() {
    let h = Harness::new().await;
    let d = h.device("phone");
    let attempt = random16();
    let first = h.offer(attempt, &ice(1), json!({}));
    h.send(&d, &first).await;
    let [id] = h.begun()[..] else { panic!() };
    // Before the answer is ready, a repeat waits for it too.
    h.send(&d, &h.offer(attempt, &ice(1), json!({}))).await;
    h.no_reply().await;
    h.event(id, EventKind::Gathered(ice(200).to_json()));
    let answers = h.replies(&d, 2).await;
    assert_eq!(answers[0]["ice"], answers[1]["ice"]);
    assert_ne!(answers[0]["id"], answers[1]["id"]);

    h.fx.advance(5);
    h.send(&d, &h.offer(attempt, &ice(1), json!({}))).await;
    let again = h.replies(&d, 1).await.remove(0);
    assert_eq!(again["t"], "rtc.answer");
    assert_eq!(again["ice"], answers[0]["ice"]);
    // The original expiry, with a fresh id.
    assert_eq!(again["expires"], first["expires"]);
    assert_ne!(again["id"], answers[0]["id"]);
    // The same sockets: nothing new started or applied.
    assert!(h.calls().is_empty());

    // Another ice for the same attempt: dropped.
    h.send(&d, &h.offer(attempt, &ice(2), json!({}))).await;
    assert_eq!(h.raw_replies(1).await, vec![None]);
    assert!(h.calls().is_empty());

    // Once the channel is open, a repeat gets nothing.
    h.event(id, EventKind::Open("host".into()));
    until("the channel to open", || {
        h.attempt(id, |a| a.open) == Some(true)
    })
    .await;
    h.send(&d, &h.offer(attempt, &ice(1), json!({}))).await;
    assert_eq!(h.raw_replies(1).await, vec![None]);
    assert!(h.calls().is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_answer_gathered_late_goes_back_on_a_repeat() {
    let h = Harness::new().await;
    let d = h.device("phone");
    let attempt = random16();
    h.send(&d, &h.offer(attempt, &ice(1), json!({}))).await;
    let [id] = h.begun()[..] else { panic!() };
    // Not gathered in time: the reply goes back without an answer, within the relay's wait.
    let start = tokio::time::Instant::now();
    assert_eq!(h.raw_replies(1).await, vec![None]);
    let waited = start.elapsed();
    assert!(waited >= ANSWER_WITHIN && waited < crate::relay::socket::HANDLE_WITHIN);
    assert!(h.attempt(id, |_| ()).is_some(), "the attempt stays");
    h.event(id, EventKind::Gathered(ice(200).to_json()));
    until("the answer to be kept", || {
        h.attempt(id, |a| a.answer.is_some()) == Some(true)
    })
    .await;
    // The device asks again: the answer is there at once.
    h.send(&d, &h.offer(attempt, &ice(1), json!({}))).await;
    let answer = h.replies(&d, 1).await.remove(0);
    assert_eq!(Ice::from_value(&answer["ice"]).unwrap(), ice(200));
    assert!(h.calls().is_empty());
}

#[tokio::test]
async fn an_attempt_that_closes_before_its_answer_gets_no_reply() {
    let h = Harness::new().await;
    let d = h.device("phone");
    h.send(&d, &h.offer(random16(), &ice(1), json!({}))).await;
    let [id] = h.begun()[..] else { panic!() };
    h.rtc.close(id);
    assert_eq!(h.raw_replies(1).await, vec![None]);
    let last = h.i.status().last.unwrap();
    assert_eq!(last.result, "failed");
}

#[tokio::test]
async fn an_attempt_stays_done_for_as_long_as_its_offer() {
    let h = Harness::new().await;
    let d = h.device("phone");
    let attempt = random16();
    let expires = h.fx.now() + 300;
    h.send(&d, &h.offer(attempt, &ice(1), json!({"expires": expires})))
        .await;
    let calls = h.calls();
    let [Call::Begin(id, within), ..] = calls[..] else {
        panic!("{calls:?}")
    };
    // The channel must open within a minute, however long the offer lasts.
    assert!(within <= Duration::from_secs(60));
    h.event(id, EventKind::Gathered(ice(200).to_json()));
    let answer = h.replies(&d, 1).await.remove(0);
    assert_eq!(answer["expires"], expires);
    h.rtc.close(id);
    until("the attempt to go", || h.attempt(id, |_| ()).is_none()).await;
    h.calls();
    h.fx.advance(120);
    h.send(&d, &h.offer(attempt, &ice(1), json!({"expires": expires})))
        .await;
    assert!(h.calls().is_empty());
    assert_eq!(h.raw_replies(1).await, vec![None]);
}

#[tokio::test]
async fn malformed_expired_and_replayed_offers_are_dropped() {
    let h = Harness::new().await;
    let d = h.device("phone");
    let mut short = ice(1);
    short.ufrag = "abc".into();
    let mut bad_candidate = ice(1);
    bad_candidate.candidates.push("1 1 1 8.8.8.8 0 host".into());
    let cases = [
        h.offer(random16(), &short, json!({})),
        h.offer(random16(), &bad_candidate, json!({})),
        h.offer(random16(), &ice(1), json!({"attempt": b64(&[1u8; 15])})),
        h.offer(random16(), &ice(1), json!({"expires": h.fx.now()})),
        h.offer(random16(), &ice(1), json!({"expires": h.fx.now() + 3600})),
    ];
    for msg in &cases {
        h.send(&d, msg).await;
        assert!(h.calls().is_empty(), "{msg}");
        assert_eq!(h.raw_replies(1).await, vec![None], "{msg}");
    }
    let ok = h.offer(random16(), &ice(1), json!({}));
    h.send(&d, &ok).await;
    assert_eq!(h.begun().len(), 1);
    // The same message again: a replay.
    h.send(&d, &ok).await;
    assert!(h.calls().is_empty());
    assert_eq!(h.raw_replies(1).await, vec![None]);
}

#[tokio::test]
async fn repeats_dont_count_against_the_limit() {
    let h = Harness::new().await;
    let d = h.device("phone");
    let attempt = random16();
    h.send(&d, &h.offer(attempt, &ice(1), json!({}))).await;
    let [id] = h.begun()[..] else { panic!() };
    h.event(id, EventKind::Gathered(ice(200).to_json()));
    assert_eq!(h.replies(&d, 1).await.remove(0)["t"], "rtc.answer");
    // Each repeat gets the answer, and they leave the limit to new attempts.
    for _ in 0..OFFERS_PER_MINUTE {
        h.send(&d, &h.offer(attempt, &ice(1), json!({}))).await;
    }
    let again = h.replies(&d, OFFERS_PER_MINUTE).await;
    assert!(again.iter().all(|m| m["t"] == "rtc.answer"));
    for _ in 1..OFFERS_PER_MINUTE {
        h.send(&d, &h.offer(random16(), &ice(1), json!({}))).await;
    }
    assert_eq!(h.begun().len(), OFFERS_PER_MINUTE - 1);
}

#[tokio::test]
async fn offers_per_device_and_open_attempts_are_limited() {
    let h = Harness::new().await;
    let devices: Vec<Device> = (0..3).map(|n| h.device(&format!("phone{n}"))).collect();
    for _ in 0..OFFERS_PER_MINUTE {
        h.send(&devices[0], &h.offer(random16(), &ice(1), json!({})))
            .await;
    }
    assert_eq!(h.begun().len(), OFFERS_PER_MINUTE);
    // The fifth in a minute: dropped without an answer.
    h.send(&devices[0], &h.offer(random16(), &ice(1), json!({})))
        .await;
    assert!(h.begun().is_empty());
    assert_eq!(h.raw_replies(1).await, vec![None]);

    for _ in 0..OFFERS_PER_MINUTE {
        h.send(&devices[1], &h.offer(random16(), &ice(1), json!({})))
            .await;
    }
    assert_eq!(h.begun().len(), MAX_ATTEMPTS - OFFERS_PER_MINUTE);
    // Eight attempts are open: the ninth is rejected as busy.
    let attempt = random16();
    h.send(&devices[2], &h.offer(attempt, &ice(1), json!({})))
        .await;
    assert!(h.begun().is_empty());
    let reject = h.replies(&devices[2], 1).await.remove(0);
    assert_eq!(reject["t"], "rtc.reject");
    assert_eq!(reject["code"], "busy");
    assert_eq!(reject["attempt"], b64(&attempt));
    assert_eq!(
        h.i.status().last.map(|l| (l.result, l.reason)),
        Some(("rejected", Some("busy".into())))
    );

    // A minute later the first device may offer again, once an attempt has closed.
    h.fx.advance(60);
    h.rtc.close(100);
    until("the attempt to go", || h.attempt(100, |_| ()).is_none()).await;
    h.calls();
    h.send(&devices[0], &h.offer(random16(), &ice(1), json!({})))
        .await;
    assert_eq!(h.begun().len(), 1);
}

#[tokio::test]
async fn m1_of_another_device_closes_the_attempt() {
    let mut h = Harness::new().await;
    let d = h.device("phone");
    let other = h.device("tablet");
    let (id, _) = h.answered(&d, random16()).await;
    h.event(id, EventKind::Open("host".into()));
    let (hs, m1) = DeviceHandshake::start(
        denrei_proto::handshake::Mode::Device,
        *h.fx.keys.sign.verifying_key(),
        id_of(other.sign.verifying_key()),
        Ephemeral::random(&mut OsRng),
    );
    h.event(id, EventKind::Frame(m1));
    let (_, refusal) = h.frame().await;
    assert!(hs.finish(&refusal, DeviceAuth::Key(&other.sign)).is_err());
    h.closed(id).await;
}

#[tokio::test]
async fn revoking_a_device_closes_its_attempts() {
    let mut h = Harness::new().await;
    let d = h.device("phone");
    let (open, _) = h.answered(&d, random16()).await;
    h.event(open, EventKind::Open("host".into()));
    let mut ch = h.handshake(open, &d).await;
    h.event(open, EventKind::Frame(ch.seal(&hello()).unwrap()));
    assert_eq!(h.message(&mut ch).await["t"], "welcome");
    h.send(&d, &h.offer(random16(), &ice(3), json!({}))).await;
    let [waiting] = h.begun()[..] else { panic!() };

    {
        let mut e = h.fx.e();
        e.revoke_device(&d.rec.id).unwrap();
        h.i.revoke(&d.rec.id);
    }
    let calls = h.calls();
    assert!(calls.contains(&Call::Close(open)) && calls.contains(&Call::Close(waiting)));
    // The attempt not open yet gets no answer.
    assert_eq!(h.raw_replies(1).await, vec![None]);
    until("the attempts to go", || h.i.status().attempts == 0).await;
    // Its offers are answered with its removal from now on.
    h.send(&d, &h.offer(random16(), &ice(1), json!({}))).await;
    assert!(h.begun().is_empty());
    assert_eq!(h.replies(&d, 1).await[0]["t"], "unpaired");
}

#[tokio::test]
async fn the_status_says_whether_the_relay_is_connected() {
    let h = Harness::new().await;
    let st = h.i.status();
    assert!(!st.enabled);
    assert_eq!(st.reason.as_deref(), Some("not connected to the relay"));
    h.fx.relay
        .set_status(crate::relay::RelayStatus::Connected { since: 1 });
    let st = h.i.status();
    assert!(st.enabled && st.reason.is_none());
}

#[tokio::test]
async fn the_status_says_when_an_answer_had_no_address() {
    let h = Harness::new().await;
    h.fx.relay
        .set_status(crate::relay::RelayStatus::Connected { since: 1 });
    let d = h.device("phone");
    h.send(&d, &h.offer(random16(), &ice(1), json!({}))).await;
    let [id] = h.begun()[..] else { panic!() };
    let mut empty = ice(200);
    empty.candidates.clear();
    h.event(id, EventKind::Gathered(empty.to_json()));
    // The answer still goes: the device's own checks may come through.
    assert_eq!(h.replies(&d, 1).await[0]["t"], "rtc.answer");
    let st = h.i.status();
    assert!(st.no_address);
    assert!(st.to_string().contains("Local Network"), "{st}");
    assert_eq!(serde_json::to_value(&st).unwrap()["no_address"], true);

    // The next answer with an address clears it.
    h.answered(&d, random16()).await;
    let st = h.i.status();
    assert!(!st.no_address);
    assert!(
        serde_json::to_value(&st)
            .unwrap()
            .get("no_address")
            .is_none()
    );
}

#[test]
fn pruning_keeps_one_candidate_per_family() {
    let mut i = ice(1);
    i.candidates = vec![
        "1 1 100 8.8.4.1 1000 srflx".into(),
        "2 1 90 2606:4700::1 1001 host".into(),
        "3 1 80 8.8.4.2 1002 host".into(),
        "4 1 70 2606:4700::2 1003 srflx".into(),
        "5 1 60 8.8.4.3 1004 host".into(),
    ];
    assert!(prune(&mut i));
    assert_eq!(i.candidates.len(), 4);
    assert!(i.candidates.iter().all(|c| !c.starts_with("5 ")));
    // The IPv6 server-reflexive one is kept over the host one before it.
    assert!(prune(&mut i));
    assert!(prune(&mut i));
    assert_eq!(
        i.candidates,
        vec![
            "1 1 100 8.8.4.1 1000 srflx".to_owned(),
            "4 1 70 2606:4700::2 1003 srflx".to_owned()
        ]
    );
    assert!(!prune(&mut i));
}

// ------------------------------------------------------------ pairing over the internet

/// A device pairing over the internet: its keys.
struct Pairer {
    d: Device,
}

impl Pairer {
    fn new() -> Self {
        Self {
            d: Device::new("new phone"),
        }
    }

    fn proof(&self, t: &[u8; 32], attempt: &[u8; 16]) -> Vec<u8> {
        pair_offer_proof(t, attempt, &self.d.rec.sign_key, &self.d.rec.box_key)
            .finalize()
            .into_bytes()
            .to_vec()
    }

    fn offer(&self, h: &Harness, t: &[u8; 32], attempt: [u8; 16], ice: &Ice) -> Value {
        signal(
            "pair.offer",
            h.fx.now() + 60,
            json!({
                "attempt": b64(&attempt), "ice": ice.to_value(),
                "ticket": b64(&sha256(&[t])), "sign_key": b64(&self.d.rec.sign_key),
                "box_key": b64(&self.d.rec.box_key), "proof": b64(&self.proof(t, &attempt)),
            }),
        )
    }
}

/// The `sender` of the pairing link's grant for ticket `t`.
fn pair_sender(t: &[u8; 32]) -> String {
    b64(&pub_bytes(pair_relay_key(t).verifying_key()))
}

impl Harness {
    /// Sends `msg` from `p` under the pairing grant of ticket `t`.
    async fn send_pair(&self, p: &Pairer, t: &[u8; 32], msg: &Value) {
        self.relay("pair", pair_sender(t), p.d.message(&self.fx.keys, msg))
            .await;
    }
}

#[test]
fn the_pairing_offer_proof_matches_the_vectors() {
    let file = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../protocol/vectors/denrei-1.json"
    );
    let v: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let o = &v["relay"]["pair_offer"];
    let hex = |k: &str| {
        data_encoding::HEXLOWER
            .decode(o[k].as_str().unwrap().as_bytes())
            .unwrap()
    };
    let ticket: [u8; 32] = hex("ticket").try_into().unwrap();
    let attempt: [u8; 16] = hex("attempt").try_into().unwrap();
    let proof = pair_offer_proof(&ticket, &attempt, &hex("sign_key"), &hex("box_key"));
    assert_eq!(proof.finalize().into_bytes().to_vec(), hex("proof"));
    assert_eq!(sha256(&[&ticket]).to_vec(), hex("ticket_hash"));
}

async fn pairing_harness() -> (Harness, [u8; 32], mpsc::Receiver<PairEvent>, Pairer) {
    let h = Harness::new().await;
    h.i.set_pair_over_internet(true);
    let (t, events) = h.fx.pairing.open();
    (h, t, events, Pairer::new())
}

#[tokio::test]
async fn pairing_over_the_data_channel_uses_the_reserved_ticket() {
    let (mut h, t, mut events, p) = pairing_harness().await;
    let attempt = random16();
    h.send_pair(&p, &t, &p.offer(&h, &t, attempt, &ice(1)))
        .await;
    let [id] = h.begun()[..] else { panic!() };
    assert_eq!(
        h.fx.pairing.reservation(&t),
        Some((attempt, p.d.rec.sign_key.clone()))
    );
    h.event(id, EventKind::Gathered(ice(200).to_json()));
    // Sealed to the offer's box key.
    let answer = h.replies(&p.d, 1).await.remove(0);
    assert_eq!(answer["t"], "rtc.answer");

    h.event(id, EventKind::Open("host".into()));
    let (hs, m1) = DeviceHandshake::start(
        denrei_proto::handshake::Mode::Pairing,
        *h.fx.keys.sign.verifying_key(),
        id_of(p.d.sign.verifying_key()),
        Ephemeral::random(&mut OsRng),
    );
    h.event(id, EventKind::Frame(m1));
    let (_, m2) = h.frame().await;
    let (m3, mut ch) = hs.finish(&m2, DeviceAuth::Ticket(&t)).unwrap();
    h.event(id, EventKind::Frame(m3));
    let request = PairRequest {
        t: "pair".into(),
        name: "new phone".into(),
        model: "iPhone".into(),
        sign_key: b64(&p.d.rec.sign_key),
        box_key: b64(&p.d.rec.box_key),
        proof: b64(&pairing_proof(&p.d.sign, &ch.th3).unwrap()),
        rev: None,
        min_rev: None,
    };
    h.event(
        id,
        EventKind::Frame(ch.seal(&serde_json::to_vec(&request).unwrap()).unwrap()),
    );
    let Some(PairEvent::Candidate { name, reply, .. }) =
        timeout(WAIT, events.recv()).await.unwrap()
    else {
        panic!("no candidate")
    };
    assert_eq!(name, "new phone");
    assert!(h.fx.pairing.is_claimed(&t));
    // The host names itself; the device confirms, then the Mac.
    assert_eq!(h.message(&mut ch).await["t"], "pair.host");
    let confirm = serde_json::to_vec(&crate::pairing::PairConfirm::new(true)).unwrap();
    h.event(id, EventKind::Frame(ch.seal(&confirm).unwrap()));
    reply.send(Some(true)).unwrap();
    let answer: PairResponse = serde_json::from_value(h.message(&mut ch).await).unwrap();
    assert!(answer.ok, "{:?}", answer.message);
    // The answer carries the device's grant for the relay.
    let grant = denrei_proto::relay::open_grant(&answer.host.unwrap().grant.unwrap()).unwrap();
    assert_eq!(grant.sender, p.d.sender());
    assert_eq!(grant.purpose, denrei_proto::relay::Purpose::Peer);
    assert!(matches!(
        timeout(WAIT, events.recv()).await.unwrap(),
        Some(PairEvent::Done { ok: true, .. })
    ));
    assert!(h.fx.e().active_device(&p.d.rec.id).is_some());
}

#[tokio::test]
async fn a_pairing_offer_that_fails_a_check_reserves_nothing() {
    let (h, t, _events, p) = pairing_harness().await;
    let attempt = random16();
    let good = p.offer(&h, &t, attempt, &ice(1));
    let mut cases = Vec::new();
    let mut m = good.clone();
    m["proof"] = json!(b64(&[0u8; 32]));
    cases.push(("a wrong proof", m));
    let mut m = good.clone();
    m["ticket"] = json!(b64(&[1u8; 32]));
    cases.push(("another ticket", m));
    let mut m = good.clone();
    let mut no_usable = ice(1);
    no_usable.candidates = vec!["1 1 2130706431 192.168.1.2 50000 host".into()];
    m["ice"] = no_usable.to_value();
    m["proof"] = json!(b64(&p.proof(&t, &attempt)));
    cases.push(("no usable candidate", m));
    // The signing key as the box key too, with a proof that covers it.
    let mut m = good.clone();
    m["box_key"] = json!(b64(&p.d.rec.sign_key));
    m["proof"] = json!(b64(&pair_offer_proof(
        &t,
        &attempt,
        &p.d.rec.sign_key,
        &p.d.rec.sign_key
    )
    .finalize()
    .into_bytes()));
    cases.push(("one key for both", m));
    let mut m = good.clone();
    m["t"] = json!("rtc.offer");
    cases.push(("not a pairing offer", m));
    for (what, msg) in &cases {
        h.send_pair(&p, &t, msg).await;
        assert!(h.calls().is_empty(), "{what}");
        assert_eq!(h.fx.pairing.reservation(&t), None, "{what}");
        assert_eq!(h.raw_replies(1).await, vec![None], "{what}");
    }
    // Under the grant of another ticket, or a paired device's.
    h.relay(
        "pair",
        pair_sender(&[9; 32]),
        p.d.message(&h.fx.keys, &good),
    )
    .await;
    h.relay("peer", p.d.sender(), p.d.message(&h.fx.keys, &good))
        .await;
    assert!(h.calls().is_empty());
    assert_eq!(h.raw_replies(2).await, vec![None, None]);
    // Pairing over the internet off: ignored too.
    h.i.set_pair_over_internet(false);
    h.send_pair(&p, &t, &good).await;
    assert!(h.calls().is_empty());
    h.i.set_pair_over_internet(true);
    h.send_pair(&p, &t, &p.offer(&h, &t, attempt, &ice(1)))
        .await;
    assert_eq!(h.begun().len(), 1);
}

#[tokio::test]
async fn the_ticket_has_one_reservation_released_only_by_its_attempt() {
    let (h, t, _events, p) = pairing_harness().await;
    let attempt = random16();
    h.send_pair(&p, &t, &p.offer(&h, &t, attempt, &ice(1)))
        .await;
    let [id] = h.begun()[..] else { panic!() };

    // Another attempt for the same ticket, even by the same device: pairing_closed.
    let second = random16();
    h.send_pair(&p, &t, &p.offer(&h, &t, second, &ice(2))).await;
    assert!(h.begun().is_empty());
    let reject = h.replies(&p.d, 1).await.remove(0);
    assert_eq!(
        (reject["code"].as_str(), reject["attempt"].as_str()),
        (Some("pairing_closed"), Some(b64(&second).as_str()))
    );
    assert_eq!(h.fx.pairing.reservation(&t).map(|r| r.0), Some(attempt));

    // A release for another attempt changes nothing; the attempt's close releases it.
    let key = pub_bytes(p.d.sign.verifying_key());
    assert!(!h.fx.pairing.release(&t, second, &key));
    assert!(!h.fx.pairing.release(&t, attempt, b"another key"));
    h.rtc.close(id);
    until("the reservation to be released", || {
        h.fx.pairing.reservation(&t).is_none()
    })
    .await;
    assert!(h.fx.pairing.open_ticket().is_some());
    // That attempt is done: offering it again is dropped. A new attempt may reserve.
    h.send_pair(&p, &t, &p.offer(&h, &t, attempt, &ice(1)))
        .await;
    assert!(h.begun().is_empty());
    let third = random16();
    h.send_pair(&p, &t, &p.offer(&h, &t, third, &ice(3))).await;
    assert_eq!(h.begun().len(), 1);
    assert_eq!(h.fx.pairing.reservation(&t).map(|r| r.0), Some(third));
}

#[tokio::test]
async fn a_pairing_offer_repeated_with_another_box_key_is_dropped() {
    let (h, t, _events, mut p) = pairing_harness().await;
    let attempt = random16();
    h.send_pair(&p, &t, &p.offer(&h, &t, attempt, &ice(1)))
        .await;
    let [id] = h.begun()[..] else { panic!() };
    h.no_reply().await;
    // The same attempt, ticket and signing key, with a proof for another box key.
    p.d.boxk = SecretKey::generate_from_rng(&mut OsRng);
    p.d.rec.box_key = sealed::box_public(&p.d.boxk).to_vec();
    h.send_pair(&p, &t, &p.offer(&h, &t, attempt, &ice(1)))
        .await;
    h.event(id, EventKind::Gathered(ice(200).to_json()));
    let replies = h.raw_replies(2).await;
    assert_eq!(
        replies.iter().filter(|r| r.is_none()).count(),
        1,
        "{replies:?}"
    );
    assert!(h.calls().is_empty());
}

#[tokio::test]
async fn a_local_pairing_that_proves_the_ticket_first_closes_the_reserved_attempt() {
    let (h, t, _events, p) = pairing_harness().await;
    h.send_pair(&p, &t, &p.offer(&h, &t, random16(), &ice(1)))
        .await;
    let [id] = h.begun()[..] else { panic!() };
    assert!(h.fx.pairing.claim(&t).is_some());
    assert_eq!(h.calls(), vec![Call::Close(id)]);
    tokio::time::sleep(Duration::from_millis(50)).await;
    // The ticket stays used up.
    assert!(h.fx.pairing.is_claimed(&t));
}

#[tokio::test]
async fn a_pairing_channel_must_use_the_offers_keys() {
    let (mut h, t, _events, p) = pairing_harness().await;
    let attempt = random16();
    h.send_pair(&p, &t, &p.offer(&h, &t, attempt, &ice(1)))
        .await;
    let [id] = h.begun()[..] else { panic!() };
    h.event(id, EventKind::Gathered(ice(200).to_json()));
    h.replies(&p.d, 1).await;
    h.event(id, EventKind::Open("host".into()));
    // The handshake of another device id: refused before the ticket is used.
    let stranger = SigningKey::generate_from_rng(&mut OsRng);
    let (hs, m1) = DeviceHandshake::start(
        denrei_proto::handshake::Mode::Pairing,
        *h.fx.keys.sign.verifying_key(),
        id_of(stranger.verifying_key()),
        Ephemeral::random(&mut OsRng),
    );
    h.event(id, EventKind::Frame(m1));
    let (_, refusal) = h.frame().await;
    assert!(hs.finish(&refusal, DeviceAuth::Ticket(&t)).is_err());
    h.closed(id).await;
    until("the reservation to be released", || {
        h.fx.pairing.reservation(&t).is_none()
    })
    .await;
    assert!(!h.fx.pairing.is_claimed(&t));
}

// ------------------------------------------------------------ on denrei-rtc itself

/// The daemon's internet path and a device, both on `denrei-rtc` over the loopback interface,
/// which only an `e2e-unsignaled-classes` build can use.
#[cfg(feature = "e2e-unsignaled-classes")]
mod live {
    use super::*;

    fn loopback() -> denrei_rtc::Config {
        denrei_rtc::Config {
            stun: Vec::new(),
            interfaces: Some(vec!["lo0".into(), "lo".into()]),
            port_mapping: false,
            e2e_allow_unsignaled_classes: true,
        }
    }

    /// The device's instance, with its events on a channel.
    struct DeviceRtc {
        rtc: denrei_rtc::Rtc,
        rx: mpsc::UnboundedReceiver<Event>,
    }

    impl DeviceRtc {
        fn new() -> Self {
            let (tx, rx) = mpsc::unbounded_channel();
            let rtc = denrei_rtc::Rtc::with_sink(loopback(), move |e| {
                let _ = tx.send(e);
            })
            .unwrap();
            Self { rtc, rx }
        }

        async fn next(&mut self) -> EventKind {
            let ev = timeout(Duration::from_secs(10), self.rx.recv())
                .await
                .expect("an event in time")
                .unwrap();
            if let EventKind::Closed { reason, detail } = &ev.kind {
                panic!("the device's attempt closed: {reason:?} {detail}");
            }
            ev.kind
        }

        async fn frame(&mut self, id: AttemptId) -> Vec<u8> {
            loop {
                if let EventKind::Frame(f) = self.next().await {
                    self.rtc.consumed(id, 1).unwrap();
                    return f;
                }
            }
        }
    }

    #[tokio::test]
    async fn offer_answer_and_a_channel_over_denrei_rtc() {
        let fx = Fixture::new();
        let ctx = Arc::new(LinkCtx {
            engine: fx.engine.clone(),
            keys: fx.keys.clone(),
            pairing: fx.pairing.clone(),
            channels: Default::default(),
            desk: None,
        });
        let _internet = Internet::start(ctx, fx.relay.clone(), loopback(), true);
        let d = fx.pair("phone");

        let mut dev = DeviceRtc::new();
        let a = dev
            .rtc
            .begin(denrei_rtc::Role::Device, Duration::from_secs(30))
            .unwrap();
        let EventKind::Gathered(offer_ice) = dev.next().await else {
            panic!("expected the device's candidates")
        };
        let attempt = random16();
        let offer = signal(
            "rtc.offer",
            fx.now() + 60,
            json!({"attempt": b64(&attempt), "ice": serde_json::from_str::<Value>(&offer_ice).unwrap()}),
        );
        let reply = fx
            .relay
            .handle("peer", &d.sender(), &d.message(&fx.keys, &offer))
            .await
            .expect("an answer");
        let answer = d.open(&fx.keys, &reply);
        assert_eq!(answer["t"], "rtc.answer");
        assert_eq!(answer["attempt"], b64(&attempt));
        let host_ice = Ice::from_value(&answer["ice"]).unwrap();
        dev.rtc
            .apply_remote(a, &host_ice, Duration::from_secs(10))
            .unwrap();
        loop {
            if matches!(dev.next().await, EventKind::Open(_)) {
                break;
            }
        }

        let (hs, m1) = DeviceHandshake::start(
            denrei_proto::handshake::Mode::Device,
            *fx.keys.sign.verifying_key(),
            id_of(d.sign.verifying_key()),
            Ephemeral::random(&mut OsRng),
        );
        dev.rtc.send(a, m1).unwrap();
        let m2 = dev.frame(a).await;
        let (m3, mut ch) = hs.finish(&m2, DeviceAuth::Key(&d.sign)).unwrap();
        dev.rtc.send(a, m3).unwrap();
        dev.rtc.send(a, ch.seal(&hello()).unwrap()).unwrap();
        let welcome: Value = loop {
            let f = dev.frame(a).await;
            if let Some(pt) = ch.open(&f).unwrap()
                && !pt.is_empty()
            {
                break serde_json::from_slice(&pt).unwrap();
            }
        };
        assert_eq!(welcome["t"], "welcome", "{welcome}");
    }
}

// ------------------------------------------------------------ hub

#[test]
fn a_hub_forwards_only_to_other_hosts_on_its_networks() {
    use crate::local::lan::Net;
    let nets = [
        Net::new(
            "192.168.1.7".parse().unwrap(),
            "255.255.255.0".parse().unwrap(),
        )
        .unwrap(),
        Net::new(
            "2001:db8:1:2::7".parse().unwrap(),
            "ffff:ffff:ffff:ffff::".parse().unwrap(),
        )
        .unwrap(),
    ];
    let ok = |s: &str| hub::forwardable(s.parse().unwrap(), &nets);
    assert!(ok("192.168.1.20:63335"));
    assert!(ok("[2001:db8:1:2::20]:63335"));
    // Its own address, another network, loopback, link-local, no port.
    assert!(!ok("192.168.1.7:63335"));
    assert!(!ok("192.168.2.20:63335"));
    assert!(!ok("8.8.8.8:63335"));
    assert!(!ok("127.0.0.1:63335"));
    assert!(!ok("169.254.1.2:63335"));
    assert!(!ok("[fe80::1]:63335"));
    assert!(!ok("192.168.1.20:0"));
    // An IPv4-mapped address counts as its IPv4 address.
    assert!(ok("[::ffff:192.168.1.20]:63335"));
}

#[test]
fn a_hub_connects_only_out_of_the_targets_interface() {
    use crate::local::lan::Net;
    let nets = [Net::new(
        "192.168.1.7".parse().unwrap(),
        "255.255.255.0".parse().unwrap(),
    )
    .unwrap()];
    let ok = |target: &str, local: &str| {
        hub::routed(target.parse().unwrap(), local.parse().unwrap(), &nets)
    };
    assert!(ok("192.168.1.20", "192.168.1.7"));
    assert!(ok("::ffff:192.168.1.20", "192.168.1.7"));
    // Out of another interface (a VPN's, say), or to another network.
    assert!(!ok("192.168.1.20", "10.8.0.2"));
    assert!(!ok("192.168.2.20", "192.168.1.7"));
}

#[tokio::test]
async fn a_hub_ignores_an_address_with_a_zone() {
    let h = Harness::new().await;
    h.i.set_hub(true);
    h.i.set_forward_check(|_| true);
    let d = h.device("phone");
    let offer = h.offer(
        random16(),
        &ice(1),
        json!({"forward": "[2001:db8::20%4]:63335"}),
    );
    h.send(&d, &offer).await;
    assert_eq!(h.raw_replies(1).await, vec![None]);
    assert!(h.begun().is_empty());
}

#[tokio::test]
async fn an_offer_to_relay_is_ignored_unless_the_mac_is_a_hub() {
    let h = Harness::new().await;
    h.i.set_forward_check(|_| true);
    let d = h.device("phone");
    let offer = h.offer(random16(), &ice(1), json!({"forward": "127.0.0.1:9"}));
    h.send(&d, &offer).await;
    assert_eq!(h.raw_replies(1).await, vec![None]);
    assert!(h.begun().is_empty());
}

#[tokio::test]
async fn a_hub_ignores_an_address_off_its_network() {
    let h = Harness::new().await;
    h.i.set_hub(true);
    h.i.set_forward_check(|_| false);
    let d = h.device("phone");
    let offer = h.offer(
        random16(),
        &ice(1),
        json!({"forward": "192.168.1.20:63335"}),
    );
    h.send(&d, &offer).await;
    assert_eq!(h.raw_replies(1).await, vec![None]);
    assert!(h.begun().is_empty());
}

#[tokio::test]
async fn a_hub_rejects_a_target_it_cant_reach() {
    let h = Harness::new().await;
    h.i.set_hub(true);
    h.i.set_forward_check(|_| true);
    // A port nothing listens on.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = closed.local_addr().unwrap();
    drop(closed);
    let d = h.device("phone");
    let attempt = random16();
    h.send(
        &d,
        &h.offer(attempt, &ice(1), json!({"forward": addr.to_string()})),
    )
    .await;
    let [id] = h.begun()[..] else { panic!() };
    h.event(id, EventKind::Gathered(ice(200).to_json()));
    let reply = h.replies(&d, 1).await.remove(0);
    assert_eq!(reply["t"], "rtc.reject");
    assert_eq!(reply["code"], "unreachable");
    assert_eq!(reply["attempt"], b64(&attempt));
    h.closed(id).await;
}

#[tokio::test]
async fn a_hub_relays_frames_unchanged_both_ways() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut h = Harness::new().await;
    h.i.set_hub(true);
    h.i.set_forward_check(|_| true);
    let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = target.local_addr().unwrap();
    let d = h.device("phone");
    h.send(
        &d,
        &h.offer(random16(), &ice(1), json!({"forward": addr.to_string()})),
    )
    .await;
    let [id] = h.begun()[..] else { panic!() };
    h.event(id, EventKind::Gathered(ice(200).to_json()));
    // The check's connection, closed at once.
    let (probe, _) = timeout(WAIT, target.accept()).await.unwrap().unwrap();
    drop(probe);
    let answer = h.replies(&d, 1).await.remove(0);
    assert_eq!(answer["t"], "rtc.answer");
    assert_eq!(h.i.status().attempts, 1);

    h.event(id, EventKind::Open("host 1.2.3.4".into()));
    let (mut conn, _) = timeout(WAIT, target.accept()).await.unwrap().unwrap();
    // The device's frame reaches the target with its length prefix, and nothing else.
    h.event(id, EventKind::Frame(b"m1 from the device".to_vec()));
    let mut got = vec![0u8; 4 + 18];
    timeout(WAIT, conn.read_exact(&mut got))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&got[..4], &18u32.to_be_bytes());
    assert_eq!(&got[4..], b"m1 from the device");
    until("the frame consumed", || {
        h.rtc.consumed.load(Ordering::SeqCst) == 1
    })
    .await;
    // The target's frame goes out on the data channel as it came.
    conn.write_all(&denrei_proto::local::encode_frame(b"m2 from the target").unwrap())
        .await
        .unwrap();
    let (on, frame) = h.frame().await;
    assert_eq!(
        (on, frame.as_slice()),
        (id, b"m2 from the target".as_slice())
    );
    // The target closing ends the attempt.
    drop(conn);
    h.closed(id).await;
}

#[tokio::test]
async fn a_relayed_channel_closing_closes_its_tcp_connection() {
    use tokio::io::AsyncReadExt;
    let h = Harness::new().await;
    h.i.set_hub(true);
    h.i.set_forward_check(|_| true);
    let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = target.local_addr().unwrap();
    let d = h.device("phone");
    h.send(
        &d,
        &h.offer(random16(), &ice(1), json!({"forward": addr.to_string()})),
    )
    .await;
    let [id] = h.begun()[..] else { panic!() };
    h.event(id, EventKind::Gathered(ice(200).to_json()));
    drop(timeout(WAIT, target.accept()).await.unwrap().unwrap());
    assert_eq!(h.replies(&d, 1).await[0]["t"], "rtc.answer");
    h.event(id, EventKind::Open("host 1.2.3.4".into()));
    let (mut conn, _) = timeout(WAIT, target.accept()).await.unwrap().unwrap();
    h.event(
        id,
        EventKind::Closed {
            reason: Reason::PeerClosed,
            detail: "the device closed it".into(),
        },
    );
    let mut buf = [0u8; 1];
    let n = timeout(WAIT, conn.read(&mut buf)).await.unwrap().unwrap();
    assert_eq!(n, 0);
}
