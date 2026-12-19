//! The push side of the Mac app (docs/spec/04-transport.md#push-gateway).
//!
//! The Mac app hands the daemon its APNs token and every push it receives. From them the
//! daemon:
//! - binds the token at the gateway, and renews the binding before it ends;
//! - issues push addresses to the paired devices, and resends each new one as a quiet
//!   sealed push until the device acknowledges it;
//! - opens sealed pushes from devices: commands, signaling messages that carry push
//!   addresses and acknowledgements, and offers for the internet path, which go to
//!   [`crate::internet`].
//!
//! A worker task does the binding and the resending; it wakes when the push state changes,
//! and at least hourly. Everything in a received push is untrusted until its seal and
//! signature check out, and is handled without panicking whatever it holds.

pub(crate) mod alerts;
pub mod gateway;
pub(crate) mod live;
#[cfg(test)]
pub(crate) mod tests;

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::Duration;

use denrei_proto::Text;
use denrei_proto::ids::{b64, decode_id, parse_pub, sign, unb64};
use denrei_proto::push::{
    Address, BindingBody, Purpose, PushBody, RequestBody, Signed, confirm_message, pair_push_key,
    renew_message,
};
use denrei_proto::sealed::{self, Kind};
use denrei_proto::{ClientMessage, CommandResult};
use rand_core::{OsRng, RngCore};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::control::SharedEngine;
use crate::engine::{Engine, MAC_APP, PushToken, StoredBinding, TokenApplied};
use crate::keys::HostKeys;
use crate::pairing::Pairing;
use crate::store::DeviceRec;
use crate::util::{now_ms, now_secs};
use gateway::{Gateway, GatewayError};

/// Renew a binding once fewer than this many seconds remain.
const RENEW_BEFORE: u64 = 30 * 86_400;
/// How long a bind request waits for its challenge push before it is sent again.
const CHALLENGE_WAIT: u64 = 300;
/// A challenge older than this is no longer accepted by the gateway.
const CHALLENGE_MAX_AGE: u64 = 600;
/// Bind requests whose challenge never came, before the status reports a failure.
const CHALLENGE_TRIES: u32 = 3;
const BIND_BACKOFF_MAX: u64 = 3600;
/// A new address is first pushed this long after it was issued, so a device with an open
/// channel can acknowledge it there first.
const RESEND_FIRST: u64 = 60;
const RESEND_MAX: u64 = 6 * 3600;
/// Signaling message ids are remembered this long; messages expire at most this far ahead.
const SIGNAL_WINDOW: u64 = 600;
/// Allowed difference between the device's clock and the Mac's.
const CLOCK_SKEW: u64 = 60;
/// Most signaling ids remembered at once.
const MAX_SEEN: usize = 4096;
/// Expiry of the pushes the host sends, from now: below the gateway's 600 s limit, with
/// room for clock differences.
const PUSH_EXPIRES_IN: u64 = 480;
/// Budgets of a push request (docs/spec/04-transport.md#requests).
const MAX_REQUEST: usize = 8 * 1024;
const MAX_APNS_PAYLOAD: usize = 4096;
/// Longest sealed message (`s`) taken from a received push.
const MAX_SEALED_TEXT: usize = 8 * 1024;
/// Hourly at least: renewal checks and address lifetimes.
const IDLE_WAKE: u64 = 3600;
/// Longest push payload taken from the Mac app (APNs payloads are at most 4 KB).
pub const MAX_PUSH_PAYLOAD: usize = 16 * 1024;
/// Received pushes handled at once; beyond that the Mac app is told the daemon is busy.
const MAX_IN_FLIGHT: usize = 8;

/// What the Mac app's menu shows about pushes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum PushStatus {
    /// The Mac app has given no APNs token.
    None,
    /// A binding is being made.
    Binding,
    /// The token is bound until `expires` (Unix seconds).
    Bound { expires: u64 },
    /// There is no binding, and the last attempt failed.
    Failed { reason: String },
}

impl std::fmt::Display for PushStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::None => f.write_str("none (the Mac app has not registered for pushes)"),
            Self::Binding => f.write_str("binding"),
            Self::Bound { expires } => {
                match std::time::UNIX_EPOCH.checked_add(Duration::from_secs(*expires)) {
                    Some(at) if *expires < 253_402_300_800 => {
                        write!(f, "bound until {}", humantime::format_rfc3339_seconds(at))
                    }
                    _ => write!(f, "bound"),
                }
            }
            Self::Failed { reason } => write!(f, "failed: {reason}"),
        }
    }
}

/// Seconds since the Unix epoch; replaceable in tests.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

#[derive(Default)]
struct State {
    /// Why the last bind attempt failed, while it matters.
    failure: Option<String>,
    /// Bind attempts in a row that ended without a binding.
    attempts: u32,
    /// No bind request before this time.
    next_bind_at: u64,
    /// When the last bind request was accepted, while its challenge hasn't come.
    awaiting: Option<u64>,
    /// A challenge from a push, to confirm: `c` and `t`.
    challenge: Option<([u8; 32], u64)>,
    /// The registration the attempts are for: a new one starts over.
    for_token: Option<PushToken>,
    /// Per device, the resending of its pending address.
    resends: HashMap<String, Resend>,
    /// Per device, slot and address, no push before this time: the gateway answered `429`.
    limited: HashMap<(String, String, String), u64>,
}

struct Resend {
    generation: u64,
    attempts: u32,
    next_at: u64,
}

/// Who a push goes to: a paired device, or a device pairing over the internet path.
#[derive(Debug, Clone)]
pub(crate) struct Recipient {
    /// The device id, base64url.
    pub id: String,
    /// For logs.
    pub name: String,
    /// The device's box key (65-byte SEC1).
    pub box_key: Vec<u8>,
    /// The address used: the device's app address, unless `slot` says otherwise.
    pub address: Signed,
    /// The address's slot (docs/spec/05-protocol.md#signaling-messages).
    pub slot: String,
    /// A paired device, whose `ios` or `ios-start` address a `410` drops.
    pub paired: bool,
}

/// A push request, sealed and within the budgets.
pub(crate) struct Prepared(Vec<u8>);

/// Why a push to a device wasn't sent.
#[derive(Debug)]
pub(crate) enum SendFailure {
    /// The device has no usable address, or there is no gateway.
    NoRoute,
    /// The device was revoked or paired anew since the push was prepared.
    NotPaired,
    TooLarge,
    /// `410`: the address was dropped.
    Gone,
    RateLimited(u64),
    /// The gateway answered with another 4xx error: the push wasn't sent.
    Refused(String),
    /// The gateway couldn't be reached (no connection was made): the push wasn't sent,
    /// and may go later.
    Unreachable(String),
    /// No answer (or no request): the push may or may not have been sent.
    Failed(String),
}

/// A sealed push, opened as far as its sender allows.
enum Opened {
    /// From a paired device, checked against its key.
    Paired(DeviceRec, Value),
    /// From a device whose latest enrollment was revoked, checked against that record's key
    /// and made for that enrollment: only what concerns its removal is taken.
    Revoked(DeviceRec, Value),
    /// From a device the host doesn't know: not opened yet.
    Unknown,
}

fn bind_backoff(attempts: u32) -> u64 {
    (60u64 << attempts.min(10)).min(BIND_BACKOFF_MAX)
}

fn resend_backoff(attempts: u32) -> u64 {
    (RESEND_FIRST << attempts.min(12)).min(RESEND_MAX)
}

