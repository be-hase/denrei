//! The internet path in the daemon (docs/spec/04-transport.md#internet-path).
//!
//! Offers arrive through the relay ([`crate::relay`]): `rtc.offer` from a paired device,
//! `pair.offer` from a device pairing with the open ticket. Each accepted offer starts one
//! `denrei-rtc` attempt, whose answer goes back as the sealed reply to the offer.
//! Once the attempt's data channel opens, its frames run through the same channel handshake
//! and application protocol as a local connection ([`crate::link`]).
//!
//! An attempt is keyed by the authenticated peer, the mode and the attempt id. Its remote
//! `ice` is applied once; a repeated offer with the same `ice` gets the kept answer again,
//! one with another `ice` is dropped, and so is any message for an attempt that is done.

pub mod hub;
mod session;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use denrei_proto::ids::{b64, decode_id, encode_id, parse_pub, pub_bytes, sha256, unb64};
use denrei_proto::relay::pair_relay_key;
use denrei_proto::rtc::{Candidate, Ice};
use denrei_proto::sealed::{self, Kind};
use denrei_rtc::{AttemptId, Event, EventKind, Rtc};
use hmac::{Hmac, KeyInit, Mac};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::Sha256;
use tokio::sync::{mpsc, watch};
use tokio::task::AbortHandle;
use tokio::time::timeout;

use crate::link::{Expect, LinkCtx};
use crate::relay::{RelayService, random_id};
use crate::store::DeviceRec;

/// Attempts open at once (docs/spec/04-transport.md#signaling).
pub const MAX_ATTEMPTS: usize = 8;
/// Offers answered per peer in a minute. Repeats of an attempt don't count.
pub const OFFERS_PER_MINUTE: usize = 4;
/// How long an offer waits for its answer to be gathered before its reply goes back
/// without one: well within the relay's wait, which `crate::relay::socket::HANDLE_WITHIN`
/// bounds.
pub const ANSWER_WITHIN: Duration = Duration::from_secs(6);
/// An attempt's data channel opens within this many seconds of its offer.
const ATTEMPT_LIFETIME: u64 = 60;
/// Whether the daemon answers `pair.offer`, and pairing links carry the pairing grant
/// (`g`), so devices can pair over the internet path.
pub const PAIR_OVER_INTERNET: bool = true;
const PAIR_OFFER_CONTEXT: &[u8] = b"denrei-pair-offer/2";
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
    /// A paired device's attempt that this Mac, a hub, relays to another Mac.
    Hub,
}

impl Mode {
    fn as_str(self) -> &'static str {
        match self {
            Mode::Device => "device",
            Mode::Pairing => "pairing",
            Mode::Hub => "hub",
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
    /// The device mode's enrollment.
    device: Option<DeviceRec>,
    pairing: Option<PairBind>,
    /// A hub's attempt: the target's address, which the data channel is relayed to.
    forward: Option<std::net::SocketAddr>,
    /// A hub's attempt whose target isn't checked yet: no answer goes out meanwhile.
    checking: bool,
    /// The answer's `ice` once gathered (and pruned to fit a reply).
    answer: Option<Value>,
    /// True once the answer is gathered or the attempt failed: offers waiting for the answer
    /// go on.
    settled: watch::Sender<bool>,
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
    /// The latest answer this side gathered had no candidate: no STUN reply, no router
    /// mapping and no global address of its own, so a device reaches this Mac only if its own
    /// checks come through. On a Mac, Local Network access is the usual cause.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub no_address: bool,
}

/// What the status says after an answer without candidates.
pub const NO_ADDRESS: &str = "the last answer had no address a device could reach (no STUN reply or router mapping); on a Mac, check that Denrei for Mac may use the local network (System Settings > Privacy & Security > Local Network)";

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
        }?;
        if self.no_address {
            write!(f, "; {NO_ADDRESS}")?;
        }
        Ok(())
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
    /// The latest gathered answer had no candidate.
    no_address: bool,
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
    relay: RelayService,
    rtc: Arc<dyn Backend>,
    /// End-to-end tests only: candidates of every class are usable.
    allow_any_class: bool,
    pair_over_internet: AtomicBool,
    /// The Mac is a hub (docs/spec/04-transport.md#through-a-hub).
    hub: AtomicBool,
    /// Whether a hub may relay to an address: [`hub::forwardable`] with this Mac's
    /// interfaces, or a stand-in in tests.
    forward_check: Mutex<hub::Check>,
    /// Takes pairing offers one at a time, so a reservation and its attempt go together.
    /// Taken before the pairing slot and the state, and never with the engine locked.
    pair_lock: Mutex<()>,
    state: Mutex<State>,
}

