//! The internet path in the daemon (docs/spec/04-transport.md#internet-path).
//!
//! Offers arrive as sealed pushes that the Mac app hands over: `rtc.offer` from a paired
//! device, `pair.offer` from a device pairing with the open ticket. Each accepted offer
//! starts one `denrei-rtc` attempt, whose answer goes back as a sealed push through the gateway.
//! Once the attempt's data channel opens, its frames run through the same channel handshake
//! and application protocol as a local connection ([`crate::link`]).
//!
//! An attempt is keyed by the authenticated peer, the mode and the attempt id. Its remote
//! `ice` is applied once; a repeated offer with the same `ice` gets the cached answer again,
//! one with another `ice` is dropped, and so is any message for an attempt that is done.

mod session;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use denrei_proto::ids::{b64, decode_id, parse_pub, sha256, unb64};
use denrei_proto::push::{Address, Purpose, Signed};
use denrei_proto::rtc::{Candidate, Ice};
use denrei_proto::sealed::{self, Kind};
use denrei_rtc::{AttemptId, Event, EventKind, Rtc};
use hmac::{Hmac, Mac};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::Sha256;
use tokio::sync::{mpsc, watch};
use tokio::task::AbortHandle;

use crate::link::{Expect, LinkCtx};
use crate::push::{PushService, Recipient, SendFailure, random_id};
use crate::store::DeviceRec;

/// Attempts open at once (docs/spec/04-transport.md#signaling).
pub const MAX_ATTEMPTS: usize = 8;
/// Offers answered per peer in a minute. Repeats of an attempt don't count.
pub const OFFERS_PER_MINUTE: usize = 4;
/// A repeated offer gets the cached answer again at most this often, in seconds: a batch
/// of repeats that APNs held and delivers at once gets one answer. After the gateway refused
/// the answer, a repeat gets it at once, and counts against `OFFERS_PER_MINUTE`.
pub const REPEAT_GAP: u64 = 5;
/// An attempt's data channel opens within this many seconds of its offer.
const ATTEMPT_LIFETIME: u64 = 60;
/// Whether the daemon answers `pair.offer`, and pairing links carry the pairing push
/// address (`pa`), so devices can pair over the internet path.
pub const PAIR_OVER_INTERNET: bool = true;
const PAIR_OFFER_CONTEXT: &[u8] = b"denrei-pair-offer/1";
/// How logs name a device that is pairing.
const PAIRING_DEVICE: &str = "a pairing device";

/// What carries the attempts: `denrei-rtc`, or a stand-in in tests. Calls never block.
pub trait Backend: Send + Sync + 'static {
    /// Starts a host attempt whose channel must open within `open_within`.
    fn begin(&self, open_within: Duration) -> Result<AttemptId, denrei_rtc::Error>;
    fn apply_remote(
        &self,
        id: AttemptId,
        ice: &Ice,
        open_within: Duration,
    ) -> Result<(), denrei_rtc::Error>;
    fn send(&self, id: AttemptId, frame: Vec<u8>) -> Result<(), denrei_rtc::Error>;
    fn consumed(&self, id: AttemptId, n: u32) -> Result<(), denrei_rtc::Error>;
    fn close(&self, id: AttemptId);
}

/// One `denrei-rtc` instance, started with the first attempt, and started anew when a panic
/// stopped it. Every attempt of a stopped instance still gets its `closed`.
struct Live {
    config: denrei_rtc::Config,
    sink: mpsc::UnboundedSender<Event>,
    rtc: Mutex<Option<Rtc>>,
}

impl Live {
    fn with<T>(
        &self,
        start: bool,
        f: impl FnOnce(&Rtc) -> Result<T, denrei_rtc::Error>,
    ) -> Result<T, denrei_rtc::Error> {
        let mut rtc = self.rtc.lock().unwrap_or_else(|e| e.into_inner());
        if rtc.is_none() && start {
            let sink = self.sink.clone();
            match Rtc::with_sink(self.config.clone(), move |e| {
                let _ = sink.send(e);
            }) {
                Ok(r) => *rtc = Some(r),
                Err(e) => {
                    tracing::error!(error = %e, "cannot start denrei-rtc");
                    return Err(denrei_rtc::Error::Closed);
                }
            }
        }
        let r = f(rtc.as_ref().ok_or(denrei_rtc::Error::Closed)?);
        if r.as_ref().err() == Some(&denrei_rtc::Error::Poisoned) {
            tracing::error!("denrei-rtc stopped after a panic; the next attempt starts it anew");
            *rtc = None;
        }
        r
    }
}

impl Backend for Live {
    fn begin(&self, open_within: Duration) -> Result<AttemptId, denrei_rtc::Error> {
        self.with(true, |r| r.begin(denrei_rtc::Role::Host, open_within))
    }

    fn apply_remote(
        &self,
        id: AttemptId,
        ice: &Ice,
        open_within: Duration,
    ) -> Result<(), denrei_rtc::Error> {
        self.with(false, |r| r.apply_remote(id, ice, open_within))
    }

    fn send(&self, id: AttemptId, frame: Vec<u8>) -> Result<(), denrei_rtc::Error> {
        self.with(false, |r| r.send(id, frame))
    }

    fn consumed(&self, id: AttemptId, n: u32) -> Result<(), denrei_rtc::Error> {
        self.with(false, |r| r.consumed(id, n))
    }