pub(crate) fn random_id() -> String {
    let mut id = [0u8; 16];
    OsRng.fill_bytes(&mut id);
    b64(&id)
}

/// How far ahead of the daemon's clock a `push_token`'s `not_after` may be, in ms.
pub const MAX_TOKEN_WINDOW_MS: i64 = 60_000;

/// When a request was read off its socket, as a position in the daemon's own order of
/// reads: later reads compare greater, whatever the clocks do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReadOrder(u64);

impl ReadOrder {
    /// The next position; call it as the request is read.
    pub fn next() -> Self {
        static READS: AtomicU64 = AtomicU64::new(1);
        Self(READS.fetch_add(1, Ordering::Relaxed))
    }
}

/// Checks the arguments of `push_token`. The app's `gateway` must be a public `https` URL;
/// with `push.gateway` in the config (`overridden`) it isn't used, and one that isn't is
/// ignored.
fn parse_token(args: &Value, overridden: bool) -> anyhow::Result<PushToken> {
    let text = |k: &str| args.get(k).and_then(Value::as_str);
    let token = match args.get("token") {
        None | Some(Value::Null) => None,
        Some(Value::String(t)) => {
            anyhow::ensure!(
                (16..=200).contains(&t.len())
                    && t.len() % 2 == 0
                    && t.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                "token: lowercase hex"
            );
            Some(t.clone())
        }
        Some(_) => anyhow::bail!("token: lowercase hex"),
    };
    let env = text("env").unwrap_or_default();
    anyhow::ensure!(
        env == "sandbox" || env == "production",
        "env: sandbox or production"
    );
    let topic = text("topic").unwrap_or_default();
    anyhow::ensure!(
        !topic.is_empty()
            && topic.len() <= 255
            && topic
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-'),
        "topic: the app's bundle ID"
    );
    // An empty one (a build without a gateway) is none.
    let given = text("gateway").filter(|u| !u.trim().is_empty());
    let gateway = match given.map(gateway::check_public_url) {
        Some(Ok(url)) => Some(url),
        Some(Err(_)) if overridden => None,
        Some(Err(e)) => return Err(e),
        None => None,
    };
    Ok(PushToken {
        token,
        env: env.to_owned(),
        topic: topic.to_owned(),
        gateway,
    })
}

/// The APNs payload the gateway builds for a sealed push to the iOS app, byte for byte
/// (gateway/src/payloads.ts): a background push, or for an urgent one an alert with a fixed
/// text that also wakes the app.
fn apns_payload(from: &str, sealed_text: &str, urgent: bool) -> String {
    let aps = if urgent {
        r#"{"alert":{"title":"denrei","loc-key":"Your Mac answered"},"content-available":1,"mutable-content":1}"#
    } else {
        r#"{"content-available":1}"#
    };
    let text = |s: &str| Value::String(s.to_owned()).to_string();
    format!(
        r#"{{"aps":{aps},"denrei":{{"v":1,"f":{},"s":{}}}}}"#,
        text(from),
        text(sealed_text)
    )
}

/// The length of the APNs payload the gateway builds for a `liveactivity` push
/// (gateway/src/payloads.ts): its fields, renamed, in `aps`.
fn liveactivity_apns_len(payload: &Value) -> usize {
    let mut aps = serde_json::Map::new();
    for (from, to) in [
        ("timestamp", "timestamp"),
        ("event", "event"),
        ("content-state", "content-state"),
        ("stale", "stale-date"),
        ("relevance", "relevance-score"),
        ("dismiss", "dismissal-date"),
        ("attributes-type", "attributes-type"),
        ("attributes", "attributes"),
        ("alert", "alert"),
    ] {
        if let Some(v) = payload.get(from) {
            aps.insert(to.into(), v.clone());
        }
    }
    if payload.get("input-push-token") == Some(&Value::Bool(true)) {
        aps.insert("input-push-token".into(), json!(1));
    }
    json!({ "aps": aps }).to_string().len()
}

fn apns_payload_len(from: &str, sealed_text: &str, urgent: bool) -> usize {
    apns_payload(from, sealed_text, urgent).len()
}

/// The APNs payload the gateway builds for an `alert` push, byte for byte
/// (gateway/src/payloads.ts).
fn alert_apns_payload(from: &str, sealed_text: &str, alert: &AlertShape) -> String {
    let text = |s: &str| Value::String(s.to_owned()).to_string();
    format!(
        r#"{{"aps":{{"alert":{{"title":"denrei","loc-key":"New activity"}},"mutable-content":1,"thread-id":{},"interruption-level":{}}},"denrei":{{"v":1,"f":{},"s":{}}}}}"#,
        text(&alert.thread),
        text(alert.level),
        text(from),
        text(sealed_text)
    )
}

/// How an `alert` push is shown (docs/spec/04-transport.md#requests).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AlertShape {
    /// The notification's `thread-id`.
    pub thread: String,
    /// `passive`, `active` or `time-sensitive`.
    pub level: &'static str,
    /// 5 or 10.
    pub priority: u8,
    /// The collapse id: a newer alert with the same one replaces the notification.
    pub collapse: String,
}

#[derive(Clone)]
pub struct PushService(Arc<Inner>);

struct Inner {
    engine: SharedEngine,
    keys: Option<Arc<HostKeys>>,
    pairing: Pairing,
    gateway: Gateway,
    clock: Clock,
    state: Mutex<State>,
    wake: Notify,
    /// Received pushes being handled.
    in_flight: Arc<tokio::sync::Semaphore>,
    /// The read position of the last `push_token` kept. Read and written only with the
    /// engine locked, so it orders commits.
    token_read: AtomicU64,
    /// The internet path, which takes the offers.
    internet: OnceLock<Weak<crate::internet::Inner>>,
}

impl PushService {
    pub fn new(
        engine: SharedEngine,
        keys: Option<Arc<HostKeys>>,
        pairing: Pairing,
    ) -> anyhow::Result<Self> {
        Self::with_clock(engine, keys, pairing, Arc::new(now_secs))
    }

    pub fn with_clock(
        engine: SharedEngine,
        keys: Option<Arc<HostKeys>>,
        pairing: Pairing,
        clock: Clock,
    ) -> anyhow::Result<Self> {
        Ok(Self(Arc::new(Inner {
            engine,
            keys,
            pairing,
            gateway: Gateway::new()?,
            clock,
            state: Mutex::new(State::default()),
            wake: Notify::new(),
            in_flight: Arc::new(tokio::sync::Semaphore::new(MAX_IN_FLIGHT)),
            token_read: AtomicU64::new(0),
            internet: OnceLock::new(),
        })))
    }

    /// Hands offers for the internet path to `internet`, from now on.
    pub(crate) fn set_internet(&self, internet: &crate::internet::Internet) {
        let _ = self.0.internet.set(internet.downgrade());
    }

    fn internet(&self) -> Option<crate::internet::Internet> {
        self.0
            .internet
            .get()
            .and_then(crate::internet::Internet::upgrade)
    }

    /// Unix seconds, from the service's clock.
    pub(crate) fn now(&self) -> u64 {
        (self.0.clock)()
    }

    fn engine(&self) -> MutexGuard<'_, Engine> {
        self.0.engine.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    // ------------------------------------------------------------ requests from the Mac app