/// What the first checks of an offer found.
enum Screened {
    Fresh,
    /// The same attempt again, before it went on: it gets the answer.
    Repeat(AttemptId),
    Dropped,
}

/// What an offer's checks decided.
enum Verdict {
    Started(AttemptId),
    /// The same attempt again.
    Repeat(AttemptId),
    Reject(&'static str),
    Dropped,
}

impl Internet {
    /// Starts the internet path on `denrei-rtc` with `config`. `allow_any_class` must match
    /// the configuration's end-to-end switch.
    pub fn start(
        ctx: Arc<LinkCtx>,
        relay: RelayService,
        config: denrei_rtc::Config,
        allow_any_class: bool,
    ) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let live = Arc::new(Live {
            config,
            sink: tx,
            rtc: Mutex::new(None),
        });
        let this = Self::new(ctx, relay, live, allow_any_class);
        tokio::spawn(Self::run(this.downgrade(), rx));
        this
    }

    pub(crate) fn new(
        ctx: Arc<LinkCtx>,
        relay: RelayService,
        rtc: Arc<dyn Backend>,
        allow_any_class: bool,
    ) -> Self {
        let this = Self(Arc::new(Inner {
            ctx,
            relay,
            rtc,
            allow_any_class,
            pair_over_internet: AtomicBool::new(PAIR_OVER_INTERNET),
            hub: AtomicBool::new(false),
            forward_check: Mutex::new(Arc::new(|a| {
                hub::forwardable(a, &crate::local::lan::interface_nets())
            })),
            pair_lock: Mutex::new(()),
            state: Mutex::new(State::default()),
        }));
        this.0.relay.set_internet(&this);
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
        self.0.relay.now()
    }

    pub fn pairs_over_internet(&self) -> bool {
        self.0.pair_over_internet.load(Ordering::Relaxed)
    }