    fn close(&self, id: AttemptId) {
        let _ = self.with(false, |r| r.close(id));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Mode {
    Device,
    Pairing,
}

impl Mode {
    fn as_str(self) -> &'static str {
        match self {
            Mode::Device => "device",
            Mode::Pairing => "pairing",
        }
    }
}

/// An attempt's identity: the authenticated peer (a device id), the mode and the attempt id.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    peer: String,
    mode: Mode,
    attempt: [u8; 16],
}

/// The ticket reservation of a pairing attempt and the keys its `pair.offer` carried.
#[derive(Debug, Clone)]
struct PairBind {
    ticket: [u8; 32],
    sign_key: Vec<u8>,
    box_key: Vec<u8>,
}

struct Attempt {
    key: Key,
    /// The remote `ice` as applied.
    ice: Ice,
    /// Unix time: the offer's expiry, which the answer carries too. The attempt is done
    /// for as long.
    expires: u64,
    /// Where the answer goes: for a paired device, the address it was last sent to.
    to: Recipient,
    /// The device mode's enrollment, checked again before each push.
    device: Option<DeviceRec>,
    pairing: Option<PairBind>,
    /// The answer's `ice` once gathered (and pruned to fit a push).
    answer: Option<Value>,
    /// Why the attempt failed on this side, ahead of its `closed`.
    failure: Option<String>,
    open: bool,
    /// The data channel's frames, for the session.
    frames: Option<mpsc::UnboundedSender<Vec<u8>>>,
    /// Frames handed to SCTP so far.
    written: Option<watch::Sender<u64>>,
    task: Option<AbortHandle>,
    /// The device was revoked: nothing more is answered.
    revoked: bool,
    /// Why the gateway refused an answer, while none was delivered.
    undelivered: Option<String>,
    /// The gateway took an answer.
    delivered: bool,
    /// Unix time an answer last went out (`REPEAT_GAP`).
    answered_at: Option<u64>,
}

/// The last attempt's outcome, for `denrei doctor` and the status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LastAttempt {
    /// Unix time.
    pub at: u64,
    /// `device` or `pairing`.
    pub mode: &'static str,
    /// `connected` (its data channel opened), `failed` or `rejected`.
    pub result: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InternetStatus {
    pub enabled: bool,
    /// Why it is off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Attempts open now.
    pub attempts: usize,
    /// Whether devices may pair over the internet path.
    pub pairing: bool,
    pub last: Option<LastAttempt>,
}

impl std::fmt::Display for InternetStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if !self.enabled {
            write!(f, "off")?;
            if let Some(r) = &self.reason {
                write!(f, " ({r})")?;
            }
            return Ok(());
        }
        write!(f, "on, {} attempts open", self.attempts)?;
        match &self.last {
            None => write!(f, "; no attempt yet"),
            Some(l) => {
                write!(f, "; last attempt ({}) {}", l.mode, l.result)?;
                if let Some(r) = &l.reason {
                    write!(f, ": {r}")?;
                }
                Ok(())
            }
        }
    }
}

#[derive(Default)]
struct State {
    attempts: HashMap<AttemptId, Attempt>,
    keys: HashMap<Key, AttemptId>,
    /// Attempts that are done, until their expiry: messages for them are dropped.
    done: HashMap<Key, u64>,
    /// Per peer, when its recent offers were taken.
    offers: HashMap<String, VecDeque<u64>>,
    last: Option<LastAttempt>,
}

impl State {
    fn prune(&mut self, now: u64) {
        self.done.retain(|_, until| *until > now);
        self.offers.retain(|_, times| {
            while times.front().is_some_and(|t| *t + 60 <= now) {
                times.pop_front();
            }
            !times.is_empty()
        });
    }
}

/// The internet path.
#[derive(Clone)]
pub struct Internet(Arc<Inner>);

/// An [`Internet`] that doesn't keep it alive: for the engine's revocation hook, since the
/// internet path holds the engine.
#[derive(Clone)]
pub struct WeakInternet(std::sync::Weak<Inner>);

impl WeakInternet {
    pub fn upgrade(&self) -> Option<Internet> {
        self.0.upgrade().map(Internet)
    }
}

pub struct Inner {
    ctx: Arc<LinkCtx>,
    push: PushService,
    rtc: Arc<dyn Backend>,
    /// End-to-end tests only: candidates of every class are usable.
    allow_any_class: bool,
    pair_over_internet: AtomicBool,
    /// Takes pairing offers one at a time, so a reservation and its attempt go together.
    /// Taken before the pairing slot and the state, and never with the engine locked.
    pair_lock: Mutex<()>,
    state: Mutex<State>,
}

/// What the first checks of an offer found.
enum Screened {
    Fresh,
    /// The same attempt again, before it went on; whether its cached answer goes again.
    Repeat(AttemptId, bool),
    Dropped,
}

/// What an offer's checks decided.
enum Verdict {
    Started(AttemptId),
    /// The same attempt again: whether its cached answer goes out again.
    Repeat(AttemptId, bool),
    Reject(&'static str),
    Dropped,
}

impl Internet {
    /// Starts the internet path on `denrei-rtc` with `config`. `allow_any_class` must match
    /// the configuration's end-to-end switch.
    pub fn start(
        ctx: Arc<LinkCtx>,
        push: PushService,
        config: denrei_rtc::Config,
        allow_any_class: bool,
    ) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let live = Arc::new(Live {
            config,
            sink: tx,
            rtc: Mutex::new(None),
        });
        let this = Self::new(ctx, push, live, allow_any_class);
        tokio::spawn(Self::run(this.downgrade(), rx));
        this
    }