    /// `push_token`: keeps the Mac app's registration and binds it if needed. `read` is
    /// when the request was read off its socket. A request whose `not_after` has passed is
    /// refused as expired, when it is read and again right before it is committed. One read
    /// before a request kept already is refused as superseded, so commits keep the order of
    /// reads however long a request stalls in between: a request still pending from an app
    /// that has quit can't replace the token its relaunch gave since.
    ///
    /// Accepted: the app and the daemon share the Mac's wall clock, so a jump of that clock
    /// backwards by more than the window while a request is in flight (a few seconds) could
    /// still let it be committed after the app gave up on it.
    pub fn set_token(&self, args: &Value, read: ReadOrder) -> anyhow::Result<TokenApplied> {
        let overridden = self.engine().config().push.gateway.is_some();
        let token = parse_token(args, overridden)?;
        let not_after = args
            .get("not_after")
            .and_then(Value::as_i64)
            .ok_or_else(|| anyhow::anyhow!("not_after: Unix ms, a few seconds from now"))?;
        let now = now_ms();
        anyhow::ensure!(
            not_after <= now.saturating_add(MAX_TOKEN_WINDOW_MS),
            "not_after: at most 60 seconds from now"
        );
        // Superseded before expired: a sender retries an expired request with a fresh
        // window, which must not replace a newer token that was kept meanwhile.
        if self.0.token_read.load(Ordering::Relaxed) > read.0 {
            return Ok(TokenApplied::Superseded);
        }
        if now > not_after {
            return Ok(TokenApplied::Expired);
        }
        let applied = {
            let mut engine = self.engine();
            if self.0.token_read.load(Ordering::Relaxed) > read.0 {
                return Ok(TokenApplied::Superseded);
            }
            let applied = engine.set_push_token(&token, not_after, now_ms)?;
            if let TokenApplied::Applied { .. } = applied {
                self.0.token_read.store(read.0, Ordering::Relaxed);
            }
            applied
        };
        let TokenApplied::Applied { changed } = applied else {
            return Ok(applied);
        };
        if changed {
            tracing::info!(
                registered = token.token.is_some(),
                env = token.env,
                "the Mac app's push registration changed"
            );
        }
        self.0.wake.notify_one();
        Ok(applied)
    }

    /// `push`: handles a received push in a task, so the request is answered at once. At
    /// most [`MAX_IN_FLIGHT`] at a time: beyond that it is refused, not queued.
    pub fn received(&self, payload: Value) -> anyhow::Result<()> {
        let Ok(permit) = self.0.in_flight.clone().try_acquire_owned() else {
            anyhow::bail!("busy");
        };
        let this = self.clone();
        tokio::spawn(async move {
            this.dispatch(payload).await;
            drop(permit);
        });
        Ok(())
    }

    pub fn status(&self) -> PushStatus {
        let now = self.now();
        {
            let e = self.engine();
            if e.push_token().and_then(|t| t.token).is_none() {
                return PushStatus::None;
            }
            if let Some((_, b)) = e.current_binding(now) {
                return PushStatus::Bound { expires: b.expires };
            }
        }
        match &self.state().failure {
            Some(reason) => PushStatus::Failed {
                reason: reason.clone(),
            },
            None => PushStatus::Binding,
        }
    }

    /// The pairing address for a ticket, valid while the ticket is, when the Mac app has a
    /// binding (docs/spec/06-security.md#pairing).
    pub fn pairing_address(&self, ticket: &[u8; 32], ttl: Duration) -> Option<Signed> {
        let now = self.now();
        let key = pair_push_key(ticket);
        self.engine()
            .pairing_address(key.verifying_key(), now + ttl.as_secs(), now)
    }

    // ------------------------------------------------------------ the worker

    /// Binds, renews and resends until the task is dropped.
    pub async fn run(self) {
        let mut changes = self.engine().watch_push();
        loop {
            let wait = self.tick().await;
            tokio::select! {
                () = tokio::time::sleep(Duration::from_secs(wait)) => {}
                () = self.0.wake.notified() => {}
                r = changes.changed() => if r.is_err() { return },
            }
        }
    }

    /// One round of work. Returns the seconds until the next one is due.
    pub(crate) async fn tick(&self) -> u64 {
        let next_bind = self.bind_step().await;
        let now = self.now();
        self.engine().refresh_host_addresses(now);
        let next_resend = self.resend_step().await;
        let next_unpair = self.unpair_step().await;
        let now = self.now();
        [next_bind, next_resend, next_unpair]
            .into_iter()
            .flatten()
            .map(|at| at.saturating_sub(now))
            .fold(IDLE_WAKE, u64::min)
            .max(1)
    }

    /// Confirms a received challenge, or sends a bind request when the token has no
    /// binding or its binding nears its end. Returns when it wants to run again.
    async fn bind_step(&self) -> Option<u64> {
        let now = self.now();
        let (token, gateway, current, owner) = {
            let e = self.engine();
            (
                e.push_token(),
                e.gateway_url(),
                e.current_binding(now),
                e.owner_text(),
            )
        };
        let Some((token, hex)) = token.and_then(|t| t.token.clone().map(|h| (t, h))) else {
            let mut st = self.state();
            st.failure = None;
            st.awaiting = None;
            return None;
        };
        {
            let mut st = self.state();
            if st.for_token.as_ref() != Some(&token) {
                let resends = std::mem::take(&mut st.resends);
                let limited = std::mem::take(&mut st.limited);
                *st = State {
                    for_token: Some(token.clone()),
                    challenge: st.challenge.take(),
                    resends,
                    limited,
                    ..State::default()
                };
            }
        }
        let (Some(keys), Some(owner)) = (self.0.keys.clone(), owner) else {
            self.state().failure = Some("this Mac has no host keys; run denrei init".into());
            return None;
        };
        let Some(gw) = gateway else {
            self.state().failure = Some("no gateway URL".into());
            return None;
        };

        let challenge = self.state().challenge.take();
        if let Some((c, t)) = challenge {
            if t.saturating_add(CHALLENGE_MAX_AGE) > now && t <= now + CLOCK_SKEW {
                let req = json!({
                    "token": hex, "app": MAC_APP, "owner": owner, "t": t, "c": b64(&c),
                    "sig": b64(&sign(&keys.sign, &confirm_message(&c))),
                });
                let answer = self.0.gateway.confirm(&gw, &req).await;
                let accepted = match answer {
                    Ok(binding) => self.accept_binding(&gw, binding, now),
                    Err(e) => Err(e.to_string()),
                };
                let mut st = self.state();
                match accepted {
                    Ok(expires) => {
                        tracing::info!(expires, "bound the Mac app's push token");
                        st.failure = None;
                        st.attempts = 0;
                        st.awaiting = None;
                        st.next_bind_at = 0;
                        return None;
                    }
                    Err(reason) => {
                        tracing::warn!(reason, "confirming a bind challenge failed");
                        // A challenge nobody here asked for (another owner's) fails too.
                        if st.awaiting.is_some() {
                            st.failure = Some(reason);
                        }
                    }
                }
            } else {
                tracing::debug!("ignored an outdated bind challenge");
            }
        }

        let needs = current
            .as_ref()
            .is_none_or(|(_, b)| b.expires.saturating_sub(now) < RENEW_BEFORE);
        if !needs {
            let mut st = self.state();
            st.failure = None;
            st.awaiting = None;
            st.attempts = 0;
            return None;
        }
        {
            let st = self.state();
            if now < st.next_bind_at {
                return Some(st.next_bind_at);
            }
        }
        let mut req = json!({"token": hex, "app": MAC_APP, "owner": owner});
        if let Some((binding, _)) = &current {
            let Ok(msg) = renew_message(&binding.sig, now) else {
                return None;
            };
            req["renew"] = json!({
                "binding": binding, "t": now, "sig": b64(&sign(&keys.sign, &msg)),
            });
        }
        let renewing = current.is_some();
        let result = self.0.gateway.bind(&gw, &req).await;
        let mut st = self.state();
        st.attempts = st.attempts.saturating_add(1);
        match result {
            Ok(()) => {
                tracing::info!(renewing, "asked the gateway for a bind challenge");
                st.awaiting = Some(now);
                st.next_bind_at = now + CHALLENGE_WAIT.max(bind_backoff(st.attempts));
                if st.attempts > CHALLENGE_TRIES {
                    st.failure =
                        Some("no bind challenge arrived; check the Mac app's push setup".into());
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, renewing, "a bind request failed");
                st.next_bind_at = now + e.retry_after().unwrap_or(0).max(bind_backoff(st.attempts));
                st.failure = Some(e.to_string());
            }
        }
        Some(st.next_bind_at)
    }