    /// Makes the Mac a hub, or not.
    pub fn set_hub(&self, on: bool) {
        self.0.hub.store(on, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn set_forward_check(
        &self,
        check: impl Fn(std::net::SocketAddr) -> bool + Send + Sync + 'static,
    ) {
        *self.0.forward_check.lock().unwrap() = Arc::new(check);
    }

    #[cfg(test)]
    pub(crate) fn set_pair_over_internet(&self, on: bool) {
        self.0.pair_over_internet.store(on, Ordering::Relaxed);
    }

    pub fn status(&self) -> InternetStatus {
        let reason = match self.0.relay.status() {
            crate::relay::RelayStatus::Connected { .. } => None,
            _ => Some("not connected to the relay".to_owned()),
        };
        let st = self.state();
        InternetStatus {
            enabled: reason.is_none(),
            reason,
            attempts: st.attempts.len(),
            pairing: self.pairs_over_internet(),
            last: st.last.clone(),
            no_address: st.no_address,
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

    /// An `rtc.offer` from a paired device, already opened and found fresh. Returns what goes
    /// back: the answer, a rejection, or nothing.
    pub(crate) async fn rtc_offer(&self, device: DeviceRec, msg: Value) -> Option<Value> {
        let (attempt, ice, expires) = offer_fields(&device.name, &msg)?;
        let forward = match msg.get("forward") {
            None => None,
            Some(f) => Some(self.forward_field(&device.name, f)?),
        };
        let key = Key {
            peer: device.id.clone(),
            mode: if forward.is_some() {
                Mode::Hub
            } else {
                Mode::Device
            },
            attempt,
        };
        let verdict = self.take_device(key, ice, expires, &device, forward);
        if let (Verdict::Started(id), Some(addr)) = (&verdict, forward) {
            // The target is checked while the answer is gathered, and the answer is given
            // only once it passed: a repeat of the offer meanwhile gets none.
            if !hub::reachable(addr, &self.forward_check()).await {
                self.fail(*id, "unreachable".into());
                return self
                    .follow(Verdict::Reject("unreachable"), attempt, expires)
                    .await;
            }
            if let Some(a) = self.state().attempts.get_mut(id) {
                a.checking = false;
            }
        }
        self.follow(verdict, attempt, expires).await
    }

    fn forward_check(&self) -> hub::Check {
        self.0
            .forward_check
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// An offer's `forward`: an address this Mac, a hub, may relay to. `None`, logged, when
    /// the Mac isn't a hub or the address isn't one.
    fn forward_field(&self, sender: &str, f: &Value) -> Option<std::net::SocketAddr> {
        if !self.0.hub.load(Ordering::Relaxed) {
            tracing::info!(
                device = sender,
                "ignored an offer to relay: this Mac isn't a hub"
            );
            return None;
        }
        let check = self.forward_check();
        let addr = f
            .as_str()
            .filter(|s| !s.contains('%'))
            .and_then(|s| s.parse::<std::net::SocketAddr>().ok())
            .filter(|a| check(*a));
        if addr.is_none() {
            tracing::info!(
                device = sender,
                "ignored an offer to relay to an address not on this network"
            );
        }
        addr
    }

    /// A relayed message under a pairing grant: a `pair.offer` sealed by the signing key it
    /// carries, whose id must be the sender's, for the open ticket, whose relay key must be
    /// the grant's `sender`. Returns what goes back and the box key it is sealed to.
    pub(crate) async fn relayed_pair_offer(
        &self,
        device: &denrei_proto::ids::Id,
        sender: &[u8],
        sealed: &[u8],
    ) -> Option<(Value, Vec<u8>)> {
        let Some(ticket) = self.0.ctx.pairing.current_ticket() else {
            tracing::info!("ignored a pairing offer: no pairing is open");
            return None;
        };
        let relay_key = pub_bytes(pair_relay_key(&ticket).verifying_key());
        if sender != relay_key.as_slice() {
            tracing::info!("ignored a pairing offer under another ticket's grant");
            return None;
        }
        let Some((sign_key, msg)) = self.open_pair_offer(device, sealed) else {
            tracing::info!("ignored a pairing offer that didn't open");
            return None;
        };
        self.pair_offer(&encode_id(device), &ticket, &sign_key, msg)
            .await
    }

    /// Opens a sealed message from an unknown sender as a `pair.offer`: its seal is checked
    /// with the `sign_key` it carries, whose id must be the sender's.
    fn open_pair_offer(
        &self,
        device_id: &denrei_proto::ids::Id,
        sealed: &[u8],
    ) -> Option<(Vec<u8>, Value)> {
        let keys = &self.0.ctx.keys;
        let info = sealed::info(Kind::Command, &keys.id, device_id);
        let pt = sealed::hpke_open(&keys.boxk.to_bytes(), &info, sealed).ok()?;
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
            device_id,
            &key,
            &keys.boxk.to_bytes(),
            sealed,
        )
        .ok()?;
        let msg: Value = serde_json::from_slice(&payload).ok()?;
        Some((sign_key, msg))
    }

    /// A `pair.offer` sealed by `sign_key`, the key of device `peer`, for `ticket`
    /// (docs/spec/05-protocol.md#signaling-messages). Everything is checked before the
    /// ticket is reserved; a message that fails a check is dropped.
    pub(crate) async fn pair_offer(
        &self,
        peer: &str,
        ticket: &[u8; 32],
        sign_key: &[u8],
        msg: Value,
    ) -> Option<(Value, Vec<u8>)> {
        let checked = self.check_pair_offer(ticket, sign_key, &msg)?;
        // Only an offer with a valid proof of the ticket takes a place among the kept ids.
        if !self.0.relay.fresh_signal(PAIRING_DEVICE, &msg) {
            return None;
        }
        let PairChecked {
            attempt,
            ice,
            expires,
            box_key,
        } = checked;
        let key = Key {
            peer: peer.to_owned(),
            mode: Mode::Pairing,
            attempt,
        };
        let bind = PairBind {
            ticket: *ticket,
            sign_key: sign_key.to_vec(),
            box_key: box_key.clone(),
        };
        let verdict = self.take_pairing(key, ice, expires, bind);
        if let Verdict::Started(id) = verdict {
            // A local pairing that proves the ticket first, or a newer ticket, closes it.
            let rtc = self.0.rtc.clone();
            self.0.ctx.pairing.set_reservation_closer(
                ticket,
                attempt,
                sign_key,
                Box::new(move || rtc.close(id)),
            );
        }
        let reply = self.follow(verdict, attempt, expires).await?;
        // The ticket may have gone another way while the answer was gathered.
        if reply.get("t").and_then(Value::as_str) != Some("rtc.reject")
            && !self.0.ctx.pairing.holds(ticket, attempt, sign_key)
        {
            tracing::info!("dropped a pairing answer: its ticket went on");
            return None;
        }
        Some((reply, box_key))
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
        let (Some(attempt), Some(proof)) = (
            bytes_field(msg, "attempt", 16).and_then(|a| <[u8; 16]>::try_from(a).ok()),
            bytes_field(msg, "proof", 32),
        ) else {
            return drop("malformed");
        };
        if pair_offer_proof(ticket, &attempt, sign_key, &box_key)
            .verify_slice(&proof)
            .is_err()
        {
            return drop("the proof doesn't check out");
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
        })
    }

    /// Takes a checked `rtc.offer`: drops it, repeats the answer, rejects it, or starts
    /// the attempt. The enrollment is checked with the engine locked, so a revocation either
    /// comes first or finds the attempt.
    fn take_device(
        &self,
        key: Key,
        ice: Ice,
        expires: u64,
        device: &DeviceRec,
        forward: Option<std::net::SocketAddr>,
    ) -> Verdict {
        let e = self.0.ctx.engine.lock().unwrap_or_else(|e| e.into_inner());
        if !self.0.relay.same_enrollment(&e, device) {
            return Verdict::Dropped;
        }
        let now = self.now();
        let mut st = self.state();
        st.prune(now);
        match self.screen(&mut st, &key, &ice, now) {
            Screened::Dropped => return Verdict::Dropped,
            Screened::Repeat(id) => {
                // Only from the enrollment that started it.
                let same = st
                    .attempts
                    .get(&id)
                    .and_then(|a| a.device.as_ref())
                    .is_some_and(|d| d.added_at == device.added_at && d.box_key == device.box_key)
                    && st.attempts.get(&id).is_some_and(|a| a.forward == forward);
                if !same {
                    tracing::info!("ignored an offer repeated from another enrollment");
                    return Verdict::Dropped;
                }
                return Verdict::Repeat(id);
            }
            Screened::Fresh => {}
        }
        if self.busy(&mut st, key.mode) {
            return Verdict::Reject("busy");
        }
        match self.begin_attempt(
            &mut st,
            key,
            ice,
            expires,
            Some(device.clone()),
            None,
            forward,
        ) {
            Some(id) => Verdict::Started(id),
            None => Verdict::Dropped,
        }
    }

    /// Takes a checked `pair.offer`. The ticket is reserved only for an offer that passed
    /// the limits, and released again if the attempt can't start.
    fn take_pairing(&self, key: Key, ice: Ice, expires: u64, bind: PairBind) -> Verdict {
        let _one = self.0.pair_lock.lock().unwrap_or_else(|e| e.into_inner());
        let now = self.now();
        let repeat = {
            let mut st = self.state();
            st.prune(now);
            let repeat = match self.screen(&mut st, &key, &ice, now) {
                Screened::Dropped => return Verdict::Dropped,
                Screened::Repeat(id) => {
                    // Only with the ticket and keys that started it.
                    let same = st
                        .attempts
                        .get(&id)
                        .and_then(|a| a.pairing.as_ref())
                        .is_some_and(|p| {
                            p.ticket == bind.ticket
                                && p.sign_key == bind.sign_key
                                && p.box_key == bind.box_key
                        });
                    if !same {
                        tracing::info!("ignored a pairing offer repeated with other keys");
                        return Verdict::Dropped;
                    }
                    Some(id)
                }
                Screened::Fresh => None,
            };
            if repeat.is_none() && self.busy(&mut st, key.mode) {
                return Verdict::Reject("busy");
            }
            repeat
        };
        if let Some(id) = repeat {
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
            return Verdict::Repeat(id);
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
                match self.begin_attempt(&mut st, key, ice, expires, None, Some(bind), None) {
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
    /// attempt, a repeat, a change of `ice`, and the rate limit. A repeat of an attempt that
    /// hasn't opened is the device asking again for an answer it didn't get; it doesn't count
    /// against the limit.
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
            if a.ice != *ice {
                tracing::info!(mode, "ignored an offer that changes an attempt's ice");
                return Screened::Dropped;
            }
            if a.open || a.failure.is_some() || a.revoked {
                tracing::info!(mode, "ignored an offer repeated after its attempt went on");
                return Screened::Dropped;
            }
            return Screened::Repeat(id);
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
    // What the attempt is for (a device, a pairing, a hub's target) goes in as it is kept.
    #[allow(clippy::too_many_arguments)]
    fn begin_attempt(
        &self,
        st: &mut State,
        key: Key,
        ice: Ice,
        expires: u64,
        device: Option<DeviceRec>,
        pairing: Option<PairBind>,
        forward: Option<std::net::SocketAddr>,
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
                device,
                pairing,
                forward,
                checking: forward.is_some(),
                answer: None,
                settled: watch::channel(false).0,
                failure: None,
                open: false,
                frames: None,
                written: None,
                task: None,
                revoked: false,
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

    /// What goes back for an offer's verdict: the answer once it is gathered (waiting for it
    /// up to `ANSWER_WITHIN`), a rejection, or nothing.
    async fn follow(&self, verdict: Verdict, attempt: [u8; 16], expires: u64) -> Option<Value> {
        match verdict {
            Verdict::Started(id) | Verdict::Repeat(id) => self.answer_for(id).await,
            Verdict::Reject(code) => {
                let expires = expires.min(self.now() + ATTEMPT_LIFETIME);
                Some(json!({
                    "t": "rtc.reject", "id": random_id(), "expires": expires,
                    "attempt": b64(&attempt), "code": code,
                }))
            }
            Verdict::Dropped => None,
        }
    }

    // ------------------------------------------------------------ answers

    /// The answer of an attempt, once its candidates are gathered: `None` if it fails first,
    /// is revoked, opens, expires, or takes longer than `ANSWER_WITHIN`. The device asks
    /// again with the same offer and gets the answer then.
    async fn answer_for(&self, id: AttemptId) -> Option<Value> {
        let mut settled = self.state().attempts.get(&id)?.settled.subscribe();
        let _ = timeout(ANSWER_WITHIN, settled.wait_for(|s| *s)).await;
        let now = self.now();
        let st = self.state();
        let a = st.attempts.get(&id)?;
        if a.revoked || a.open || a.checking || a.failure.is_some() || now >= a.expires {
            return None;
        }
        let ice = a.answer.as_ref()?;
        Some(answer_message(a.key.attempt, a.expires, ice))
    }

    /// The attempt gathered its candidates: its answer is kept, pruned to fit a reply.
    fn gathered(&self, id: AttemptId, gathered: String) {
        let mut ice = match Ice::parse(gathered.as_bytes()) {
            Ok(ice) => ice,
            Err(e) => {
                self.fail(id, format!("denrei-rtc gathered a malformed ice: {e}"));
                return;
            }
        };
        let Some((attempt, expires)) = self
            .state()
            .attempts
            .get(&id)
            .map(|a| (a.key.attempt, a.expires))
        else {
            return;
        };
        loop {
            let len = serde_json::to_vec(&answer_message(attempt, expires, &ice.to_value()))
                .map_or(usize::MAX, |v| v.len());
            if crate::relay::reply_len(len) <= crate::relay::MAX_REPLY {
                break;
            }
            if !prune(&mut ice) {
                self.fail(id, "the answer doesn't fit a reply".into());
                return;
            }
        }
        let mut st = self.state();
        if !st.attempts.contains_key(&id) {
            return;
        }
        st.no_address = ice.candidates.is_empty();
        if st.no_address {
            tracing::warn!(attempt = id, "gathered an answer without any address");
        }
        if let Some(a) = st.attempts.get_mut(&id) {
            a.answer = Some(ice.to_value());
            a.settled.send_replace(true);
            tracing::info!(attempt = id, "gathered an answer");
        }
    }

    /// The attempt fails on this side: it closes, and `reason` is what it reports.
    fn fail(&self, id: AttemptId, reason: String) {
        tracing::info!(attempt = id, reason, "an attempt failed");
        if let Some(a) = self.state().attempts.get_mut(&id) {
            a.failure.get_or_insert(reason);
            a.settled.send_replace(true);
        }
        self.0.rtc.close(id);
    }

    // ------------------------------------------------------------ events

    pub(crate) fn on_event(&self, ev: Event) {
        let id = ev.attempt;
        match ev.kind {
            EventKind::Gathered(ice) => self.gathered(id, ice),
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
        if a.revoked {
            drop(st);
            self.0.rtc.close(id);
            return;
        }
        // A hub's attempt is relayed to its target, unread.
        if let Some(addr) = a.forward {
            let (frames_tx, frames) = mpsc::unbounded_channel();
            let (written_tx, written) = watch::channel(0);
            a.open = true;
            a.frames = Some(frames_tx);
            a.written = Some(written_tx);
            let task = tokio::spawn(hub::relay(
                self.0.rtc.clone(),
                id,
                addr,
                self.forward_check(),
                frames,
                written,
            ));
            a.task = Some(task.abort_handle());
            tracing::info!(
                mode = Mode::Hub.as_str(),
                attempt = id,
                "a data channel opened"
            );
            self.record(&mut st, Mode::Hub, "connected", None);
            return;
        }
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
                .unwrap_or_else(|| reason.as_str().to_owned());
            self.record(&mut st, a.key.mode, "failed", Some(why));
        }
        drop(st);
        // A relayed channel ends with its attempt: its TCP connection closes at once.
        if a.forward.is_some()
            && let Some(t) = &a.task
        {
            t.abort();
        }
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
    /// locked, right after the revocation. Its next message through the relay is answered
    /// with `unpaired`.
    pub fn revoke(&self, device: &str) {
        let mut st = self.state();
        let mut mine: Vec<AttemptId> = Vec::new();
        for (id, a) in st
            .attempts
            .iter_mut()
            .filter(|(_, a)| a.key.peer == device && a.key.mode != Mode::Pairing)
        {
            a.revoked = true;
            a.settled.send_replace(true);
            if let Some(t) = &a.task {
                t.abort();
            }
            mine.push(*id);
        }
        drop(st);
        for id in mine {
            self.0.rtc.close(id);
        }
    }
}

struct PairChecked {
    attempt: [u8; 16],
    ice: Ice,
    expires: u64,
    box_key: Vec<u8>,
}

/// The proof of a `pair.offer`: HMAC-SHA256 keyed with the ticket secret, over the context,
/// the attempt and the device's two keys (docs/spec/06-security.md#pairing).
pub fn pair_offer_proof(
    ticket: &[u8; 32],
    attempt: &[u8; 16],
    sign_key: &[u8],
    box_key: &[u8],
) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(ticket).expect("any key length");
    mac.update(PAIR_OFFER_CONTEXT);
    mac.update(attempt);
    mac.update(sign_key);
    mac.update(box_key);
    mac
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
