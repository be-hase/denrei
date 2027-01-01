//! The relay (docs/spec/04-transport.md#relay).
//!
//! The daemon keeps a WebSocket open to its host's object at the gateway ([`socket`]).
//! Devices reach it through that object: each relay request carries a sealed message from
//! a device, and gets the daemon's sealed reply, or none. Paired devices send offers for the
//! internet path, sealed commands and their own unpairing; a device pairing over the internet
//! path sends its `pair.offer`. Offers go to [`crate::internet`], which answers them.
//!
//! Everything in a request is untrusted until its seal and signature check out, and is
//! handled without panicking whatever it holds.

pub mod socket;
#[cfg(test)]
pub(crate) mod tests;

use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};

use denrei_proto::Text;
use denrei_proto::ids::{Id, b64, encode_id, parse_pub, unb64};
use denrei_proto::relay::{GRANT_LIFETIME, Purpose, issue_grant, read_relay_message};
use denrei_proto::rng::OsRng;
use denrei_proto::sealed::{self, Kind};
use denrei_proto::signed::Signed;
use denrei_proto::{ClientMessage, CommandResult, ServerMessage};
use rand_core::Rng;
use serde::Serialize;
use serde_json::{Value, json};

use crate::control::SharedEngine;
use crate::engine::Engine;
use crate::keys::HostKeys;
use crate::pairing::Pairing;
use crate::store::DeviceRec;
use crate::util::{now_ms, now_secs};

/// Signaling message ids are remembered this long; messages expire at most this far ahead.
const SIGNAL_WINDOW: u64 = 600;
/// Allowed difference between the device's clock and the Mac's.
const CLOCK_SKEW: u64 = 60;
/// Most signaling ids remembered at once.
const MAX_SEEN: usize = 4096;
/// Expiry of the messages the host sends, from now.
pub(crate) const REPLY_EXPIRES_IN: u64 = 480;
/// The longest reply, as base64url text: it goes back to the device in the gateway's answer.
pub const MAX_REPLY: usize = 8 * 1024;

/// Seconds since the Unix epoch; replaceable in tests.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

/// What the Mac app's menu and `denrei doctor` show about the relay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum RelayStatus {
    /// No gateway is set: devices reach this Mac on the local network only.
    Off { reason: String },
    /// Connecting, or waiting to connect again; `reason` says why the last try ended.
    Connecting {
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// The gateway took the host's proof at Unix time `since`.
    Connected { since: u64 },
}

impl std::fmt::Display for RelayStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Off { reason } => write!(f, "off ({reason})"),
            Self::Connecting { reason: None } => f.write_str("connecting"),
            Self::Connecting { reason: Some(r) } => write!(f, "connecting (last try: {r})"),
            Self::Connected { .. } => f.write_str("connected"),
        }
    }
}

/// A sealed message, opened as far as its sender allows.
enum Opened {
    /// From a paired device, checked against its key.
    Paired(DeviceRec, Value),
    /// From a device whose latest enrollment was revoked, checked against that record's key
    /// and made for that enrollment: only what concerns its removal is taken.
    Revoked(DeviceRec, Value),
}

/// The relay service: it opens what devices send through the relay, and seals the replies.
#[derive(Clone)]
pub struct RelayService(Arc<Inner>);

struct Inner {
    engine: SharedEngine,
    keys: Arc<HostKeys>,
    pairing: Pairing,
    clock: Clock,
    status: Mutex<RelayStatus>,
    /// The internet path, which takes the offers.
    internet: OnceLock<Weak<crate::internet::Inner>>,
}

pub(crate) fn random_id() -> String {
    let mut id = [0u8; 16];
    OsRng.fill_bytes(&mut id);
    b64(&id)
}

/// Issues a paired device's grant, from now (docs/spec/04-transport.md#relay).
pub fn device_grant(keys: &HostKeys, device: &DeviceRec, now: u64) -> Option<Signed> {
    let key = parse_pub(&device.sign_key).ok()?;
    issue_grant(&keys.sign, &key, Purpose::Peer, now + GRANT_LIFETIME).ok()
}

/// Whether `device` is still the enrollment its message was opened with, and not one being
/// paired anew.
pub(crate) fn same_enrollment(e: &Engine, pairing: &Pairing, device: &DeviceRec) -> bool {
    e.active_device(&device.id)
        .is_some_and(|d| d.added_at == device.added_at && d.sign_key == device.sign_key)
        && !pairing.is_staged(&device.id)
}