    /// Keeps a binding from the gateway if it is one for the current token and this host.
    fn accept_binding(&self, gw: &str, binding: Signed, now: u64) -> Result<u64, String> {
        let body: BindingBody = binding
            .decode()
            .map_err(|_| "the gateway's binding is malformed".to_owned())?;
        let mut e = self.engine();
        let fits = e.push_token().is_some_and(|t| e.binding_fits(&body, &t));
        // A binding is issued for the challenge just sent and lasts 400 days.
        let plausible = body.issued <= now + CLOCK_SKEW
            && body.expires
                <= body
                    .issued
                    .saturating_add(denrei_proto::push::BINDING_LIFETIME);
        if !fits || !plausible || body.expires <= now || e.gateway_url().as_deref() != Some(gw) {
            return Err("the gateway's binding is for another token or app".into());
        }
        e.set_binding(&StoredBinding {
            gateway: gw.to_owned(),
            binding,
        })
        .map_err(|err| format!("cannot keep the binding: {err:#}"))?;
        Ok(body.expires)
    }

    /// Pushes each pending host address to its device, with backoff, until the device
    /// acknowledges it. Returns when the next one is due.
    async fn resend_step(&self) -> Option<u64> {
        let now = self.now();
        let pending = self.engine().pending_host_addresses(now);
        let mut next: Option<u64> = None;
        let mut due = Vec::new();
        {
            let mut st = self.state();
            st.resends
                .retain(|id, _| pending.iter().any(|p| &p.device.id == id));
            for p in &pending {
                let fresh = Resend {
                    generation: p.generation,
                    attempts: 0,
                    next_at: p.issued_at + RESEND_FIRST,
                };
                let r = st.resends.entry(p.device.id.clone()).or_insert(fresh);
                if r.generation != p.generation {
                    *r = Resend {
                        generation: p.generation,
                        attempts: 0,
                        next_at: p.issued_at + RESEND_FIRST,
                    };
                }
                if p.ios.is_none() {
                    // No route but a channel: the next welcome carries it.
                    continue;
                }
                if now >= r.next_at {
                    due.push(p.clone());
                } else {
                    next = Some(next.map_or(r.next_at, |n| n.min(r.next_at)));
                }
            }
        }
        for p in due {
            // With the key it was issued with: an acknowledgement covers both. Not sent if
            // the device was revoked or paired anew, or the address replaced, meanwhile.
            let msg = json!({
                "t": "host.address", "id": random_id(), "expires": now + PUSH_EXPIRES_IN,
                "push": p.address, "discovery_key": p.discovery_key.key,
                "discovery_epoch": p.discovery_key.epoch,
            });
            let generation = Some(p.generation);
            let result = self
                .send_to_device_if(&p.device, &msg, |e| {
                    e.host_address_state(&p.device.id).map(|(_, g)| g) == generation
                })
                .await;
            let now = self.now();
            let mut st = self.state();
            if matches!(result, Err(SendFailure::NotPaired)) {
                st.resends.remove(&p.device.id);
                continue;
            }
            let Some(r) = st.resends.get_mut(&p.device.id) else {
                continue;
            };
            match result {
                Ok(()) => {
                    tracing::info!(
                        device = p.device.name,
                        generation = p.generation,
                        "pushed a new address to a device"
                    );
                    r.attempts = r.attempts.saturating_add(1);
                    r.next_at = now + resend_backoff(r.attempts);
                }
                Err(SendFailure::RateLimited(after)) => r.next_at = now + after.max(RESEND_FIRST),
                Err(SendFailure::TooLarge) => r.next_at = u64::MAX,
                // Handled above.
                Err(SendFailure::NotPaired) => {}
                Err(SendFailure::Gone | SendFailure::NoRoute) => {
                    r.next_at = now + RESEND_FIRST;
                }
                Err(
                    SendFailure::Failed(reason)
                    | SendFailure::Refused(reason)
                    | SendFailure::Unreachable(reason),
                ) => {
                    tracing::warn!(device = p.device.name, reason, "pushing an address failed");
                    r.attempts = r.attempts.saturating_add(1);
                    r.next_at = now + resend_backoff(r.attempts);
                }
            }
            if r.next_at != u64::MAX {
                next = Some(next.map_or(r.next_at, |n| n.min(r.next_at)));
            }
        }
        next
    }

    /// Pushes `unpaired` to each device revoked at the Mac, with backoff, until the device
    /// acknowledges it or its address expires (docs/spec/06-security.md#revocation).
    /// Returns when the next one is due.
    async fn unpair_step(&self) -> Option<u64> {
        let now = self.now();
        let notices = self.engine().unpair_notices();
        let mut next: Option<u64> = None;
        for mut n in notices {
            // Paired anew: the earlier enrollment's notice goes once the new one is final (a
            // pairing taken back, even by a restart, leaves it), and waits until then.
            let active = self.engine().active_device(&n.device_id).is_some();
            if active {
                if self.0.pairing.is_staged(&n.device_id) {
                    next = Some(next.map_or(now + RESEND_FIRST, |t| t.min(now + RESEND_FIRST)));
                } else {
                    self.engine().drop_unpair_notice(&n.device_id, n.enrollment);
                }
                continue;
            }
            if n.expires <= now {
                tracing::info!(
                    id = n.device_id,
                    "gave up telling a revoked device: its address expired"
                );
                self.engine().drop_unpair_notice(&n.device_id, n.enrollment);
                continue;
            }
            if n.next_at > now {
                next = Some(next.map_or(n.next_at, |t| t.min(n.next_at)));
                continue;
            }
            let to = Recipient {
                id: n.device_id.clone(),
                name: n.device_id.chars().take(6).collect(),
                box_key: n.box_key.clone(),
                address: n.address.clone(),
                slot: "ios".into(),
                // Its addresses went with the revocation: a `410` drops only this notice.
                paired: false,
            };
            let msg = json!({
                "t": "unpaired", "id": random_id(),
                "expires": (now + PUSH_EXPIRES_IN).min(n.expires),
                "enrollment": n.enrollment,
            });
            let (id, enrollment) = (n.device_id.clone(), n.enrollment);
            let result = match self.prepare(&to, &msg, false, now + PUSH_EXPIRES_IN) {
                // Not sent once the notice is gone (acknowledged, or the device paired anew).
                Ok(p) => {
                    self.post_if(&to, p, |e| {
                        e.unpair_notices()
                            .iter()
                            .any(|k| k.device_id == id && k.enrollment == enrollment)
                    })
                    .await
                }
                Err(e) => Err(e),
            };
            let now = self.now();
            n.last_at = now;
            match result {
                Ok(()) => {
                    tracing::info!(id = n.device_id, "told a revoked device by push");
                    n.attempts = n.attempts.saturating_add(1);
                    n.next_at = now + resend_backoff(n.attempts);
                }
                Err(SendFailure::NotPaired) => continue,
                Err(SendFailure::Gone | SendFailure::TooLarge) => {
                    self.engine().drop_unpair_notice(&n.device_id, n.enrollment);
                    continue;
                }
                Err(SendFailure::RateLimited(after)) => {
                    n.next_at = now + after.max(RESEND_FIRST);
                    // Not sooner when the device's traffic asks for it again.
                    n.last_at = n.next_at - RESEND_FIRST;
                }
                Err(SendFailure::NoRoute) => n.next_at = now + RESEND_FIRST,
                Err(
                    SendFailure::Failed(reason)
                    | SendFailure::Refused(reason)
                    | SendFailure::Unreachable(reason),
                ) => {
                    tracing::warn!(id = n.device_id, reason, "telling a revoked device failed");
                    n.attempts = n.attempts.saturating_add(1);
                    n.next_at = now + resend_backoff(n.attempts);
                }
            }
            self.engine().unpair_notice_tried(&n);
            next = Some(next.map_or(n.next_at, |t| t.min(n.next_at)));
        }
        next
    }