    pub(crate) fn new(
        ctx: Arc<LinkCtx>,
        push: PushService,
        rtc: Arc<dyn Backend>,
        allow_any_class: bool,
    ) -> Self {
        let this = Self(Arc::new(Inner {
            ctx,
            push,
            rtc,
            allow_any_class,
            pair_over_internet: AtomicBool::new(PAIR_OVER_INTERNET),
            pair_lock: Mutex::new(()),
            state: Mutex::new(State::default()),
        }));
        this.0.push.set_internet(&this);
        this
    }

    /// Hands the instance's events on, until the service is gone.
    async fn run(this: Weak<Inner>, mut rx: mpsc::UnboundedReceiver<Event>) {
        while let Some(ev) = rx.recv().await {
            let Some(i) = Self::upgrade(&this) else {
                return;
            };
            i.on_event(ev);
        }
    }

    pub(crate) fn downgrade(&self) -> Weak<Inner> {
        Arc::downgrade(&self.0)
    }

    pub(crate) fn upgrade(w: &Weak<Inner>) -> Option<Self> {
        w.upgrade().map(Self)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn now(&self) -> u64 {
        self.0.push.now()
    }

    pub fn pairs_over_internet(&self) -> bool {
        self.0.pair_over_internet.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn set_pair_over_internet(&self, on: bool) {
        self.0.pair_over_internet.store(on, Ordering::Relaxed);
    }

    pub fn status(&self) -> InternetStatus {
        let push = self.0.push.status();
        let reason = match push {
            crate::push::PushStatus::Bound { .. } => None,
            _ => Some("the Mac app has no push binding".to_owned()),
        };
        let st = self.state();
        InternetStatus {
            enabled: reason.is_none(),
            reason,
            attempts: st.attempts.len(),
            pairing: self.pairs_over_internet(),
            last: st.last.clone(),
        }
    }

    fn record(&self, st: &mut State, mode: Mode, result: &'static str, reason: Option<String>) {
        st.last = Some(LastAttempt {
            at: self.now(),
            mode: mode.as_str(),
            result,
            reason,
        });
    }

    // ------------------------------------------------------------ offers

    /// An `rtc.offer` from a paired device, already opened and found fresh.
    pub(crate) async fn rtc_offer(&self, device: DeviceRec, msg: Value) {
        let Some((attempt, ice, expires)) = offer_fields(&device.name, &msg) else {
            return;
        };
        let key = Key {
            peer: device.id.clone(),
            mode: Mode::Device,
            attempt,
        };
        let (verdict, to, acks) = self.take_device(key, ice, expires, &device, msg.get("reply"));
        if !acks.is_empty() {
            let push = self.0.push.clone();
            tokio::spawn(async move { push.acknowledge(&device, acks).await });
        }
        self.follow(verdict, to.as_ref(), attempt, expires);
    }

    /// A sealed push from a device the host doesn't know: a `pair.offer`, if it opens as
    /// one with the signing key it carries.
    pub(crate) async fn unknown_sender(&self, from: &str, text: &str) {
        match self.open_pair_offer(from, text) {
            Some((sign_key, msg)) => self.pair_offer(from, &sign_key, msg).await,
            None => tracing::info!("ignored a sealed push from a device that isn't paired"),
        }
    }

    /// Opens a sealed push from an unknown sender as a `pair.offer`: its seal is checked
    /// with the `sign_key` it carries, whose id must be the sender's.
    fn open_pair_offer(&self, from: &str, text: &str) -> Option<(Vec<u8>, Value)> {
        let keys = &self.0.ctx.keys;
        let device_id = decode_id(from).ok()?;
        let sealed = unb64(text).ok()?;
        let info = sealed::info(Kind::Command, &keys.id, &device_id);
        let pt = sealed::hpke_open(&keys.boxk.to_bytes(), &info, &sealed).ok()?;
        let len = u32::from_be_bytes(pt.get(..4)?.try_into().ok()?) as usize;
        let peeked: Value = serde_json::from_slice(pt.get(4..4usize.checked_add(len)?)?).ok()?;
        if peeked.get("t").and_then(Value::as_str) != Some("pair.offer") {
            return None;
        }
        let sign_key = bytes_field(&peeked, "sign_key", 65)?;
        let key = parse_pub(&sign_key).ok()?;
        let payload = sealed::open(
            Kind::Command,
            &keys.id,
            &device_id,
            &key,
            &keys.boxk.to_bytes(),
            &sealed,
        )
        .ok()?;
        let msg: Value = serde_json::from_slice(&payload).ok()?;
        Some((sign_key, msg))
    }

    /// A `pair.offer` sealed by `sign_key`, the key of device `peer`
    /// (docs/spec/05-protocol.md#signaling-messages). Everything is checked before the
    /// ticket is reserved; a message that fails a check is dropped.
    pub(crate) async fn pair_offer(&self, peer: &str, sign_key: &[u8], msg: Value) {
        let name = PAIRING_DEVICE;
        let Some(ticket) = self.0.ctx.pairing.current_ticket() else {
            tracing::info!("ignored a pairing offer: no pairing is open");
            return;
        };
        let Some(checked) = self.check_pair_offer(&ticket, sign_key, &msg) else {
            return;
        };
        // Only an offer with a valid proof of the ticket takes a place among the kept ids.
        if !self.0.push.fresh_signal(name, &msg) {
            return;
        }
        let PairChecked {
            attempt,
            ice,
            expires,
            box_key,
            reply,
        } = checked;
        let to = Recipient {
            id: peer.to_owned(),
            name: name.into(),
            box_key: box_key.clone(),
            address: reply,
            slot: "ios".into(),
            paired: false,
        };
        let key = Key {
            peer: peer.to_owned(),
            mode: Mode::Pairing,
            attempt,
        };
        let bind = PairBind {
            ticket,
            sign_key: sign_key.to_vec(),
            box_key,
        };
        let verdict = self.take_pairing(key, ice, expires, to.clone(), bind);
        if let Verdict::Started(id) = verdict {
            // A local pairing that proves the ticket first, or a newer ticket, closes it.
            let rtc = self.0.rtc.clone();
            self.0.ctx.pairing.set_reservation_closer(
                &ticket,
                attempt,
                sign_key,
                Box::new(move || rtc.close(id)),
            );
        }
        self.follow(verdict, Some(&to), attempt, expires);
    }

    fn check_pair_offer(
        &self,
        ticket: &[u8; 32],
        sign_key: &[u8],
        msg: &Value,
    ) -> Option<PairChecked> {
        let drop = |why: &str| {
            tracing::info!(why, "ignored a pairing offer");
            None
        };
        if bytes_field(msg, "ticket", 32).as_deref() != Some(&sha256(&[ticket])[..]) {
            return drop("not for the open ticket");
        }
        if bytes_field(msg, "sign_key", 65).as_deref() != Some(sign_key) {
            return drop("signed with another key");
        }
        let Some(box_key) = bytes_field(msg, "box_key", 65)
            .filter(|k| denrei_proto::ids::check_key_pair(sign_key, k).is_ok())
        else {
            return drop("no valid box key");
        };
        let Some(reply) = msg
            .get("reply")
            .and_then(|r| serde_json::from_value::<Signed>(r.clone()).ok())
        else {
            return drop("no reply address");
        };
        let (Some(attempt), Some(proof)) = (
            bytes_field(msg, "attempt", 16).and_then(|a| <[u8; 16]>::try_from(a).ok()),
            bytes_field(msg, "proof", 32),
        ) else {
            return drop("malformed");
        };
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(ticket).expect("any key length");
        mac.update(PAIR_OFFER_CONTEXT);
        mac.update(&attempt);
        mac.update(sign_key);
        mac.update(&box_key);
        mac.update(&sha256(&[
            reply.body.as_bytes(),
            b".",
            reply.sig.as_bytes(),
        ]));
        if mac.verify_slice(&proof).is_err() {
            return drop("the proof doesn't check out");
        }
        if !self.valid_reply(&reply, sign_key) {
            return drop("the reply address isn't valid");
        }
        let (_, ice, expires) = offer_fields(PAIRING_DEVICE, msg)?;
        if ice.usable_candidates(self.0.allow_any_class).is_empty() {
            return drop("no usable candidate");
        }
        Some(PairChecked {
            attempt,
            ice,
            expires,
            box_key,
            reply,
        })
    }

    /// A pairing offer's `reply`: signed by `owner`, for the host signing key, unexpired,
    /// an iOS app's address for peers.
    fn valid_reply(&self, reply: &Signed, owner: &[u8]) -> bool {
        let Ok(a) = Address::open(reply) else {
            return false;
        };
        a.body.v == 1
            && a.binding.v == 1
            && a.binding.owner == b64(owner)
            && a.body.sender == b64(&self.0.ctx.keys.public())
            && a.valid_at(self.now())
            && a.binding.app == "ios"
            && a.body.purpose == Purpose::Peer
    }

    /// Takes a checked `rtc.offer`: drops it, repeats the answer, rejects it, or starts
    /// the attempt. The enrollment is checked with the engine locked, so a revocation either
    /// comes first or finds the attempt. The offer's `reply` is kept only once the offer
    /// passed its checks and the rate limit, so a `busy` rejection goes there too. Returns
    /// where an answer or a rejection goes, and the acknowledgements due for the `reply`.
    fn take_device(
        &self,
        key: Key,
        ice: Ice,
        expires: u64,
        device: &DeviceRec,
        reply: Option<&Value>,
    ) -> (Verdict, Option<Recipient>, Vec<(String, u64)>) {
        let mut e = self.0.ctx.engine.lock().unwrap_or_else(|e| e.into_inner());
        if !self.0.push.same_enrollment(&e, device) {
            return (Verdict::Dropped, None, Vec::new());
        }
        let now = self.now();
        let mut st = self.state();
        st.prune(now);
        let screened = self.screen(&mut st, &key, &ice, now);
        if let Screened::Dropped = screened {
            return (Verdict::Dropped, None, Vec::new());
        }
        // A newer address for answers: kept like one from `push.addresses`.
        let acks = reply
            .map(|r| self.0.push.take_reply(&mut e, device, r))
            .unwrap_or_default();
        if let Screened::Repeat(id, resend) = screened {
            return (Verdict::Repeat(id, resend), None, acks);
        }
        let to = match self.0.push.recipient_in(&e, device) {
            Ok(to) => to,
            Err(err) => {
                tracing::info!(device = device.name, error = ?err, "cannot answer an offer: no push address for the device");
                self.record(&mut st, Mode::Device, "failed", Some(send_failure(&err)));
                return (Verdict::Dropped, None, acks);
            }
        };
        if self.busy(&mut st, key.mode) {
            return (Verdict::Reject("busy"), Some(to), acks);
        }
        let verdict = match self.begin_attempt(
            &mut st,
            key,
            ice,
            expires,
            to.clone(),
            Some(device.clone()),
            None,
        ) {
            Some(id) => Verdict::Started(id),
            None => Verdict::Dropped,
        };
        (verdict, Some(to), acks)
    }

    /// Takes a checked `pair.offer`. The ticket is reserved only for an offer that passed
    /// the limits, and released again if the attempt can't start.
    fn take_pairing(
        &self,
        key: Key,
        ice: Ice,
        expires: u64,
        to: Recipient,
        bind: PairBind,
    ) -> Verdict {
        let _one = self.0.pair_lock.lock().unwrap_or_else(|e| e.into_inner());
        let now = self.now();
        let repeat = {
            let mut st = self.state();
            st.prune(now);
            let repeat = match self.screen(&mut st, &key, &ice, now) {
                Screened::Dropped => return Verdict::Dropped,
                Screened::Repeat(id, resend) => Some((id, resend)),
                Screened::Fresh => None,
            };
            if repeat.is_none() && self.busy(&mut st, key.mode) {
                return Verdict::Reject("busy");
            }
            repeat
        };
        if let Some((id, resend)) = repeat {
            // The ticket may have gone another way, with the attempt's close on its way.
            if !self
                .0
                .ctx
                .pairing
                .holds(&bind.ticket, key.attempt, &bind.sign_key)
            {
                tracing::info!("ignored a pairing offer repeated after its ticket went on");
                return Verdict::Dropped;
            }
            // Its `reply` checked out like the first one's: the answer goes there now.
            if let Some(a) = self.state().attempts.get_mut(&id) {
                a.to = to;
            }
            return Verdict::Repeat(id, resend);
        }
        match self
            .0
            .ctx
            .pairing
            .reserve(&bind.ticket, key.attempt, &bind.sign_key)
        {
            Ok(crate::pairing::Reserved::New) => {}
            Ok(crate::pairing::Reserved::Again) => {
                // Held by an attempt that closed and hasn't let go yet.
                tracing::info!("ignored a pairing offer for a finished attempt");
                return Verdict::Dropped;
            }
            Err(why) => {
                tracing::info!(why, "rejected a pairing offer");
                let mut st = self.state();
                self.record(&mut st, key.mode, "rejected", Some("pairing_closed".into()));
                return Verdict::Reject("pairing_closed");
            }
        }
        let (ticket, attempt, sign_key) = (bind.ticket, key.attempt, bind.sign_key.clone());
        let verdict = {
            let mut st = self.state();
            if self.busy(&mut st, key.mode) {
                Verdict::Reject("busy")
            } else {
                match self.begin_attempt(&mut st, key, ice, expires, to, None, Some(bind)) {
                    Some(id) => Verdict::Started(id),
                    None => Verdict::Dropped,
                }
            }
        };
        if !matches!(verdict, Verdict::Started(_)) {
            self.0.ctx.pairing.release(&ticket, attempt, &sign_key);
        }
        verdict
    }

    /// The checks every offer goes through first, with the state locked: a finished
    /// attempt, a repeat, a change of `ice`, and the rate limit.
    fn screen(&self, st: &mut State, key: &Key, ice: &Ice, now: u64) -> Screened {
        let mode = key.mode.as_str();
        if st.done.contains_key(key) {
            tracing::info!(mode, "ignored an offer for a finished attempt");
            return Screened::Dropped;
        }
        if let Some(&id) = st.keys.get(key) {
            let Some(a) = st.attempts.get(&id) else {
                return Screened::Dropped;
            };
            let refused = a.undelivered.is_some();
            if a.ice != *ice {
                tracing::info!(mode, "ignored an offer that changes an attempt's ice");
                return Screened::Dropped;
            }
            if a.open || a.failure.is_some() || a.revoked {
                tracing::info!(mode, "ignored an offer repeated after its attempt went on");
                return Screened::Dropped;
            }
            if refused {
                // The gateway refused the answer: a repeat may bring a newer address, and
                // gets the answer at once, within the offer limit.
                if !self.allow_offer(st, &key.peer, now) {
                    return Screened::Dropped;
                }
            } else if a.answered_at.is_some_and(|t| now < t + REPEAT_GAP) {
                tracing::info!(mode, "ignored an offer repeated right after its answer");
                return Screened::Dropped;
            }
            // Decided here, with the state locked, so concurrent repeats send one answer, and
            // one that came before the answer was cached sends none (the answer is on its
            // way). A resend after a refusal is in flight: the next repeats wait the gap.
            let Some(a) = st.attempts.get_mut(&id) else {
                return Screened::Dropped;
            };
            let resend = a.answer.is_some();
            if resend {
                a.answered_at = Some(now);
                a.undelivered = None;
            }
            return Screened::Repeat(id, resend);
        }
        if !self.allow_offer(st, &key.peer, now) {
            return Screened::Dropped;
        }
        Screened::Fresh
    }

    /// Whether the attempts are at their limit: the offer is rejected `busy`.
    fn busy(&self, st: &mut State, mode: Mode) -> bool {
        if st.attempts.len() < MAX_ATTEMPTS {
            return false;
        }
        tracing::info!("too many attempts open; rejected an offer");
        self.record(st, mode, "rejected", Some("busy".into()));
        true
    }

    /// Starts the attempt for an offer that passed everything. `None` if `denrei-rtc` can't.
    #[allow(clippy::too_many_arguments)]
    fn begin_attempt(
        &self,
        st: &mut State,
        key: Key,
        ice: Ice,
        expires: u64,
        to: Recipient,
        device: Option<DeviceRec>,
        pairing: Option<PairBind>,
    ) -> Option<AttemptId> {
        let now = self.now();
        let mode = key.mode;
        // The channel opens within a minute, however long the offer lasts.
        let open_within = Duration::from_secs(
            expires
                .min(now + ATTEMPT_LIFETIME)
                .saturating_sub(now)
                .max(1),
        );
        // The state stays locked from `begin` until the attempt is in it, and every event is
        // handled under that lock: none for this attempt is handled before it is there.
        let started = self.0.rtc.begin(open_within).and_then(|id| {
            match self.0.rtc.apply_remote(id, &ice, open_within) {
                Ok(()) => Ok(id),
                Err(e) => {
                    self.0.rtc.close(id);
                    Err(e)
                }
            }
        });
        let id = match started {
            Ok(id) => id,
            Err(e) => {
                tracing::warn!(error = %e, "cannot start an attempt");
                // Done, like an attempt that closed: the same offer doesn't start it again.
                st.done.insert(key, expires.max(now + 1));
                self.record(st, mode, "failed", Some(format!("denrei-rtc: {e}")));
                return None;
            }
        };
        tracing::info!(mode = mode.as_str(), attempt = id, "took an offer");
        st.keys.insert(key.clone(), id);
        st.attempts.insert(
            id,
            Attempt {
                key,
                ice,
                expires,
                to,
                device,
                pairing,
                answer: None,
                failure: None,
                open: false,
                frames: None,
                written: None,
                task: None,
                revoked: false,
                undelivered: None,
                delivered: false,
                answered_at: None,
            },
        );
        Some(id)
    }

    /// Counts an offer against its peer's limit. False when the limit is reached.
    fn allow_offer(&self, st: &mut State, peer: &str, now: u64) -> bool {
        let times = st.offers.entry(peer.to_owned()).or_default();
        if times.len() >= OFFERS_PER_MINUTE {
            tracing::info!("too many offers from one device; ignored one");
            return false;
        }
        times.push_back(now);
        true
    }

    /// What follows an offer's verdict: a repeated answer, or a rejection to `to`.
    fn follow(&self, verdict: Verdict, to: Option<&Recipient>, attempt: [u8; 16], expires: u64) {
        match (verdict, to) {
            (Verdict::Repeat(id, true), _) => self.answer_again(id),
            (Verdict::Reject(code), Some(to)) => self.reject(to.clone(), attempt, code, expires),
            _ => {}
        }
    }

    /// Sends `rtc.reject` with `code`, for an attempt that was never started (or no longer
    /// runs), in a task.
    fn reject(&self, to: Recipient, attempt: [u8; 16], code: &'static str, expires: u64) {
        let push = self.0.push.clone();
        tokio::spawn(async move {
            let now = push.now();
            let expires = expires.min(now + ATTEMPT_LIFETIME);
            let msg = json!({
                "t": "rtc.reject", "id": random_id(), "expires": expires,
                "attempt": b64(&attempt), "code": code,
            });
            let sent = match push.prepare(&to, &msg, true, expires) {
                Ok(p) => push.post(&to, p).await,
                Err(e) => Err(e),
            };
            if let Err(e) = sent {
                tracing::info!(device = to.name, code, error = ?e, "cannot send a rejection");
            }
        });
    }

    // ------------------------------------------------------------ answers

    /// The attempt gathered its candidates: answers the offer.
    async fn answer(&self, id: AttemptId, gathered: String) {
        let mut ice = match Ice::parse(gathered.as_bytes()) {
            Ok(ice) => ice,
            Err(e) => {
                self.fail(id, format!("denrei-rtc gathered a malformed ice: {e}"));
                return;
            }
        };
        let Some((to, device, attempt, expires)) = self
            .state()
            .attempts
            .get(&id)
            .map(|a| (a.to.clone(), a.device.clone(), a.key.attempt, a.expires))
        else {
            return;
        };
        let to = match &device {
            // Revoked or paired anew since the offer: no answer.
            Some(d) => match self.0.push.recipient_if(d, |_| true) {
                Ok(to) => to,
                Err(e) => return self.fail(id, send_failure(&e)),
            },
            None => to,
        };
        let prepared = loop {
            let msg = answer_message(attempt, expires, &ice.to_value());
            match self.0.push.prepare(&to, &msg, true, expires) {
                Ok(p) => break p,
                Err(SendFailure::TooLarge) if prune(&mut ice) => {}
                Err(e) => return self.fail(id, send_failure(&e)),
            }
        };
        // Cached first, for repeats: this push may wait for a backoff, or fail.
        let now = self.now();
        match self.state().attempts.get_mut(&id) {
            Some(a) => {
                a.answer = Some(ice.to_value());
                a.answered_at = Some(now);
            }
            None => return,
        }
        let sent = self
            .0
            .push
            .post_if(&to, prepared, |e| {
                self.admits(e, id, device.as_ref(), false)
            })
            .await;
        match sent {
            Ok(()) => {
                tracing::info!(attempt = id, "answered an offer");
                self.answered(id, &to);
            }
            // Closed or revoked meanwhile.
            Err(SendFailure::NotPaired) => {}
            // The attempt lives on to its deadline: a repeated offer may bring a newer
            // address and get the answer there. An address the gateway dropped is gone
            // already. The reason is what the attempt reports if it never opens.
            Err(e) => self.undelivered(id, send_failure(&e)),
        }
    }

    /// A repeated offer: the cached answer again, with a fresh `id` and the original
    /// `expires`.
    fn answer_again(&self, id: AttemptId) {
        let Some((to, device, attempt, expires, ice)) =
            self.state().attempts.get(&id).and_then(|a| {
                let ice = a.answer.clone()?;
                Some((
                    a.to.clone(),
                    a.device.clone(),
                    a.key.attempt,
                    a.expires,
                    ice,
                ))
            })
        else {
            // Not gathered yet: the answer is on its way.
            return;
        };
        let this = self.clone();
        tokio::spawn(async move {
            let push = &this.0.push;
            let to = match &device {
                Some(d) => match push.recipient_if(d, |_| true) {
                    Ok(to) => to,
                    // Still refused: the next repeat may bring an address.
                    Err(e) => return this.undelivered(id, send_failure(&e)),
                },
                None => to,
            };
            let msg = answer_message(attempt, expires, &ice);
            let sent = match push.prepare(&to, &msg, true, expires) {
                Ok(p) => {
                    push.post_if(&to, p, |e| this.admits(e, id, device.as_ref(), true))
                        .await
                }
                Err(e) => Err(e),
            };
            match sent {
                Ok(()) => {
                    tracing::info!(attempt = id, "answered a repeated offer");
                    this.answered(id, &to);
                }
                Err(SendFailure::NotPaired) => {}
                Err(e) => this.undelivered(id, send_failure(&e)),
            }
        });
    }

    /// As an answer leaves, with the engine locked: whether the attempt still wants it. It
    /// must be neither closed nor revoked, its device still enrolled, and for a repeat
    /// neither open nor failed.
    fn admits(
        &self,
        e: &crate::engine::Engine,
        id: AttemptId,
        device: Option<&DeviceRec>,
        repeat: bool,
    ) -> bool {
        if device.is_some_and(|d| !self.0.push.same_enrollment(e, d)) {
            return false;
        }
        let st = self.state();
        st.attempts
            .get(&id)
            .is_some_and(|a| !a.revoked && !(repeat && (a.open || a.failure.is_some())))
    }

    /// An answer reached the gateway for `to`: where a rejection would go too.
    fn answered(&self, id: AttemptId, to: &Recipient) {
        if let Some(a) = self.state().attempts.get_mut(&id) {
            a.to = to.clone();
            a.delivered = true;
            a.undelivered = None;
        }
    }

    /// The gateway refused an answer: noted, for the attempt's close if it never opens.
    fn undelivered(&self, id: AttemptId, reason: String) {
        tracing::info!(attempt = id, reason, "cannot deliver an answer");
        if let Some(a) = self.state().attempts.get_mut(&id).filter(|a| !a.delivered) {
            a.undelivered = Some(reason);
        }
    }

    /// The attempt fails on this side: it closes, and `reason` is what it reports.
    fn fail(&self, id: AttemptId, reason: String) {
        tracing::info!(attempt = id, reason, "an attempt failed");
        if let Some(a) = self.state().attempts.get_mut(&id) {
            a.failure.get_or_insert(reason);
        }
        self.0.rtc.close(id);
    }

    // ------------------------------------------------------------ events

    pub(crate) fn on_event(&self, ev: Event) {
        let id = ev.attempt;
        match ev.kind {
            EventKind::Gathered(ice) => {
                let this = self.clone();
                tokio::spawn(async move { this.answer(id, ice).await });
            }
            EventKind::Open(_) => self.opened(id),
            EventKind::Frame(f) => {
                if let Some(tx) = self
                    .state()
                    .attempts
                    .get(&id)
                    .and_then(|a| a.frames.as_ref())
                {
                    let _ = tx.send(f);
                }
            }
            EventKind::Written(n) => {
                if let Some(w) = self
                    .state()
                    .attempts
                    .get(&id)
                    .and_then(|a| a.written.as_ref())
                {
                    w.send_replace(n);
                }
            }
            EventKind::Closed { reason, detail } => self.closed(id, reason, &detail),
            EventKind::Released => tracing::debug!("a denrei-rtc instance stopped"),
        }
    }

    /// The data channel opened: the channel handshake runs on it, by 5 s from now.
    fn opened(&self, id: AttemptId) {
        let mut st = self.state();
        let Some(a) = st.attempts.get_mut(&id) else {
            return;
        };
        let expect = match &a.pairing {
            Some(p) => Expect::Pairing {
                ticket: p.ticket,
                attempt: a.key.attempt,
                sign_key: p.sign_key.clone(),
                box_key: p.box_key.clone(),
            },
            None => match (decode_id(&a.key.peer), &a.device) {
                (Ok(device), Some(rec)) => Expect::Device {
                    id: device,
                    added_at: rec.added_at,
                },
                _ => {
                    drop(st);
                    self.0.rtc.close(id);
                    return;
                }
            },
        };
        let (frames_tx, frames) = mpsc::unbounded_channel();
        let (written_tx, written) = watch::channel(0);
        a.open = true;
        a.frames = Some(frames_tx);
        a.written = Some(written_tx);
        let mode = a.key.mode;
        let task = tokio::spawn(session::run(
            self.0.ctx.clone(),
            self.0.rtc.clone(),
            id,
            expect,
            frames,
            written,
        ));
        a.task = Some(task.abort_handle());
        tracing::info!(mode = mode.as_str(), attempt = id, "a data channel opened");
        self.record(&mut st, mode, "connected", None);
    }

    fn closed(&self, id: AttemptId, reason: denrei_rtc::Reason, detail: &str) {
        let now = self.now();
        let mut st = self.state();
        let Some(a) = st.attempts.remove(&id) else {
            return;
        };
        st.keys.remove(&a.key);
        st.done.insert(a.key.clone(), a.expires.max(now + 1));
        tracing::info!(
            mode = a.key.mode.as_str(),
            attempt = id,
            reason = reason.as_str(),
            detail,
            "an attempt closed"
        );
        if !a.open || a.failure.is_some() {
            let why = a
                .failure
                .clone()
                .or_else(|| a.undelivered.clone().filter(|_| !a.open))
                .unwrap_or_else(|| reason.as_str().to_owned());
            self.record(&mut st, a.key.mode, "failed", Some(why));
        }
        drop(st);
        // Before its `m3`, the reservation is released: the ticket is open again.
        if let Some(p) = &a.pairing
            && self
                .0
                .ctx
                .pairing
                .release(&p.ticket, a.key.attempt, &p.sign_key)
        {
            tracing::info!("a pairing attempt closed; the ticket is open again");
        }
        // Dropping the attempt ends its frames: the session finishes what SCTP already
        // took (a commit whose frame was written) and ends.
    }

    /// Ends every attempt and its channel, when the daemon stops.
    pub fn shutdown(&self) {
        let ids: Vec<AttemptId> = {
            let st = self.state();
            for t in st.attempts.values().filter_map(|a| a.task.as_ref()) {
                t.abort();
            }
            st.attempts.keys().copied().collect()
        };
        for id in ids {
            self.0.rtc.close(id);
        }
    }

    // ------------------------------------------------------------ revocation

    /// A handle that doesn't keep the internet path alive.
    pub fn weak(&self) -> WeakInternet {
        WeakInternet(self.downgrade())
    }

    /// Closes the open and pending attempts of a revoked device. Call it with the engine
    /// locked, right after the revocation. Attempts not open yet get `rtc.reject revoked`,
    /// at the address their offer was answered to.
    pub fn revoke(&self, device: &str) {
        let mut st = self.state();
        let mut mine: Vec<(AttemptId, bool, Recipient, [u8; 16], u64)> = Vec::new();
        for (id, a) in st
            .attempts
            .iter_mut()
            .filter(|(_, a)| a.key.peer == device && a.key.mode == Mode::Device)
        {
            a.revoked = true;
            if let Some(t) = &a.task {
                t.abort();
            }
            mine.push((*id, a.open, a.to.clone(), a.key.attempt, a.expires));
        }
        drop(st);
        for (id, open, to, attempt, expires) in mine {
            self.0.rtc.close(id);
            if !open {
                // The device's addresses are dropped with it: this one is a copy.
                let to = Recipient {
                    paired: false,
                    ..to
                };
                self.reject(to, attempt, "revoked", expires);
            }
        }
    }
}

struct PairChecked {
    attempt: [u8; 16],
    ice: Ice,
    expires: u64,
    box_key: Vec<u8>,
    reply: Signed,
}

/// A base64url field of exactly `len` bytes.
fn bytes_field(msg: &Value, name: &str, len: usize) -> Option<Vec<u8>> {
    msg.get(name)
        .and_then(Value::as_str)
        .and_then(|s| unb64(s).ok())
        .filter(|b| b.len() == len)
}

/// An offer's `attempt`, `ice` and `expires`, checked against the limits. `None`, logged,
/// for a malformed offer.
fn offer_fields(sender: &str, msg: &Value) -> Option<([u8; 16], Ice, u64)> {
    let attempt = bytes_field(msg, "attempt", 16).and_then(|a| <[u8; 16]>::try_from(a).ok());
    let ice = msg.get("ice").map(Ice::from_value);
    let expires = msg.get("expires").and_then(Value::as_u64);
    match (attempt, ice, expires) {
        (Some(attempt), Some(Ok(ice)), Some(expires)) => Some((attempt, ice, expires)),
        _ => {
            tracing::warn!(device = sender, "ignored a malformed offer");
            None
        }
    }
}

fn answer_message(attempt: [u8; 16], expires: u64, ice: &Value) -> Value {
    json!({
        "t": "rtc.answer", "id": random_id(), "expires": expires,
        "attempt": b64(&attempt), "ice": ice,
    })
}

fn send_failure(e: &SendFailure) -> String {
    match e {
        SendFailure::NoRoute => "no_push_address".into(),
        SendFailure::NotPaired => "revoked".into(),
        SendFailure::TooLarge => "push_too_large".into(),
        SendFailure::Gone => "push_address_gone".into(),
        SendFailure::RateLimited(after) => format!("rate_limited ({after} s)"),
        SendFailure::Failed(why) | SendFailure::Refused(why) | SendFailure::Unreachable(why) => {
            format!("gateway: {why}")
        }
    }
}

/// Drops the last candidate that isn't needed: one per address family stays, the
/// server-reflexive one if there is one and otherwise the first host one. False when only
/// those are left.
fn prune(ice: &mut Ice) -> bool {
    let parsed: Vec<Option<Candidate>> = ice
        .candidates
        .iter()
        .map(|c| Candidate::parse(c).ok())
        .collect();
    let keep = |v6: bool| -> Option<usize> {
        let family = |c: &&Option<Candidate>| c.as_ref().is_some_and(|c| c.addr.is_ipv6() == v6);
        let mut it = parsed.iter().enumerate().filter(|(_, c)| family(c));
        let first = it.clone().next().map(|(i, _)| i);
        it.find(|(_, c)| {
            c.as_ref()
                .is_some_and(|c| c.kind == denrei_proto::rtc::CandidateType::Srflx)
        })
        .map(|(i, _)| i)
        .or(first)
    };
    let kept = [keep(false), keep(true)];
    match (0..ice.candidates.len())
        .rev()
        .find(|i| !kept.contains(&Some(*i)))
    {
        Some(i) => {
            ice.candidates.remove(i);
            true
        }
        None => false,
    }
}
