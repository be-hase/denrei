//! The internet path against a stand-in for `denrei-rtc` and the fake gateway of the push
//! tests: offers and their checks and limits, answers, the channel over the data channel,
//! revocation, and pairing with its reservation.

use std::collections::HashMap;
use std::sync::atomic::AtomicU64;

use denrei_proto::handshake::{Channel, DeviceAuth, DeviceHandshake, Ephemeral, pairing_proof};
use denrei_proto::ids::{id_of, pub_bytes};
use denrei_proto::push::{DEVICE_ADDRESS_LIFETIME, RequestBody};
use denrei_proto::{AppInfo, ClientMessage, Hello, Resume, Want};
use denrei_rtc::Reason;
use p256::ecdsa::SigningKey;
use rand_core::{OsRng, RngCore};
use tokio::time::timeout;

use super::*;
use crate::pairing::{PairEvent, PairRequest, PairResponse};
use crate::push::tests::{Device, Fixture, binding, signal};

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

struct Harness {
    fx: Fixture,
    i: Internet,
    rtc: Arc<FakeRtc>,
    frames: mpsc::UnboundedReceiver<(AttemptId, Vec<u8>)>,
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
        let fx = Fixture::new().await.bound().await;
        let rtc = Arc::new(FakeRtc::default());
        let ctx = Arc::new(LinkCtx {
            engine: fx.engine.clone(),
            keys: fx.keys.clone(),
            pairing: fx.pairing.clone(),
            channels: Default::default(),
        });
        let i = Internet::new(ctx, fx.push.clone(), rtc.clone(), false);
        let (tx, rx) = mpsc::unbounded_channel();
        let (out_tx, frames) = mpsc::unbounded_channel();
        *rtc.events.lock().unwrap() = Some(tx);
        *rtc.out.lock().unwrap() = Some(out_tx);
        tokio::spawn(Internet::run(i.downgrade(), rx));
        // The binding's requests are done with.
        fx.gw.take("/v1/push");
        Self { fx, i, rtc, frames }
    }

    /// A paired device with an app address.
    fn device(&self, name: &str) -> Device {
        let d = self.fx.pair(name);
        self.fx.give_address(&d, 1);
        d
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

    async fn send(&self, d: &Device, msg: &Value) {
        self.fx.push.dispatch(d.push(&self.fx.keys, msg)).await;
    }

    /// The pushes sent to the gateway within a moment, opened by `d`.
    async fn pushes(&self, d: &Device, want: usize) -> Vec<(RequestBody, Value)> {
        let until = tokio::time::Instant::now() + WAIT;
        let mut got = Vec::new();
        loop {
            got.extend(self.fx.gw.take("/v1/push"));
            if got.len() >= want || tokio::time::Instant::now() > until {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        got.iter().map(|p| d.open(&self.fx.keys, p)).collect()
    }

    async fn no_push(&self) {
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(self.fx.gw.take("/v1/push").is_empty());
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
        let answers = self.pushes(d, 1).await;
        assert_eq!(answers.len(), 1);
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

    let host = ice(200);
    h.event(*id, EventKind::Gathered(host.to_json()));
    let answers = h.pushes(&d, 1).await;
    let [(req, msg)] = &answers[..] else {
        panic!("{answers:?}")
    };
    assert_eq!(req.urgent, Some(true));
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
    h.no_push().await;
}

#[tokio::test]
async fn a_repeated_offer_gets_the_cached_answer_and_other_ice_is_dropped() {
    let h = Harness::new().await;
    let d = h.device("phone");
    let attempt = random16();
    let first = h.offer(attempt, &ice(1), json!({}));
    h.send(&d, &first).await;
    let [id] = h.begun()[..] else { panic!() };
    // Before the answer is ready, a repeat changes nothing.
    h.send(&d, &h.offer(attempt, &ice(1), json!({}))).await;
    h.no_push().await;
    h.event(id, EventKind::Gathered(ice(200).to_json()));
    let first_answer = h.pushes(&d, 1).await.remove(0).1;

    h.fx.advance(5);
    h.send(&d, &h.offer(attempt, &ice(1), json!({}))).await;
    let again = h.pushes(&d, 1).await.remove(0).1;
    assert_eq!(again["t"], "rtc.answer");
    assert_eq!(again["ice"], first_answer["ice"]);
    // The original expiry, with a fresh id.
    assert_eq!(again["expires"], first["expires"]);
    assert_ne!(again["id"], first_answer["id"]);
    // The same sockets: nothing new started or applied.
    assert!(h.calls().is_empty());

    // Another ice for the same attempt: dropped.
    h.send(&d, &h.offer(attempt, &ice(2), json!({}))).await;
    h.no_push().await;
    assert!(h.calls().is_empty());

    // Once the channel is open, a repeat gets nothing.
    h.event(id, EventKind::Open("host".into()));
    until("the channel to open", || {
        h.attempt(id, |a| a.open) == Some(true)
    })
    .await;
    h.send(&d, &h.offer(attempt, &ice(1), json!({}))).await;
    h.no_push().await;
    assert!(h.calls().is_empty());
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
    let answer = h.pushes(&d, 1).await.remove(0).1;
    assert_eq!(answer["expires"], expires);
    h.rtc.close(id);
    until("the attempt to go", || h.attempt(id, |_| ()).is_none()).await;
    h.calls();
    h.fx.advance(120);
    h.send(&d, &h.offer(attempt, &ice(1), json!({"expires": expires})))
        .await;
    assert!(h.calls().is_empty());
    h.no_push().await;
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
    }
    let ok = h.offer(random16(), &ice(1), json!({}));
    h.send(&d, &ok).await;
    assert_eq!(h.begun().len(), 1);
    // The same message again: a replay.
    h.send(&d, &ok).await;
    assert!(h.calls().is_empty());
    h.no_push().await;
}

#[tokio::test]
async fn repeats_dont_count_and_a_batch_of_them_gets_one_answer() {
    let h = Harness::new().await;
    let d = h.device("phone");
    let attempt = random16();
    h.send(&d, &h.offer(attempt, &ice(1), json!({}))).await;
    let [id] = h.begun()[..] else { panic!() };
    h.event(id, EventKind::Gathered(ice(200).to_json()));
    assert_eq!(h.pushes(&d, 1).await.remove(0).1["t"], "rtc.answer");
    // Repeats that APNs held and delivers with the offer: no second answer, and they leave
    // the limit to new attempts.
    for _ in 0..OFFERS_PER_MINUTE {
        h.send(&d, &h.offer(attempt, &ice(1), json!({}))).await;
    }
    h.no_push().await;
    for _ in 1..OFFERS_PER_MINUTE {
        h.send(&d, &h.offer(random16(), &ice(1), json!({}))).await;
    }
    assert_eq!(h.begun().len(), OFFERS_PER_MINUTE - 1);
    // Once the gap has passed, a repeat gets the answer again.
    h.fx.advance(REPEAT_GAP);
    h.send(&d, &h.offer(attempt, &ice(1), json!({}))).await;
    assert_eq!(h.pushes(&d, 1).await.remove(0).1["t"], "rtc.answer");
    h.no_push().await;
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
    h.no_push().await;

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
    let reject = h.pushes(&devices[2], 1).await.remove(0).1;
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
async fn an_offer_with_a_reply_answers_there_and_keeps_the_address() {
    let h = Harness::new().await;
    // A paired device whose address the host doesn't have.
    let d = h.fx.pair("phone");
    let reply = d.address(&h.fx.keys, "ios", 3, h.fx.now());
    let offer = h.offer(random16(), &ice(1), json!({"reply": reply}));
    h.send(&d, &offer).await;
    let [id] = h.begun()[..] else { panic!() };
    h.event(id, EventKind::Gathered(ice(200).to_json()));
    let pushes = h.pushes(&d, 2).await;
    let kinds: Vec<&str> = pushes
        .iter()
        .map(|(_, m)| m["t"].as_str().unwrap())
        .collect();
    assert!(kinds.contains(&"rtc.answer"), "{kinds:?}");
    // The address is acknowledged like one from push.addresses.
    assert!(kinds.contains(&"address.ack"), "{kinds:?}");
    let answer = pushes.iter().find(|(_, m)| m["t"] == "rtc.answer").unwrap();
    assert_eq!(answer.0.address_sig, reply.sig);
    let now = h.fx.now();
    assert_eq!(h.fx.e().device_address(&d.rec.id, "ios", now), Some(reply));
}

#[tokio::test]
async fn the_reply_of_an_offer_that_is_dropped_is_not_kept() {
    let h = Harness::new().await;
    let d = h.device("phone");
    let had = h.fx.e().device_address(&d.rec.id, "ios", h.fx.now());
    let attempt = random16();
    h.send(&d, &h.offer(attempt, &ice(1), json!({}))).await;
    for _ in 1..OFFERS_PER_MINUTE {
        h.send(&d, &h.offer(random16(), &ice(1), json!({}))).await;
    }
    assert_eq!(h.begun().len(), OFFERS_PER_MINUTE);
    // Over the limit, for a changed ice, or for a finished attempt: the reply stays out.
    let reply = d.address(&h.fx.keys, "ios", 3, h.fx.now());
    let with_reply = json!({"reply": reply});
    h.send(&d, &h.offer(random16(), &ice(1), with_reply.clone()))
        .await;
    h.fx.advance(60);
    h.send(&d, &h.offer(attempt, &ice(2), with_reply.clone()))
        .await;
    h.rtc.close(100);
    until("the attempt to go", || h.attempt(100, |_| ()).is_none()).await;
    h.send(&d, &h.offer(attempt, &ice(1), with_reply.clone()))
        .await;
    assert_eq!(h.fx.e().device_address(&d.rec.id, "ios", h.fx.now()), had);
    // Nor is it acknowledged: nothing goes out at all.
    h.no_push().await;
}

#[tokio::test]
async fn an_offer_without_an_address_fails_and_says_why() {
    let h = Harness::new().await;
    let d = h.fx.pair("phone");
    h.send(&d, &h.offer(random16(), &ice(1), json!({}))).await;
    assert!(h.calls().is_empty());
    let last = h.i.status().last.unwrap();
    assert_eq!(
        (last.result, last.reason.as_deref()),
        ("failed", Some("no_push_address"))
    );
}

#[tokio::test]
async fn a_refused_answer_leaves_the_attempt_to_a_repeat() {
    let h = Harness::new().await;
    let d = h.device("phone");
    let attempt = random16();
    h.send(&d, &h.offer(attempt, &ice(1), json!({}))).await;
    let [id] = h.begun()[..] else { panic!() };
    // The gateway has dropped the address the host has.
    h.fx.gw
        .answer(|path, _| (path == "/v1/push").then(|| (410, None, json!({"error": "gone"}))));
    h.event(id, EventKind::Gathered(ice(200).to_json()));
    assert_eq!(h.pushes(&d, 1).await.len(), 1);
    until("the refusal to be noted", || {
        h.attempt(id, |a| a.undelivered.is_some()) == Some(true)
    })
    .await;
    assert!(h.calls().is_empty(), "the attempt stays");
    assert_eq!(h.fx.e().device_address(&d.rec.id, "ios", h.fx.now()), None);

    // The device repeats the offer with a newer address: the answer gets there.
    h.fx.gw.answer(|_, _| None);
    let reply = d.address(&h.fx.keys, "ios", 3, h.fx.now());
    h.send(&d, &h.offer(attempt, &ice(1), json!({"reply": reply})))
        .await;
    let pushes = h.pushes(&d, 2).await;
    let answer = pushes.iter().find(|(_, m)| m["t"] == "rtc.answer").unwrap();
    assert_eq!(answer.0.address_sig, reply.sig);
    h.event(id, EventKind::Open("host".into()));
    until("the channel to open", || {
        h.i.status().last.map(|l| l.result) == Some("connected")
    })
    .await;
    assert!(!h.calls().contains(&Call::Close(id)));
}

#[tokio::test]
async fn an_answer_held_back_by_the_gateway_goes_out_on_a_repeat() {
    let h = Harness::new().await;
    let d = h.device("phone");
    let (first, second) = (random16(), random16());
    h.send(&d, &h.offer(first, &ice(1), json!({}))).await;
    h.send(&d, &h.offer(second, &ice(2), json!({}))).await;
    let [a, b] = h.begun()[..] else { panic!() };
    // The device's pushes are rate limited for 5 s.
    h.fx.gw.answer(|path, _| {
        (path == "/v1/push").then(|| (429, Some(5), json!({"error": "rate_limited"})))
    });
    h.event(a, EventKind::Gathered(ice(200).to_json()));
    assert_eq!(h.pushes(&d, 1).await.len(), 1);
    h.fx.gw.answer(|_, _| None);
    // The second answer waits for the limit without leaving.
    h.event(b, EventKind::Gathered(ice(201).to_json()));
    h.no_push().await;
    // After it, a repeat gets the cached answer.
    h.fx.advance(6);
    h.send(&d, &h.offer(second, &ice(2), json!({}))).await;
    let again = h.pushes(&d, 1).await;
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].1["t"], "rtc.answer");
    assert_eq!(again[0].1["attempt"], b64(&second));
    assert_eq!(Ice::from_value(&again[0].1["ice"]).unwrap(), ice(201));
    assert!(h.calls().is_empty());
}

#[tokio::test]
async fn an_attempt_whose_answer_never_got_through_says_why() {
    let h = Harness::new().await;
    let d = h.device("phone");
    h.send(&d, &h.offer(random16(), &ice(1), json!({}))).await;
    let [id] = h.begun()[..] else { panic!() };
    h.fx.gw
        .answer(|path, _| (path == "/v1/push").then(|| (502, None, json!({"error": "apns"}))));
    h.event(id, EventKind::Gathered(ice(200).to_json()));
    until("the refusal to be noted", || {
        h.attempt(id, |a| a.undelivered.is_some()) == Some(true)
    })
    .await;
    assert!(h.calls().is_empty(), "the attempt lives to its deadline");
    // Its deadline passes.
    h.rtc.close(id);
    until("the attempt to go", || h.attempt(id, |_| ()).is_none()).await;
    let last = h.i.status().last.unwrap();
    assert_eq!(last.result, "failed");
    assert!(last.reason.unwrap().starts_with("gateway"));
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
    let pending = random16();
    h.send(&d, &h.offer(pending, &ice(3), json!({}))).await;
    let [waiting] = h.begun()[..] else { panic!() };

    {
        let mut e = h.fx.e();
        e.revoke_device(&d.rec.id).unwrap();
        h.i.revoke(&d.rec.id);
    }
    let calls = h.calls();
    assert!(calls.contains(&Call::Close(open)) && calls.contains(&Call::Close(waiting)));
    // The attempt not open yet hears why, at the address its offer had.
    let reject = h.pushes(&d, 1).await.remove(0).1;
    assert_eq!(
        (reject["t"].as_str(), reject["code"].as_str()),
        (Some("rtc.reject"), Some("revoked"))
    );
    assert_eq!(reject["attempt"], b64(&pending));
    until("the attempts to go", || h.i.status().attempts == 0).await;
    // Its offers are ignored from now on.
    h.send(&d, &h.offer(random16(), &ice(1), json!({}))).await;
    assert!(h.begun().is_empty());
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

/// A device pairing over the internet: its keys and its address for the host.
struct Pairer {
    d: Device,
    reply: Signed,
}

impl Pairer {
    fn new(h: &Harness) -> Self {
        let d = Device::new("new phone");
        let owner = b64(&pub_bytes(d.sign.verifying_key()));
        let now = h.fx.now();
        let reply = Address::issue(
            &d.sign,
            binding(
                "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210",
                "ios",
                &owner,
                now,
            ),
            h.fx.keys.sign.verifying_key(),
            Purpose::Peer,
            1,
            now + DEVICE_ADDRESS_LIFETIME,
        )
        .unwrap();
        Self { d, reply }
    }

    fn proof(&self, t: &[u8; 32], attempt: &[u8; 16]) -> Vec<u8> {
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(t).unwrap();
        mac.update(PAIR_OFFER_CONTEXT);
        mac.update(attempt);
        mac.update(&self.d.rec.sign_key);
        mac.update(&self.d.rec.box_key);
        mac.update(&sha256(&[
            self.reply.body.as_bytes(),
            b".",
            self.reply.sig.as_bytes(),
        ]));
        mac.finalize().into_bytes().to_vec()
    }

    fn offer(&self, h: &Harness, t: &[u8; 32], attempt: [u8; 16], ice: &Ice) -> Value {
        signal(
            "pair.offer",
            h.fx.now() + 60,
            json!({
                "attempt": b64(&attempt), "ice": ice.to_value(), "reply": self.reply,
                "ticket": b64(&sha256(&[t])), "sign_key": b64(&self.d.rec.sign_key),
                "box_key": b64(&self.d.rec.box_key), "proof": b64(&self.proof(t, &attempt)),
            }),
        )
    }
}

async fn pairing_harness() -> (Harness, [u8; 32], mpsc::Receiver<PairEvent>, Pairer) {
    let h = Harness::new().await;
    h.i.set_pair_over_internet(true);
    let (t, events) = h.fx.pairing.open();
    let p = Pairer::new(&h);
    (h, t, events, p)
}

#[tokio::test]
async fn pairing_over_the_data_channel_uses_the_reserved_ticket() {
    let (mut h, t, mut events, p) = pairing_harness().await;
    let attempt = random16();
    h.send(&p.d, &p.offer(&h, &t, attempt, &ice(1))).await;
    let [id] = h.begun()[..] else { panic!() };
    assert_eq!(
        h.fx.pairing.reservation(&t),
        Some((attempt, p.d.rec.sign_key.clone()))
    );
    h.event(id, EventKind::Gathered(ice(200).to_json()));
    let (req, answer) = h.pushes(&p.d, 1).await.remove(0);
    assert_eq!(answer["t"], "rtc.answer");
    assert_eq!(req.address_sig, p.reply.sig);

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
        proof: b64(&pairing_proof(&p.d.sign, &ch.th3)),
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
    // A reply for another sender: the proof covers it, the check doesn't pass.
    let other = Pairer {
        reply: Address::issue(
            &p.d.sign,
            binding("aa", "ios", &b64(&p.d.rec.sign_key), h.fx.now()),
            p.d.sign.verifying_key(),
            Purpose::Peer,
            1,
            h.fx.now() + 3600,
        )
        .unwrap(),
        d: Device {
            rec: p.d.rec.clone(),
            sign: p.d.sign.clone(),
            boxk: p.d.boxk.clone(),
        },
    };
    cases.push((
        "a reply for another sender",
        other.offer(&h, &t, attempt, &ice(1)),
    ));
    // A reply that is the QR code's kind of address.
    let pair_kind = Pairer {
        reply: Address::issue(
            &p.d.sign,
            binding("aa", "ios", &b64(&p.d.rec.sign_key), h.fx.now()),
            h.fx.keys.sign.verifying_key(),
            Purpose::Pair,
            1,
            h.fx.now() + 3600,
        )
        .unwrap(),
        d: Device {
            rec: p.d.rec.clone(),
            sign: p.d.sign.clone(),
            boxk: p.d.boxk.clone(),
        },
    };
    cases.push((
        "a pairing address as reply",
        pair_kind.offer(&h, &t, attempt, &ice(1)),
    ));
    for (what, msg) in &cases {
        h.send(&p.d, msg).await;
        assert!(h.calls().is_empty(), "{what}");
        assert_eq!(h.fx.pairing.reservation(&t), None, "{what}");
    }
    h.no_push().await;
    // Pairing over the internet off: ignored too.
    h.i.set_pair_over_internet(false);
    h.send(&p.d, &good).await;
    assert!(h.calls().is_empty());
    h.i.set_pair_over_internet(true);
    h.send(&p.d, &p.offer(&h, &t, attempt, &ice(1))).await;
    assert_eq!(h.begun().len(), 1);
}

#[tokio::test]
async fn the_ticket_has_one_reservation_released_only_by_its_attempt() {
    let (h, t, _events, p) = pairing_harness().await;
    let attempt = random16();
    h.send(&p.d, &p.offer(&h, &t, attempt, &ice(1))).await;
    let [id] = h.begun()[..] else { panic!() };

    // Another attempt for the same ticket, even by the same device: pairing_closed.
    let second = random16();
    h.send(&p.d, &p.offer(&h, &t, second, &ice(2))).await;
    assert!(h.begun().is_empty());
    let reject = h.pushes(&p.d, 1).await.remove(0).1;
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
    h.send(&p.d, &p.offer(&h, &t, attempt, &ice(1))).await;
    assert!(h.begun().is_empty());
    let third = random16();
    h.send(&p.d, &p.offer(&h, &t, third, &ice(3))).await;
    assert_eq!(h.begun().len(), 1);
    assert_eq!(h.fx.pairing.reservation(&t).map(|r| r.0), Some(third));
}

#[tokio::test]
async fn a_local_pairing_that_proves_the_ticket_first_closes_the_reserved_attempt() {
    let (h, t, _events, p) = pairing_harness().await;
    h.send(&p.d, &p.offer(&h, &t, random16(), &ice(1))).await;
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
    h.send(&p.d, &p.offer(&h, &t, attempt, &ice(1))).await;
    let [id] = h.begun()[..] else { panic!() };
    h.event(id, EventKind::Gathered(ice(200).to_json()));
    h.pushes(&p.d, 1).await;
    h.event(id, EventKind::Open("host".into()));
    // The handshake of another device id: refused before the ticket is used.
    let stranger = SigningKey::random(&mut OsRng);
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
        let fx = Fixture::new().await.bound().await;
        fx.gw.take("/v1/push");
        let ctx = Arc::new(LinkCtx {
            engine: fx.engine.clone(),
            keys: fx.keys.clone(),
            pairing: fx.pairing.clone(),
            channels: Default::default(),
        });
        let _internet = Internet::start(ctx, fx.push.clone(), loopback(), true);
        let d = fx.pair("phone");
        fx.give_address(&d, 1);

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
        fx.push.dispatch(d.push(&fx.keys, &offer)).await;

        let until = tokio::time::Instant::now() + Duration::from_secs(10);
        let answer = loop {
            if let Some(p) = fx.gw.take("/v1/push").pop() {
                break d.open(&fx.keys, &p).1;
            }
            assert!(tokio::time::Instant::now() < until, "no answer");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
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