    // ------------------------------------------------------------ sending

    /// Sends `msg` to a device's app as a quiet sealed push (`Kind::Push`).
    async fn send_to_device(&self, device: &DeviceRec, msg: &Value) -> Result<(), SendFailure> {
        self.send_to_device_if(device, msg, |_| true).await
    }

    /// As [`Self::send_to_device`], if `still` holds. Right before sending, with the engine
    /// locked, the device must still be the same active enrollment, and `still` true;
    /// otherwise nothing is sent.
    async fn send_to_device_if(
        &self,
        device: &DeviceRec,
        msg: &Value,
        still: impl FnOnce(&Engine) -> bool,
    ) -> Result<(), SendFailure> {
        let to = self.recipient_if(device, still)?;
        let prepared = self.prepare(&to, msg, false, self.now() + PUSH_EXPIRES_IN)?;
        self.post(&to, prepared).await
    }

    /// Where pushes to a paired device go: its app address, checked with the engine locked
    /// against the enrollment the caller has and `still`.
    pub(crate) fn recipient_if(
        &self,
        device: &DeviceRec,
        still: impl FnOnce(&Engine) -> bool,
    ) -> Result<Recipient, SendFailure> {
        let e = self.engine();
        if !still(&e) {
            return Err(SendFailure::NotPaired);
        }
        self.recipient_in(&e, device)
    }

    /// [`Self::recipient_if`] with the engine already locked.
    pub(crate) fn recipient_in(
        &self,
        e: &Engine,
        device: &DeviceRec,
    ) -> Result<Recipient, SendFailure> {
        if !self.same_enrollment(e, device) {
            return Err(SendFailure::NotPaired);
        }
        let address = e
            .device_address(&device.id, "ios", self.now())
            .ok_or(SendFailure::NoRoute)?;
        Ok(Recipient {
            id: device.id.clone(),
            name: device.name.clone(),
            box_key: device.box_key.clone(),
            address,
            slot: "ios".into(),
            paired: true,
        })
    }

    /// A `liveactivity` push (docs/spec/04-transport.md#requests) with `payload` as the
    /// gateway takes it, within both budgets. Not sealed: Live Activity content is
    /// plaintext by design.
    pub(crate) fn prepare_liveactivity(
        &self,
        to: &Recipient,
        payload: &Value,
        expires: u64,
    ) -> Result<Prepared, SendFailure> {
        let keys = self.0.keys.clone().ok_or(SendFailure::NoRoute)?;
        let now = self.now();
        if liveactivity_apns_len(payload) > MAX_APNS_PAYLOAD {
            return Err(SendFailure::TooLarge);
        }
        let request = RequestBody {
            address_sig: String::new(),
            id: random_id(),
            kind: "liveactivity".into(),
            urgent: None,
            from: None,
            // A Live Activity push's timestamp may be a little ahead of the clock (each
            // activity's pushes get later ones), and its expiry with it.
            expires: expires.clamp(now + 1, now + PUSH_EXPIRES_IN + CLOCK_SKEW),
            collapse: None,
            alert: None,
            payload: Some(payload.clone()),
        };
        let body = PushBody::new(&keys.sign, &to.address, request)
            .map_err(|e| SendFailure::Failed(e.to_string()))?;
        let bytes = serde_json::to_vec(&body).map_err(|_| SendFailure::TooLarge)?;
        if bytes.len() > MAX_REQUEST {
            return Err(SendFailure::TooLarge);
        }
        Ok(Prepared(bytes))
    }

    /// Seals `msg` to the recipient and builds the gateway request, checking both budgets
    /// ([`SendFailure::TooLarge`] if it doesn't fit). `expires` is the push's expiry.
    pub(crate) fn prepare(
        &self,
        to: &Recipient,
        msg: &Value,
        urgent: bool,
        expires: u64,
    ) -> Result<Prepared, SendFailure> {
        self.prepare_as(to, msg, expires, Err(urgent))
    }

    /// As [`Self::prepare`], for an `alert` push shown as `alert` says.
    pub(crate) fn prepare_alert(
        &self,
        to: &Recipient,
        msg: &Value,
        alert: &AlertShape,
        expires: u64,
    ) -> Result<Prepared, SendFailure> {
        self.prepare_as(to, msg, expires, Ok(alert))
    }

    /// A `sealed` push (`Err(urgent)`) or an `alert` push.
    fn prepare_as(
        &self,
        to: &Recipient,
        msg: &Value,
        expires: u64,
        shape: Result<&AlertShape, bool>,
    ) -> Result<Prepared, SendFailure> {
        let keys = self.0.keys.clone().ok_or(SendFailure::NoRoute)?;
        let now = self.now();
        let device_id = decode_id(&to.id).map_err(|_| SendFailure::NoRoute)?;
        let plaintext = serde_json::to_vec(msg).map_err(|_| SendFailure::TooLarge)?;
        let sealed = sealed::seal(
            Kind::Push,
            &keys.id,
            &device_id,
            &keys.sign,
            &to.box_key,
            &plaintext,
            &mut OsRng,
        )
        .map_err(|e| SendFailure::Failed(e.to_string()))?;
        let sealed_text = b64(&sealed);
        let from = keys.id_text();
        let apns_len = match shape {
            Ok(alert) => alert_apns_payload(&from, &sealed_text, alert).len(),
            Err(urgent) => apns_payload_len(&from, &sealed_text, urgent),
        };
        if apns_len > MAX_APNS_PAYLOAD {
            return Err(SendFailure::TooLarge);
        }
        let (kind, urgent, collapse, alert) = match shape {
            Ok(a) => (
                "alert",
                None,
                Some(a.collapse.clone()),
                Some(json!({"thread": a.thread, "level": a.level, "priority": a.priority})),
            ),
            Err(urgent) => ("sealed", Some(urgent), None, None),
        };
        let request = RequestBody {
            address_sig: String::new(),
            id: random_id(),
            kind: kind.into(),
            urgent,
            from: Some(from),
            expires: expires.clamp(now + 1, now + PUSH_EXPIRES_IN),
            collapse,
            alert,
            payload: Some(Value::String(sealed_text)),
        };
        let body = PushBody::new(&keys.sign, &to.address, request)
            .map_err(|e| SendFailure::Failed(e.to_string()))?;
        let bytes = serde_json::to_vec(&body).map_err(|_| SendFailure::TooLarge)?;
        if bytes.len() > MAX_REQUEST {
            return Err(SendFailure::TooLarge);
        }
        Ok(Prepared(bytes))
    }