impl RelayService {
    pub fn new(engine: SharedEngine, keys: Arc<HostKeys>, pairing: Pairing) -> Self {
        Self::with_clock(engine, keys, pairing, Arc::new(now_secs))
    }

    pub fn with_clock(
        engine: SharedEngine,
        keys: Arc<HostKeys>,
        pairing: Pairing,
        clock: Clock,
    ) -> Self {
        Self(Arc::new(Inner {
            engine,
            keys,
            pairing,
            clock,
            status: Mutex::new(RelayStatus::Connecting { reason: None }),
            internet: OnceLock::new(),
        }))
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

    pub(crate) fn keys(&self) -> &HostKeys {
        &self.0.keys
    }

    pub fn status(&self) -> RelayStatus {
        self.0
            .status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub(crate) fn set_status(&self, status: RelayStatus) {
        *self.0.status.lock().unwrap_or_else(|e| e.into_inner()) = status;
    }

    pub(crate) fn same_enrollment(&self, e: &Engine, device: &DeviceRec) -> bool {
        same_enrollment(e, &self.0.pairing, device)
    }

    /// The grant of a pairing link for `ticket`, valid while the ticket is: its sender is the
    /// ticket's relay key (docs/spec/06-security.md#pairing).
    pub fn pairing_grant(&self, ticket: &[u8; 32], ttl: std::time::Duration) -> Option<Signed> {
        let key = denrei_proto::relay::pair_relay_key(ticket);
        issue_grant(
            &self.0.keys.sign,
            key.verifying_key(),
            Purpose::Pair,
            self.now() + ttl.as_secs(),
        )
        .ok()
    }

    // ------------------------------------------------------------ requests

    /// Handles one relayed message: `purpose` and `sender` are what the gateway checked the
    /// grant for, `message` the device id and its sealed message. Returns the sealed reply,
    /// base64url, if there is one.
    pub async fn handle(&self, purpose: &str, sender: &str, message: &str) -> Option<String> {
        let Ok(sender) = unb64(sender) else {
            tracing::debug!("ignored a relayed message from a malformed sender");
            return None;
        };
        let Ok((device_id, sealed)) = read_relay_message(message) else {
            tracing::debug!("ignored a malformed relayed message");
            return None;
        };
        match purpose {
            "peer" => self.peer_message(&device_id, &sender, &sealed).await,
            "pair" => {
                let internet = self.internet().filter(|i| i.pairs_over_internet());
                let Some(i) = internet else {
                    tracing::info!("ignored a pairing offer: pairing over the internet is off");
                    return None;
                };
                let (reply, box_key) = i.relayed_pair_offer(&device_id, &sender, &sealed).await?;
                self.seal_for(&device_id, &box_key, &reply)
            }
            _ => {
                tracing::debug!("ignored a relayed message of another purpose");
                None
            }
        }
    }

    /// A message under a paired device's grant: from that device, or from its revoked
    /// enrollment.
    async fn peer_message(&self, device_id: &Id, sender: &[u8], sealed: &[u8]) -> Option<String> {
        let from = encode_id(device_id);
        let (device, msg, revoked) = match self.open(&from, device_id, sealed)? {
            Opened::Paired(d, m) => (d, m, false),
            Opened::Revoked(d, m) => (d, m, true),
        };
        // The grant is the device's own: another device's grant doesn't carry its messages.
        if device.sign_key != sender {
            tracing::warn!(
                device = device.name,
                "ignored a relayed message under another key's grant"
            );
            return None;
        }
        let reply = if revoked {
            self.of_revoked(&device, &msg)?
        } else {
            let t = msg.get("t").and_then(Value::as_str).unwrap_or_default();
            match t {
                "cmd" => {
                    let result = self.sealed_command(&device, &msg).await?;
                    serde_json::to_value(ServerMessage::Result(result)).ok()?
                }
                "unpaired" => {
                    if !self.fresh_signal(&device.name, &msg) {
                        return None;
                    }
                    self.unpaired(&device)?
                }
                "rtc.offer" => {
                    let Some(i) = self.internet() else {
                        tracing::info!(
                            device = device.name,
                            "ignored an offer: the internet path is not running"
                        );
                        return None;
                    };
                    if !self.fresh_signal(&device.name, &msg) {
                        return None;
                    }
                    i.rtc_offer(device.clone(), msg).await?
                }
                _ => {
                    tracing::debug!(
                        device = device.name,
                        "ignored a relayed message of another type"
                    );
                    return None;
                }
            }
        };
        // Revoked or paired anew meanwhile: nothing but what tells it so goes back.
        let tells_removal = matches!(
            reply.get("t").and_then(Value::as_str),
            Some("unpaired" | "unpaired.ack")
        );
        if !tells_removal && !self.same_enrollment(&self.engine(), &device) {
            return None;
        }
        self.seal_for(device_id, &device.box_key, &reply)
    }

    /// Seals a reply for a device, if it fits.
    pub(crate) fn seal_for(&self, device_id: &Id, box_key: &[u8], msg: &Value) -> Option<String> {
        let keys = &self.0.keys;
        let plaintext = serde_json::to_vec(msg).ok()?;
        if reply_len(plaintext.len()) > MAX_REPLY {
            tracing::info!("a reply doesn't fit; none went back");
            return None;
        }
        let sealed = sealed::seal(
            Kind::Push,
            &keys.id,
            device_id,
            &keys.sign,
            box_key,
            &plaintext,
            &mut OsRng,
        )
        .ok()?;
        Some(b64(&sealed))
    }

    /// Opens a sealed message from a device (`from` names it). `None`, logged, for an
    /// unknown sender, a staged device, or a seal or signature that doesn't check out.
    fn open(&self, from: &str, device_id: &Id, sealed: &[u8]) -> Option<Opened> {
        let keys = &self.0.keys;
        let (device, revoked) = {
            let e = self.engine();
            match e.active_device(from) {
                Some(d) => ((!self.0.pairing.is_staged(from)).then_some(d), false),
                None => (e.revoked_record(from), true),
            }
        };
        let Some(device) = device else {
            tracing::info!("ignored a relayed message from a device that isn't paired");
            return None;
        };
        let key = parse_pub(&device.sign_key).ok()?;
        let Ok(plaintext) = sealed::open(
            Kind::Command,
            &keys.id,
            device_id,
            &key,
            &keys.boxk.to_bytes(),
            sealed,
        ) else {
            tracing::warn!(device = device.name, "a relayed message didn't check out");
            return None;
        };
        let msg = serde_json::from_slice::<Value>(&plaintext)
            .ok()
            .filter(Value::is_object);
        let Some(msg) = msg else {
            tracing::warn!(device = device.name, "a relayed message held no message");
            return None;
        };
        // Made for this enrollment: one signed before the device was revoked, or before it
        // paired again with the same key, isn't taken.
        if enrollment_of(&msg) != Some(device.added_at) {
            tracing::warn!(
                device = device.name,
                "ignored a relayed message made for another enrollment of the device"
            );
            return None;
        }
        Some(if revoked {
            Opened::Revoked(device, msg)
        } else {
            Opened::Paired(device, msg)
        })
    }

    /// Runs a sealed command through the device command path. Its result goes back, and is
    /// kept for the device's next channel too.
    async fn sealed_command(&self, device: &DeviceRec, msg: &Value) -> Option<CommandResult> {
        let Some(command_id) = msg
            .get("command_id")
            .and_then(Value::as_str)
            .filter(|c| !c.is_empty() && c.chars().count() <= 64)
        else {
            tracing::warn!(
                device = device.name,
                "ignored a sealed command without a command id"
            );
            return None;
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
                // Only for a command of a revision this daemon speaks.
                if matches!(fit, Ok(denrei_proto::Fit::Speaks(_))) {
                    let sender = (device.name.as_str(), Some(device.id.as_str()));
                    crate::control::command_reads(&self.0.engine, cmd, received, None, sender)
                        .await;
                }
                crate::control::base_check(&self.0.engine, cmd).await
            }
            _ => None,
        };
        let result = {
            let mut e = self.engine();
            // Revoked or paired anew meanwhile: nothing runs.
            if !self.same_enrollment(&e, device) {
                return None;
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
                        "prompt.send" | "approval.decide" | "turn.stop" => CommandResult::err(
                            command_id,
                            "bad_request",
                            Text::plain("malformed command"),
                        ),
                        _ => CommandResult::err(
                            command_id,
                            "not_allowed",
                            Text::plain("this command can't be sent through the relay"),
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
            "ran a command from the relay"
        );
        Some(result)
    }

    /// `unpaired` from a paired device, for its current enrollment: it is revoked, as at the
    /// Mac, and told so with `unpaired.ack`.
    fn unpaired(&self, device: &DeviceRec) -> Option<Value> {
        let revoked = {
            let mut e = self.engine();
            if !self.same_enrollment(&e, device) {
                return None;
            }
            e.unpaired_by_device(&device.id, device.added_at, true)
        };
        match revoked {
            Ok(()) => Some(self.unpaired_ack(device)),
            Err(e) => {
                tracing::warn!(device = device.name, error = %format!("{e:#}"), "cannot unpair a device");
                None
            }
        }
    }

    fn unpaired_ack(&self, device: &DeviceRec) -> Value {
        json!({
            "t": "unpaired.ack", "id": random_id(), "expires": self.now() + REPLY_EXPIRES_IN,
            "enrollment": device.added_at,
        })
    }

    /// A sealed message from a device whose latest enrollment was revoked, made for that
    /// enrollment: its `unpaired` is acknowledged again (an earlier answer may have been
    /// lost), its `unpaired.ack` ends the exchange, and anything else (an offer, a command)
    /// is answered with `unpaired`, which tells the device it was removed at the Mac.
    fn of_revoked(&self, device: &DeviceRec, msg: &Value) -> Option<Value> {
        let t = msg.get("t").and_then(Value::as_str).unwrap_or_default();
        match t {
            "unpaired" if self.fresh_signal(&device.name, msg) => Some(self.unpaired_ack(device)),
            "unpaired" | "unpaired.ack" => None,
            _ => {
                tracing::info!(device = device.name, "told a revoked device of its removal");
                Some(json!({
                    "t": "unpaired", "id": random_id(), "expires": self.now() + REPLY_EXPIRES_IN,
                    "enrollment": device.added_at,
                }))
            }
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
}

/// Checks a gateway URL: `https`, or `http` to this machine only (for tests and local
/// development), without credentials, query or fragment. Returns it without a trailing `/`.
pub fn check_url(raw: &str) -> anyhow::Result<String> {
    let url = url::Url::parse(raw.trim()).map_err(|_| anyhow::anyhow!("not a URL"))?;
    let loopback = matches!(
        url.host(),
        Some(url::Host::Ipv4(a)) if a.is_loopback()
    ) || matches!(url.host(), Some(url::Host::Ipv6(a)) if a.is_loopback())
        || url.host_str() == Some("localhost");
    let scheme_ok = url.scheme() == "https" || (url.scheme() == "http" && loopback);
    anyhow::ensure!(
        scheme_ok
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "the gateway URL must be https, without credentials, query or fragment"
    );
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

/// Checks a gateway URL the Mac app gives: as [`check_url`], and also `https` to a public
/// host name. No IP address, no `localhost`, no single-label or local name (`.local`,
/// `.localhost`, `.internal`, `.home.arpa`, `.lan`). Other gateways, a local one for
/// development among them, come only from `relay.gateway` in the config.
pub fn check_public_url(raw: &str) -> anyhow::Result<String> {
    let checked = check_url(raw)?;
    let url = url::Url::parse(&checked).map_err(|_| anyhow::anyhow!("not a URL"))?;
    let public = match url.host() {
        Some(url::Host::Domain(d)) => {
            let d = d.trim_end_matches('.').to_ascii_lowercase();
            const LOCAL: &[&str] = &["localhost", "local", "internal", "home.arpa", "lan"];
            d.contains('.')
                && !LOCAL
                    .iter()
                    .any(|l| d == *l || d.ends_with(&format!(".{l}")))
        }
        _ => false,
    };
    anyhow::ensure!(
        url.scheme() == "https" && public,
        "the Mac app's gateway must be https to a public host name; set relay.gateway in the \
         config for another one"
    );
    Ok(checked)
}

/// The length of a reply as base64url text, for a plaintext of `len` bytes: the HPKE
/// encapsulated key, the length, the signature and the tag around it.
pub(crate) fn reply_len(len: usize) -> usize {
    ((65 + 4 + len + 64 + 16) * 4).div_ceil(3)
}

/// The enrollment a sealed message from a paired device names
/// (docs/spec/06-security.md#sealed-messages).
fn enrollment_of(msg: &Value) -> Option<i64> {
    msg.get("enrollment").and_then(Value::as_i64)
}