    /// Sends a prepared push through the gateway. A `410` drops a paired device's address;
    /// a `429` holds back every push to the recipient until `Retry-After`.
    pub(crate) async fn post(&self, to: &Recipient, prepared: Prepared) -> Result<(), SendFailure> {
        self.post_if(to, prepared, |_| true).await
    }

    /// [`Self::post`], if `still` holds with the engine locked as the request leaves:
    /// [`SendFailure::NotPaired`] if not. A revocation, made with the engine locked, comes
    /// either before that check or after the request left.
    pub(crate) async fn post_if(
        &self,
        to: &Recipient,
        prepared: Prepared,
        still: impl FnOnce(&Engine) -> bool,
    ) -> Result<(), SendFailure> {
        let now = self.now();
        // A 429 holds the device's pushes to the app; a Live Activity's (or push-to-start)
        // address is held on its own, and a newer one isn't.
        let scope = if to.slot == "ios" {
            String::new()
        } else {
            to.address.sig.clone()
        };
        let limit_key = (to.id.clone(), to.slot.clone(), scope);
        {
            let mut st = self.state();
            st.limited.retain(|_, until| *until > now);
            if let Some(until) = st.limited.get(&limit_key) {
                return Err(SendFailure::RateLimited(until - now));
            }
        }
        let gw = {
            let e = self.engine();
            if !still(&e) {
                return Err(SendFailure::NotPaired);
            }
            e.gateway_url().ok_or(SendFailure::NoRoute)?
        };
        match self.0.gateway.push(&gw, prepared.0).await {
            Ok(()) => Ok(()),
            Err(e) if e.status() == Some(410) => {
                tracing::info!(
                    device = to.name,
                    slot = to.slot,
                    "the gateway dropped a device's address"
                );
                if to.paired && crate::engine::DEVICE_SLOTS.contains(&to.slot.as_str()) {
                    self.engine()
                        .device_address_gone(&to.id, &to.slot, &to.address.sig);
                }
                Err(SendFailure::Gone)
            }
            Err(GatewayError::TooLarge) => Err(SendFailure::TooLarge),
            // No connection was made: the push didn't leave.
            Err(GatewayError::Unreachable(reason)) => Err(SendFailure::Unreachable(reason)),
            Err(e) => match e.retry_after() {
                Some(after) => {
                    // The limit is the token's: every push to that address waits.
                    let until = self.now() + after;
                    self.state().limited.insert(limit_key, until);
                    Err(SendFailure::RateLimited(after))
                }
                // A 4xx refused the push, and so did APNs when the gateway passes on its
                // answer (a passing one: tried again like an unreachable gateway); another
                // 5xx (the gateway's 502 when APNs didn't answer included) may come after
                // APNs took it.
                None if e.status().is_some_and(|s| (400..500).contains(&s)) => {
                    Err(SendFailure::Refused(e.to_string()))
                }
                None if e.apns_refused() == Some(false) => Err(SendFailure::Refused(e.to_string())),
                // The gateway can't send at all yet: nothing left, so it may go later.
                None if e.status() == Some(500) && e.message() == Some("misconfigured") => {
                    Err(SendFailure::Unreachable(e.to_string()))
                }
                None if e.apns_refused() == Some(true) => {
                    Err(SendFailure::Unreachable(e.to_string()))
                }
                None => Err(SendFailure::Failed(e.to_string())),
            },
        }
    }

    // ------------------------------------------------------------ received pushes

    /// Handles one push the Mac app received: a bind challenge, or a sealed message from a
    /// paired device. Anything else is ignored.
    pub(crate) async fn dispatch(&self, payload: Value) {
        let Some(denrei) = payload.get("denrei") else {
            tracing::debug!("ignored a push without denrei content");
            return;
        };
        if denrei.get("v").and_then(Value::as_u64) != Some(1) {
            tracing::debug!("ignored a push of another version");
            return;
        }
        if let Some(bind) = denrei.get("bind") {
            self.challenge(bind);
            return;
        }
        let (Some(from), Some(text)) = (
            denrei.get("f").and_then(Value::as_str),
            denrei.get("s").and_then(Value::as_str),
        ) else {
            tracing::debug!("ignored a push without a sealed message");
            return;
        };
        if from.len() > 64 || text.len() > MAX_SEALED_TEXT {
            tracing::warn!("ignored an oversized push");
            return;
        }
        let Some(opened) = self.open(from, text) else {
            return;
        };
        let (device, msg) = match opened {
            Opened::Paired(device, msg) => (device, msg),
            Opened::Revoked(device, msg) => {
                self.of_revoked(&device, &msg).await;
                return;
            }
            // Only a `pair.offer` comes from a device the host doesn't know yet.
            Opened::Unknown => {
                let internet = self.internet().filter(|i| i.pairs_over_internet());
                match internet {
                    Some(i) => i.unknown_sender(from, text).await,
                    None => {
                        tracing::info!("ignored a sealed push from a device that isn't paired")
                    }
                }
                return;
            }
        };
        let t = msg.get("t").and_then(Value::as_str).unwrap_or_default();
        match t {
            "cmd" => self.sealed_command(&device, &msg).await,
            "push.addresses" | "address.ack" => {
                if self.fresh_signal(&device.name, &msg) {
                    self.signal(&device, t, &msg).await;
                }
            }
            "unpaired" => {
                if self.fresh_signal(&device.name, &msg) {
                    self.unpaired(&device, &msg).await;
                }
            }
            "rtc.offer" => match self.internet() {
                Some(i) => {
                    if self.fresh_signal(&device.name, &msg) {
                        i.rtc_offer(device, msg).await;
                    }
                }
                None => tracing::info!(
                    device = device.name,
                    "ignored an offer: the internet path is not running"
                ),
            },
            "pair.offer" => match self.internet().filter(|i| i.pairs_over_internet()) {
                Some(i) => i.pair_offer(&device.id, &device.sign_key, msg).await,
                None => tracing::info!(
                    device = device.name,
                    "ignored a pairing offer: pairing over the internet is off"
                ),
            },
            _ => tracing::debug!(
                device = device.name,
                "ignored a sealed message of unknown type"
            ),
        }
    }

    /// Takes a bind challenge for the worker to confirm.
    fn challenge(&self, bind: &Value) {
        let c = bind
            .get("c")
            .and_then(Value::as_str)
            .and_then(|c| unb64(c).ok())
            .and_then(|c| <[u8; 32]>::try_from(c).ok());
        let t = bind.get("t").and_then(Value::as_u64);
        let (Some(c), Some(t)) = (c, t) else {
            tracing::debug!("ignored a malformed bind challenge");
            return;
        };
        tracing::info!("a bind challenge arrived");
        self.state().challenge = Some((c, t));
        self.0.wake.notify_one();
    }

    /// Opens a sealed message from a paired device (`f` names it). [`Opened::Unknown`] for
    /// an unknown, revoked or pairing device, whose message only the internet path's
    /// pairing may open. `None`, logged, for a seal or signature that doesn't check out.
    fn open(&self, from: &str, text: &str) -> Option<Opened> {
        let keys = self.0.keys.as_ref()?;
        let Ok(device_id) = decode_id(from) else {
            tracing::debug!("ignored a sealed push from a malformed sender");
            return None;
        };
        let (device, revoked) = {
            let e = self.engine();
            match e.active_device(from) {
                Some(d) => ((!self.0.pairing.is_staged(from)).then_some(d), false),
                None => (e.revoked_record(from), true),
            }
        };
        let Some(device) = device else {
            return Some(Opened::Unknown);
        };
        let key = parse_pub(&device.sign_key).ok()?;
        let sealed = unb64(text).ok()?;
        let plaintext = match sealed::open(
            Kind::Command,
            &keys.id,
            &device_id,
            &key,
            &keys.boxk.to_bytes(),
            &sealed,
        ) {
            Ok(p) => p,
            // From a removed device, it may be a `pair.offer` to pair again.
            Err(_) if revoked => return Some(Opened::Unknown),
            Err(_) => {
                tracing::warn!(device = device.name, "a sealed push didn't check out");
                return None;
            }
        };
        if revoked {
            return match serde_json::from_slice::<Value>(&plaintext) {
                Ok(msg) if msg.get("t").and_then(Value::as_str) == Some("pair.offer") => {
                    Some(Opened::Unknown)
                }
                // Only what was made for the revoked enrollment.
                Ok(msg) if msg.is_object() && enrollment_of(&msg) == Some(device.added_at) => {
                    Some(Opened::Revoked(device, msg))
                }
                _ => {
                    tracing::info!(
                        device = device.name,
                        "ignored a sealed push from a revoked device"
                    );
                    None
                }
            };
        }
        match serde_json::from_slice::<Value>(&plaintext) {
            // Made for this enrollment: one signed before the device was revoked, or before
            // it paired again with the same key, isn't taken. A `pair.offer` (pairing again)
            // has none yet.
            Ok(msg)
                if msg.is_object()
                    && msg.get("t").and_then(Value::as_str) != Some("pair.offer")
                    && enrollment_of(&msg) != Some(device.added_at) =>
            {
                tracing::warn!(
                    device = device.name,
                    "ignored a sealed push made for another enrollment of the device"
                );
                None
            }
            Ok(msg) if msg.is_object() => Some(Opened::Paired(device, msg)),
            _ => {
                tracing::warn!(device = device.name, "a sealed push held no message");
                None
            }
        }
    }

    /// Whether `device` is still the enrollment its push was opened with, and not one being
    /// paired anew.
    pub(crate) fn same_enrollment(&self, e: &Engine, device: &DeviceRec) -> bool {
        e.active_device(&device.id)
            .is_some_and(|d| d.added_at == device.added_at && d.sign_key == device.sign_key)
            && !self.0.pairing.is_staged(&device.id)
    }

    /// Runs a command from a sealed push through the device command path.
    async fn sealed_command(&self, device: &DeviceRec, msg: &Value) {
        let Some(command_id) = msg
            .get("command_id")
            .and_then(Value::as_str)
            .filter(|c| !c.is_empty() && c.chars().count() <= 64)
        else {
            tracing::warn!(
                device = device.name,
                "ignored a sealed command without a command id"
            );
            return;
        };
        let op = msg
            .get("op")
            .and_then(Value::as_str)
            .map(|o| crate::util::truncate_chars(o, 40))
            .unwrap_or_default();
        let received = now_ms();
        // The revision the command was written in: absent (or null) is 1, and anything but an
        // integer from 0 to 2^32 - 1 makes the command malformed, as in `hello`.
        let rev = match msg.get("rev") {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v
                .as_u64()
                .and_then(|r| u32::try_from(r).ok())
                .map(Some)
                .ok_or(()),
        };
        let fit = rev.map(|rev| {
            let revisions = denrei_proto::Revisions { rev, min_rev: None };
            denrei_proto::revision::fit(denrei_proto::Revisions::ours(), revisions)
        });
        let parsed = serde_json::from_value::<ClientMessage>(msg.clone());
        // An allow is checked against the files its request was shown for, outside the lock.
        let check = match &parsed {
            Ok(ClientMessage::Cmd(cmd)) if self.same_enrollment(&self.engine(), device) => {
                crate::control::base_check(&self.0.engine, cmd).await
            }
            _ => None,
        };
        let result = {
            let mut e = self.engine();
            // Revoked or paired anew meanwhile: nothing runs.
            if !self.same_enrollment(&e, device) {
                return;
            }
            match parsed {
                _ if fit.is_err() || op.is_empty() => {
                    let refusal = CommandResult::err(
                        command_id,
                        "bad_request",
                        Text::plain("malformed command"),
                    );
                    e.refuse_command(device, command_id, refusal)
                }
                // Of a revision this daemon doesn't speak: refused as a channel would be.
                _ if !matches!(fit, Ok(denrei_proto::Fit::Speaks(_))) => {
                    let (too_old, text) = if fit == Ok(denrei_proto::Fit::PeerTooOld) {
                        (crate::engine::TooOld::Device, Text::app_too_old())
                    } else {
                        (crate::engine::TooOld::Mac, Text::mac_too_old())
                    };
                    e.note_outdated(&device.id, too_old);
                    let refusal = CommandResult::err(command_id, denrei_proto::CODE_OUTDATED, text);
                    e.refuse_command(device, command_id, refusal)
                }
                Ok(ClientMessage::Cmd(mut cmd)) => {
                    cmd.id = None;
                    e.set_base_check(check);
                    e.sealed_command(device, &cmd, received)
                }
                // A newer app's command.
                _ if !denrei_proto::CommandOp::is_known(&op) => {
                    let refusal = CommandResult::err(
                        command_id,
                        denrei_proto::CODE_UNSUPPORTED,
                        Text::unknown_command(),
                    );
                    e.refuse_command(device, command_id, refusal)
                }
                _ => {
                    let refusal = match op.as_str() {
                        "prompt.send" | "approval.decide" | "turn.stop" | "liveactivity.token"
                        | "liveactivity.end" => CommandResult::err(
                            command_id,
                            "bad_request",
                            Text::plain("malformed command"),
                        ),
                        _ => CommandResult::err(
                            command_id,
                            "not_allowed",
                            Text::plain("this command can't be sent as a push"),
                        ),
                    };
                    e.refuse_command(device, command_id, refusal)
                }
            }
        };
        tracing::info!(
            device = device.name,
            op,
            ok = result.ok,
            code = result.code.as_deref().unwrap_or(""),
            "ran a command from a push"
        );
        // A Live Activity's address is acknowledged as a push too, also when the command
        // came again (docs/spec/05-protocol.md#live-activities).
        if op == "liveactivity.token"
            && result.ok
            && let Some(data) = &result.data
            && let (Some(activity), Some(generation)) = (
                data.get("activity").and_then(Value::as_str),
                data.get("gen").and_then(Value::as_u64),
            )
        {
            let slot = format!("{}{activity}", crate::engine::LIVE_SLOT);
            self.acknowledge(device, vec![(slot, generation)]).await;
        }
    }

    /// `unpaired` from a paired device, for its current enrollment: it is revoked, as at the
    /// Mac, and told so with `unpaired.ack`, at its `reply` (or the address it had).
    async fn unpaired(&self, device: &DeviceRec, msg: &Value) {
        let revoked = {
            let mut e = self.engine();
            if !self.same_enrollment(&e, device) {
                return;
            }
            e.unpaired_by_device(&device.id, device.added_at, true)
        };
        match revoked {
            Ok((_, held)) => {
                let to = self.valid_reply(device, msg).or(held);
                self.ack_unpaired(device, to).await;
            }
            Err(e) => {
                tracing::warn!(device = device.name, error = %format!("{e:#}"), "cannot unpair a device")
            }
        }
    }

    /// A sealed message from a device whose latest enrollment was revoked, made for that
    /// enrollment: its `unpaired` is acknowledged again (an earlier answer may have been
    /// lost), its `unpaired.ack` ends the pushes telling it, and anything else (an offer to
    /// connect) has the notice pushed again soon: a minute after the last try at the earliest.
    async fn of_revoked(&self, device: &DeviceRec, msg: &Value) {
        let t = msg.get("t").and_then(Value::as_str).unwrap_or_default();
        if !self.fresh_signal(&device.name, msg) {
            return;
        }
        match t {
            "unpaired" => {
                let to = self.valid_reply(device, msg);
                self.ack_unpaired(device, to).await;
            }
            "unpaired.ack" => {
                if self
                    .engine()
                    .drop_unpair_notice(&device.id, device.added_at)
                {
                    tracing::info!(
                        device = device.name,
                        "a revoked device acknowledged its removal"
                    );
                }
            }
            _ => {
                let now = self.now();
                let due = {
                    let mut e = self.engine();
                    let found = e
                        .unpair_notices()
                        .into_iter()
                        .find(|n| n.device_id == device.id && n.enrollment == device.added_at);
                    match found {
                        Some(mut n) => {
                            // At most once a minute: a minute after the last try at the
                            // earliest.
                            let due = if n.last_at == 0 {
                                now
                            } else {
                                (n.last_at + RESEND_FIRST).max(now)
                            };
                            if n.next_at > due {
                                n.next_at = due;
                                e.unpair_notice_tried(&n);
                                true
                            } else {
                                false
                            }
                        }
                        None => false,
                    }
                };
                if due {
                    self.0.wake.notify_one();
                }
            }
        }
    }

    /// The `reply` of a device's `unpaired`, if it is one of its app addresses for this host.
    fn valid_reply(&self, device: &DeviceRec, msg: &Value) -> Option<Signed> {
        let reply: Signed = serde_json::from_value(msg.get("reply")?.clone()).ok()?;
        let a = Address::open(&reply).ok()?;
        let keys = self.0.keys.as_ref()?;
        (a.body.v == 1
            && a.binding.v == 1
            && a.binding.owner == b64(&device.sign_key)
            && a.body.sender == b64(&keys.public())
            && a.valid_at(self.now())
            && a.binding.app == "ios"
            && a.body.purpose == Purpose::Peer)
            .then_some(reply)
    }

    /// Tells a device that its enrollment is removed, at `to`.
    async fn ack_unpaired(&self, device: &DeviceRec, to: Option<Signed>) {
        let Some(address) = to else {
            tracing::info!(
                device = device.name,
                "cannot acknowledge an unpairing: no address for the device"
            );
            return;
        };
        let now = self.now();
        let to = Recipient {
            id: device.id.clone(),
            name: device.name.clone(),
            box_key: device.box_key.clone(),
            address,
            slot: "ios".into(),
            paired: false,
        };
        let ack = json!({
            "t": "unpaired.ack", "id": random_id(), "expires": now + PUSH_EXPIRES_IN,
            "enrollment": device.added_at,
        });
        let sent = match self.prepare(&to, &ack, false, now + PUSH_EXPIRES_IN) {
            Ok(p) => self.post(&to, p).await,
            Err(e) => Err(e),
        };
        if let Err(e) = sent {
            tracing::info!(device = device.name, error = ?e, "cannot acknowledge an unpairing by push");
        }
    }

    /// Whether a signaling message is new and not expired; remembers its id. `device` names
    /// the sender in logs.
    pub(crate) fn fresh_signal(&self, device: &str, msg: &Value) -> bool {
        let id = msg
            .get("id")
            .and_then(Value::as_str)
            .and_then(|s| unb64(s).ok())
            .and_then(|b| <[u8; 16]>::try_from(b).ok());
        let expires = msg.get("expires").and_then(Value::as_u64);
        let (Some(id), Some(expires)) = (id, expires) else {
            tracing::warn!(device, "ignored a signaling message without id or expiry");
            return false;
        };
        let now = self.now();
        if expires <= now {
            tracing::info!(device, "ignored an expired signaling message");
            return false;
        }
        if expires > now + SIGNAL_WINDOW + CLOCK_SKEW {
            tracing::warn!(device, "ignored a signaling message that expires too late");
            return false;
        }
        // Kept in the database, so a restart doesn't forget them.
        let until = expires.max(now + SIGNAL_WINDOW);
        match self.engine().take_signal_id(&id, until, now, MAX_SEEN) {
            Some(true) => true,
            Some(false) => {
                tracing::info!(device, "ignored a replayed signaling message");
                false
            }
            None => {
                tracing::warn!("too many signaling messages kept; ignored one");
                false
            }
        }
    }

    /// `push.addresses` and `address.ack` from a sealed push.
    async fn signal(&self, device: &DeviceRec, t: &str, msg: &Value) {
        let now = self.now();
        if t == "address.ack" {
            let slot = msg.get("slot").and_then(Value::as_str).unwrap_or_default();
            let Some(generation) = msg.get("gen").and_then(Value::as_u64) else {
                return;
            };
            let mut e = self.engine();
            if !self.same_enrollment(&e, device) {
                return;
            }
            if let Err(err) = e.host_address_acked(&device.id, slot, generation) {
                tracing::debug!(device = device.name, error = %err, "ignored an acknowledgement");
            }
            return;
        }
        let Some(addresses) = msg.get("addresses").and_then(Value::as_object) else {
            return;
        };
        let addresses: BTreeMap<String, Value> = addresses
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let acks = {
            let mut e = self.engine();
            if !self.same_enrollment(&e, device) {
                return;
            }
            e.accept_device_addresses(&device.id, &addresses, now)
        };
        self.acknowledge(device, acks).await;
    }

    /// Takes a device's app address from an offer's `reply`, as from `push.addresses`.
    /// Returns the acknowledgements due.
    pub(crate) fn take_reply(
        &self,
        e: &mut Engine,
        device: &DeviceRec,
        reply: &Value,
    ) -> Vec<(String, u64)> {
        if !self.same_enrollment(e, device) {
            return Vec::new();
        }
        let addresses = BTreeMap::from([("ios".to_owned(), reply.clone())]);
        e.accept_device_addresses(&device.id, &addresses, self.now())
    }

    /// Acknowledges addresses received as a push, one `address.ack` per slot.
    pub(crate) async fn acknowledge(&self, device: &DeviceRec, acks: Vec<(String, u64)>) {
        let now = self.now();
        for (slot, generation) in acks {
            let ack = json!({
                "t": "address.ack", "id": random_id(), "expires": now + PUSH_EXPIRES_IN,
                "slot": slot, "gen": generation,
            });
            match self.send_to_device(device, &ack).await {
                Ok(()) => {}
                Err(SendFailure::RateLimited(_)) => {
                    tracing::info!(
                        device = device.name,
                        "acknowledgements wait for the rate limit"
                    );
                    break;
                }
                Err(e) => {
                    tracing::info!(device = device.name, error = ?e, "cannot acknowledge an address by push");
                }
            }
        }
    }
}

/// The enrollment a sealed message from a paired device names
/// (docs/spec/06-security.md#sealed-messages).
fn enrollment_of(msg: &Value) -> Option<i64> {
    msg.get("enrollment").and_then(Value::as_i64)
}
