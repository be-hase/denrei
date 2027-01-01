//! Pairing a new device (docs/spec/06-security.md#pairing).
//!
//! `denrei pair` opens a slot with a fresh ticket. A pairing connection runs the pairing
//! handshake with the ticket; the first one that proves knowledge of it claims the slot.
//! The daemon checks the device's proof of possession and asks the user at the Mac and on
//! the device to compare the fingerprint words. A device is added only once both have
//! confirmed, in either order.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use denrei_proto::Text;
use denrei_proto::rng::OsRng;
use denrei_proto::signed::Signed;
use rand_core::Rng;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};

/// How long a ticket stays valid for a device to start pairing with it.
pub const TICKET_TTL: Duration = Duration::from_secs(300);
/// How long both confirmations may take once a device's request checked out, whatever is
/// left of the ticket: neither side gives up while the other is still comparing the words.
pub const DECISION_TIMEOUT: Duration = Duration::from_secs(300);

/// What the waiting `denrei pair` learns.
pub enum PairEvent {
    /// A device completed the handshake: the Mac's answer goes through `reply`, `Some(true)`
    /// to confirm and `Some(false)` to cancel. A confirmation can still be taken back by a
    /// cancel while the device hasn't confirmed.
    Candidate {
        name: String,
        model: String,
        words: [String; 6],
        reply: watch::Sender<Option<bool>>,
    },
    /// The pairing ended.
    Done { ok: bool, message: Text },
}

pub struct PairSlot {
    pub ticket: [u8; 32],
    pub expires: Instant,
    claimed: bool,
    /// The internet attempt a `pair.offer` reserved the ticket for.
    reservation: Option<Reservation>,
    /// `denrei pair` went away while a device was pairing: the device isn't added.
    cancelled: bool,
    pub events: mpsc::Sender<PairEvent>,
}

/// A ticket reserved by a `pair.offer` (docs/spec/05-protocol.md#signaling-messages): only
/// a valid `m3` on that attempt's data channel, or a local pairing that proves the ticket
/// first, uses the ticket up.
struct Reservation {
    attempt: [u8; 16],
    sign_key: Vec<u8>,
    /// Closes the reserved attempt when the ticket goes another way.
    closer: Option<Box<dyn FnOnce() + Send>>,
}

impl Reservation {
    fn is(&self, attempt: [u8; 16], sign_key: &[u8]) -> bool {
        self.attempt == attempt && self.sign_key == sign_key
    }
}

/// What [`Pairing::reserve`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reserved {
    /// The ticket is now reserved for the attempt.
    New,
    /// It already was, for the same attempt and key: a repeated offer.
    Again,
}

/// At most one pairing at a time.
#[derive(Clone, Default)]
pub struct Pairing(
    Arc<Mutex<Option<PairSlot>>>,
    Arc<tokio::sync::Mutex<()>>,
    Arc<tokio::sync::Notify>,
    /// The device whose enrollment is being answered: stored, but not yet usable.
    Arc<Mutex<Option<String>>>,
);

/// Marks a device as being enrolled until dropped.
pub struct Staged(Arc<Mutex<Option<String>>>);

impl Drop for Staged {
    fn drop(&mut self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

impl Pairing {
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<PairSlot>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Wakes the one task that announces the open ticket when the slot changed.
    fn changed(&self) {
        self.2.notify_one();
    }

    /// Marks `device` as being enrolled, until the guard is dropped. Enrollments run one at a
    /// time (see [`Self::enrolling`]).
    pub fn stage(&self, device: &str) -> Staged {
        *self.3.lock().unwrap_or_else(|e| e.into_inner()) = Some(device.to_owned());
        Staged(self.3.clone())
    }

    /// Whether `device` is being enrolled.
    pub fn is_staged(&self, device: &str) -> bool {
        self.3.lock().unwrap_or_else(|e| e.into_inner()).as_deref() == Some(device)
    }

    /// Resolves after the slot changed (opened, claimed or ended) since the last call.
    pub async fn wait_changed(&self) {
        self.2.notified().await;
    }

    /// Opens a new ticket, replacing any earlier one. Returns the ticket and the event stream.
    pub fn open(&self) -> ([u8; 32], mpsc::Receiver<PairEvent>) {
        let mut ticket = [0u8; 32];
        OsRng.fill_bytes(&mut ticket);
        let (tx, rx) = mpsc::channel(4);
        let mut slot = self.lock();
        let mut old = slot.replace(PairSlot {
            ticket,
            expires: Instant::now() + TICKET_TTL,
            claimed: false,
            reservation: None,
            cancelled: false,
            events: tx,
        });
        drop(slot);
        self.changed();
        // An attempt reserved for the replaced ticket can't use it any more.
        if let Some(closer) = old
            .as_mut()
            .and_then(|o| o.reservation.as_mut())
            .and_then(|r| r.closer.take())
        {
            closer();
        }
        if let Some(old) = old {
            let _ = old.events.try_send(PairEvent::Done {
                ok: false,
                message: Text::new_pairing(),
            });
        }
        (ticket, rx)
    }

    /// Claims the slot for a local connection that proved knowledge of `ticket`, once: a
    /// second device gets nothing, and neither does a connection made with a replaced ticket.
    /// A local pairing that proves the ticket first wins over a reservation: the reserved
    /// attempt is closed.
    pub fn claim(&self, ticket: &[u8; 32]) -> Option<mpsc::Sender<PairEvent>> {
        let mut slot = self.lock();
        let s = slot.as_mut()?;
        if s.claimed || Instant::now() > s.expires || s.events.is_closed() || &s.ticket != ticket {
            return None;
        }
        s.claimed = true;
        let closer = s.reservation.take().and_then(|mut r| r.closer.take());
        let events = s.events.clone();
        drop(slot);
        self.changed();
        if let Some(close) = closer {
            close();
        }
        Some(events)
    }

    /// Reserves the open ticket for an internet attempt, after its `pair.offer` checked out.
    /// The live ticket has at most one reservation, for one `(attempt, sign_key)`: the same
    /// pair again is [`Reserved::Again`]; anything else is refused.
    pub fn reserve(
        &self,
        ticket: &[u8; 32],
        attempt: [u8; 16],
        sign_key: &[u8],
    ) -> Result<Reserved, &'static str> {
        let mut slot = self.lock();
        let Some(s) = slot.as_mut() else {
            return Err("no pairing is open");
        };
        if &s.ticket != ticket {
            return Err("not the open ticket");
        }
        if s.claimed || Instant::now() > s.expires || s.events.is_closed() {
            return Err("the ticket is used up or expired");
        }
        match &s.reservation {
            Some(r) if r.is(attempt, sign_key) => Ok(Reserved::Again),
            Some(_) => Err("the ticket is reserved for another attempt"),
            None => {
                s.reservation = Some(Reservation {
                    attempt,
                    sign_key: sign_key.to_vec(),
                    closer: None,
                });
                Ok(Reserved::New)
            }
        }
    }

    /// Sets what closes the reserved attempt, once it exists. If the reservation is gone
    /// meanwhile, `closer` runs at once.
    pub fn set_reservation_closer(
        &self,
        ticket: &[u8; 32],
        attempt: [u8; 16],
        sign_key: &[u8],
        closer: Box<dyn FnOnce() + Send>,
    ) {
        let mut slot = self.lock();
        match slot
            .as_mut()
            .filter(|s| &s.ticket == ticket && !s.claimed)
            .and_then(|s| s.reservation.as_mut())
            .filter(|r| r.is(attempt, sign_key))
        {
            Some(r) => r.closer = Some(closer),
            None => {
                drop(slot);
                closer();
            }
        }
    }

    /// Releases the reservation of `ticket` for `(attempt, sign_key)`, which closed before
    /// its `m3` or whose answer couldn't be sent: the ticket is open again. Concerns only
    /// that ticket and attempt. Returns whether it released anything.
    pub fn release(&self, ticket: &[u8; 32], attempt: [u8; 16], sign_key: &[u8]) -> bool {
        let mut slot = self.lock();
        match slot.as_mut() {
            Some(s)
                if &s.ticket == ticket
                    && !s.claimed
                    && s.reservation
                        .as_ref()
                        .is_some_and(|r| r.is(attempt, sign_key)) =>
            {
                s.reservation = None;
                drop(slot);
                self.changed();
                true
            }
            _ => false,
        }
    }

    /// Claims the slot for the reserved `(attempt, sign_key)`, whose `m3` proved the ticket.
    pub fn claim_reserved(
        &self,
        ticket: &[u8; 32],
        attempt: [u8; 16],
        sign_key: &[u8],
    ) -> Option<mpsc::Sender<PairEvent>> {
        let mut slot = self.lock();
        let s = slot.as_mut()?;
        if s.claimed
            || Instant::now() > s.expires
            || s.events.is_closed()
            || &s.ticket != ticket
            || s.reservation
                .as_ref()
                .is_none_or(|r| !r.is(attempt, sign_key))
        {
            return None;
        }
        s.claimed = true;
        // It is this attempt's now: nothing closes it on the ticket's behalf.
        if let Some(r) = s.reservation.as_mut() {
            r.closer = None;
        }
        let events = s.events.clone();
        drop(slot);
        self.changed();
        Some(events)
    }

    /// Whether `ticket` is live, unclaimed and reserved for `(attempt, sign_key)`.
    pub fn holds(&self, ticket: &[u8; 32], attempt: [u8; 16], sign_key: &[u8]) -> bool {
        self.lock().as_ref().is_some_and(|s| {
            &s.ticket == ticket
                && !s.claimed
                && Instant::now() <= s.expires
                && !s.events.is_closed()
                && s.reservation
                    .as_ref()
                    .is_some_and(|r| r.is(attempt, sign_key))
        })
    }

    /// The attempt and key the open ticket is reserved for, if any.
    pub fn reservation(&self, ticket: &[u8; 32]) -> Option<([u8; 16], Vec<u8>)> {
        self.lock()
            .as_ref()
            .filter(|s| &s.ticket == ticket)
            .and_then(|s| s.reservation.as_ref())
            .map(|r| (r.attempt, r.sign_key.clone()))
    }

    /// The ticket of the current slot, claimed or expired as it may be, while `denrei pair`
    /// waits: what a `pair.offer`'s proof is checked against.
    pub fn current_ticket(&self) -> Option<[u8; 32]> {
        self.lock()
            .as_ref()
            .filter(|s| !s.events.is_closed())
            .map(|s| s.ticket)
    }

    /// The open, unclaimed ticket and its remaining lifetime.
    pub fn open_ticket(&self) -> Option<([u8; 32], Duration)> {
        let slot = self.lock();
        let s = slot.as_ref()?;
        if s.claimed || s.events.is_closed() {
            return None;
        }
        let left = s.expires.checked_duration_since(Instant::now())?;
        Some((s.ticket, left))
    }

    /// Whether a pairing is open: a ticket waiting for a device, or a device pairing with it.
    pub fn is_open(&self) -> bool {
        self.lock()
            .as_ref()
            .is_some_and(|s| !s.events.is_closed() && (s.claimed || Instant::now() <= s.expires))
    }

    /// Ends the slot if it still belongs to `ticket`. Returns whether it did. An attempt still
    /// holding a reservation of it is closed.
    pub fn close(&self, ticket: &[u8; 32]) -> bool {
        let mut slot = self.lock();
        if slot.as_ref().is_some_and(|s| &s.ticket == ticket) {
            let closer = slot
                .take()
                .and_then(|s| s.reservation)
                .and_then(|mut r| r.closer.take());
            drop(slot);
            self.changed();
            if let Some(close) = closer {
                close();
            }
            return true;
        }
        false
    }

    /// When `ticket` expires, while it is the open slot.
    pub fn expiry(&self, ticket: &[u8; 32]) -> Option<Instant> {
        self.lock()
            .as_ref()
            .filter(|s| &s.ticket == ticket)
            .map(|s| s.expires)
    }

    /// Whether a device has claimed `ticket` and is still pairing with it.
    pub fn is_claimed(&self, ticket: &[u8; 32]) -> bool {
        self.lock()
            .as_ref()
            .is_some_and(|s| &s.ticket == ticket && s.claimed)
    }

    /// `denrei pair` stopped waiting. An unclaimed ticket ends here: returns true. A claimed one
    /// is marked cancelled; its pairing task answers the device and closes it.
    pub fn cancel(&self, ticket: &[u8; 32]) -> bool {
        let mut slot = self.lock();
        match slot.as_mut() {
            Some(s) if &s.ticket == ticket && s.claimed => {
                s.cancelled = true;
                false
            }
            Some(s) if &s.ticket == ticket => {
                let closer = slot
                    .take()
                    .and_then(|s| s.reservation)
                    .and_then(|mut r| r.closer.take());
                drop(slot);
                self.changed();
                if let Some(close) = closer {
                    close();
                }
                true
            }
            _ => false,
        }
    }

    /// Held from adding a device until it is confirmed or taken back, so two attempts never
    /// overlap (a replaced ticket's task may still be finishing).
    pub async fn enrolling(&self) -> tokio::sync::OwnedMutexGuard<()> {
        self.1.clone().lock_owned().await
    }

    /// Runs `add` while `ticket` is still the open, uncancelled pairing: a newer `denrei pair`
    /// can't replace it meanwhile.
    pub fn enroll<R>(
        &self,
        ticket: &[u8; 32],
        add: impl FnOnce() -> anyhow::Result<R>,
    ) -> anyhow::Result<R> {
        let slot = self.lock();
        match slot.as_ref() {
            Some(s) if &s.ticket == ticket && !s.cancelled => add(),
            Some(s) if &s.ticket == ticket => anyhow::bail!(Text::pair_stopped()),
            _ => anyhow::bail!(Text::pair_replaced()),
        }
    }
}

/// First message from a pairing device, inside the pairing channel.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairRequest {
    pub t: String,
    pub name: String,
    #[serde(default)]
    pub model: String,
    /// Signing key, uncompressed SEC1, base64url.
    pub sign_key: String,
    /// Box key for sealed replies, uncompressed SEC1, base64url.
    pub box_key: String,
    /// `Sign(sign_key, "denrei-pair/1" || TH3)`, base64url.
    pub proof: String,
    /// The revisions the app speaks (absent: 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rev: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_rev: Option<u32>,
}

/// Sent once the request checked out, before either confirmation: the host's name, which
/// the device shows with the words (`{"t": "pair.host", "name": ...}`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairHostName {
    pub t: String,
    pub name: String,
    /// The revisions the daemon speaks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rev: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_rev: Option<u32>,
}

impl PairHostName {
    pub fn new(name: &str) -> Self {
        Self {
            t: "pair.host".into(),
            name: name.to_owned(),
            rev: Some(denrei_proto::REVISION),
            min_rev: Some(denrei_proto::MIN_REVISION),
        }
    }
}

/// The device's answer after comparing the words: `ok` true for Words match, false for
/// Cancel (`{"t": "pair.confirm", "ok": ...}`). A cancel because the host's revisions don't
/// fit the device's says so: `code` `outdated`, and `detail` naming the side to update.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairConfirm {
    pub t: String,
    pub ok: bool,
    /// Any JSON value, so a cancel with one this daemon can't read is still a cancel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<serde_json::Value>,
}

impl PairConfirm {
    pub fn new(ok: bool) -> Self {
        Self {
            t: "pair.confirm".into(),
            ok,
            code: None,
            detail: None,
        }
    }

    /// What a cancel says at the Mac: that the device found one side too old for the other
    /// (`outdated`, with `app_too_old` or `mac_too_old`), or else that it was cancelled on
    /// the device. Another code, or another side, reads as a plain cancel.
    pub fn cancel_text(&self) -> (&'static str, Text) {
        if self.code.as_ref().and_then(serde_json::Value::as_str)
            == Some(denrei_proto::CODE_OUTDATED)
        {
            let side = self
                .detail
                .as_ref()
                .and_then(|d| d.get("code"))
                .and_then(serde_json::Value::as_str);
            match side {
                Some("app_too_old") => return (denrei_proto::CODE_OUTDATED, Text::app_too_old()),
                Some("mac_too_old") => return (denrei_proto::CODE_OUTDATED, Text::mac_too_old()),
                _ => {}
            }
        }
        (CODE_CANCELLED, Text::cancelled_on_device())
    }
}

/// Why a pairing that failed failed, for the device (`code` of a `paired` refusal), besides
/// `outdated` (`denrei_proto::CODE_OUTDATED`).
pub const CODE_CANCELLED: &str = "cancelled";
pub const CODE_EXPIRED: &str = "expired";

/// The daemon's answer to `pair`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairResponse {
    pub t: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<PairedHost>,
    /// `cancelled` (at the Mac) or `expired`, when the pairing failed for one of those.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// What `message` says, by code (`denrei_proto::Text`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<serde_json::Value>,
    /// The revisions the daemon speaks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rev: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_rev: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairedHost {
    pub id: String,
    pub name: String,
    /// Box key for sealed commands, uncompressed SEC1, base64url.
    pub box_key: String,
    /// The key behind the local discovery tags, base64url.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery_key: Option<String>,
    /// The epoch of `discovery_key`, present with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery_epoch: Option<u64>,
    /// The device's grant for the relay, when the Mac has one (docs/spec/04-transport.md#relay).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<Signed>,
    /// The device's enrollment, which its sealed messages name (`enrollment`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enrollment: Option<i64>,
}

/// The pairing link shown as a QR code (docs/spec/06-security.md#pairing). `g`, the
/// pairing grant for the relay, is its `body` and `sig` joined by a `.`.
pub fn link(
    host_id: &str,
    host_key: &[u8],
    box_key: &[u8],
    ticket: &[u8; 32],
    grant: Option<&Signed>,
) -> String {
    let mut u = url::Url::parse("denrei://pair").expect("valid");
    {
        let mut q = u.query_pairs_mut();
        q.append_pair("v", "2")
            .append_pair("host", host_id)
            .append_pair("hk", &denrei_proto::ids::b64(host_key))
            .append_pair("bk", &denrei_proto::ids::b64(box_key))
            .append_pair("t", &denrei_proto::ids::b64(ticket));
        if let Some(g) = grant {
            q.append_pair("g", &format!("{}.{}", g.body, g.sig));
        }
    }
    u.to_string()
}

/// The parts of a pairing link.
pub struct PairLink {
    pub host_id: String,
    pub host_key: Vec<u8>,
    pub box_key: Vec<u8>,
    pub ticket: [u8; 32],
    /// The pairing grant, when the link has one.
    pub grant: Option<Signed>,
}

pub fn parse_link(s: &str) -> anyhow::Result<PairLink> {
    let u = url::Url::parse(s.trim())?;
    anyhow::ensure!(
        u.scheme() == "denrei" && u.host_str() == Some("pair"),
        "not a Denrei pairing link"
    );
    let q: std::collections::HashMap<String, String> = u.query_pairs().into_owned().collect();
    anyhow::ensure!(
        q.get("v").map(String::as_str) == Some("2"),
        "unsupported pairing link version"
    );
    let get = |k: &str| {
        q.get(k)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("the link has no {k}"))
    };
    let host_key = denrei_proto::ids::unb64(&get("hk")?)?;
    let key = denrei_proto::ids::parse_pub(&host_key)?;
    let host_id = get("host")?;
    anyhow::ensure!(
        denrei_proto::ids::encode_id(&denrei_proto::ids::id_of(&key)) == host_id,
        "the host id does not match its key"
    );
    let box_key = denrei_proto::ids::unb64(&get("bk")?)?;
    denrei_proto::ids::check_key_pair(&host_key, &box_key)
        .map_err(|e| anyhow::anyhow!("bad box key: {e}"))?;
    let ticket: [u8; 32] = denrei_proto::ids::unb64(&get("t")?)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("bad ticket"))?;
    let grant = match q.get("g") {
        Some(text) => {
            let (body, sig) = text
                .split_once('.')
                .ok_or_else(|| anyhow::anyhow!("bad pairing grant"))?;
            Some(Signed {
                body: body.to_owned(),
                sig: sig.to_owned(),
            })
        }
        None => None,
    };
    Ok(PairLink {
        host_id,
        host_key,
        box_key,
        ticket,
        grant,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::Generate;

    #[test]
    fn link_round_trip() {
        let k = SigningKey::generate_from_rng(&mut OsRng);
        let id = denrei_proto::ids::encode_id(&denrei_proto::ids::id_of(k.verifying_key()));
        let pk = denrei_proto::ids::pub_bytes(k.verifying_key());
        let other = SigningKey::generate_from_rng(&mut OsRng);
        let bk = denrei_proto::ids::pub_bytes(other.verifying_key());
        let l = link(&id, &pk, &bk, &[7; 32], None);
        let p = parse_link(&l).unwrap();
        assert_eq!(p.host_id, id);
        assert_eq!(p.box_key, bk);
        assert_eq!(p.ticket, [7; 32]);
        assert!(p.grant.is_none());
        let grant = Signed {
            body: "Ym9keQ".into(),
            sig: "c2ln".into(),
        };
        let with = link(&id, &pk, &bk, &[7; 32], Some(&grant));
        assert!(with.contains("&g=Ym9keQ.c2ln"), "{with}");
        assert_eq!(parse_link(&with).unwrap().grant, Some(grant));
        let bad = link(&id, &bk, &bk, &[7; 32], None);
        assert!(parse_link(&bad).is_err());
        assert!(parse_link("denrei://pair?v=1&host=x").is_err());
    }

    #[test]
    fn ticket_is_claimed_once() {
        let p = Pairing::default();
        let (t, _rx) = p.open();
        assert!(p.open_ticket().is_some());
        assert!(p.claim(&[0; 32]).is_none(), "an earlier ticket");
        assert!(p.claim(&t).is_some());
        assert!(p.claim(&t).is_none());
        assert!(p.open_ticket().is_none());
        p.close(&t);
        assert!(p.claim(&t).is_none());
    }

    /// A closer that counts its runs.
    fn counter() -> (Arc<std::sync::atomic::AtomicU32>, Box<dyn FnOnce() + Send>) {
        let n = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let c = n.clone();
        (
            n,
            Box::new(move || {
                c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }),
        )
    }

    fn runs(n: &Arc<std::sync::atomic::AtomicU32>) -> u32 {
        n.load(std::sync::atomic::Ordering::SeqCst)
    }

    #[test]
    fn one_reservation_per_ticket_released_only_by_its_attempt() {
        let p = Pairing::default();
        let (t, _rx) = p.open();
        let (a, b) = ([1u8; 16], [2u8; 16]);
        assert_eq!(p.reserve(&t, a, b"key"), Ok(Reserved::New));
        assert_eq!(p.reserve(&t, a, b"key"), Ok(Reserved::Again));
        assert!(p.reserve(&t, b, b"key").is_err());
        assert!(p.reserve(&t, a, b"other key").is_err());
        assert!(p.reserve(&[9; 32], a, b"key").is_err());
        // Neither another attempt nor another ticket releases it.
        assert!(!p.release(&t, b, b"key"));
        assert!(!p.release(&[9; 32], a, b"key"));
        assert!(!p.release(&t, a, b"other key"));
        assert_eq!(p.reservation(&t), Some((a, b"key".to_vec())));
        // A reserved ticket is still open, for the local path too.
        assert!(p.open_ticket().is_some());
        assert!(p.holds(&t, a, b"key") && !p.holds(&t, a, b"other key"));
        assert!(p.release(&t, a, b"key"));
        assert_eq!(p.reservation(&t), None);
        assert!(!p.holds(&t, a, b"key"));
        assert_eq!(p.reserve(&t, b, b"key"), Ok(Reserved::New));
    }

    #[test]
    fn only_the_reserved_attempt_claims_the_ticket() {
        let p = Pairing::default();
        let (t, _rx) = p.open();
        let (a, b) = ([1u8; 16], [2u8; 16]);
        assert!(
            p.claim_reserved(&t, a, b"key").is_none(),
            "nothing reserved"
        );
        p.reserve(&t, a, b"key").unwrap();
        let (closes, closer) = counter();
        p.set_reservation_closer(&t, a, b"key", closer);
        assert!(p.claim_reserved(&t, b, b"key").is_none());
        assert!(p.claim_reserved(&t, a, b"other key").is_none());
        assert!(p.claim_reserved(&t, a, b"key").is_some());
        assert!(p.is_claimed(&t));
        // Used up: no second claim, no release, and the attempt isn't closed on its behalf.
        assert!(p.claim_reserved(&t, a, b"key").is_none());
        assert!(p.claim(&t).is_none());
        assert!(!p.release(&t, a, b"key"));
        assert!(p.reserve(&t, b, b"key").is_err());
        p.close(&t);
        assert_eq!(runs(&closes), 0);
    }

    #[test]
    fn a_local_claim_or_the_end_of_the_ticket_closes_the_reserved_attempt() {
        let p = Pairing::default();
        let a = [1u8; 16];
        // A local pairing that proves the ticket first.
        let (t, _rx) = p.open();
        p.reserve(&t, a, b"key").unwrap();
        let (closes, closer) = counter();
        p.set_reservation_closer(&t, a, b"key", closer);
        assert!(p.claim(&t).is_some());
        assert_eq!(runs(&closes), 1);
        assert!(p.claim_reserved(&t, a, b"key").is_none());
        // A newer ticket.
        let (t, _rx) = p.open();
        p.reserve(&t, a, b"key").unwrap();
        let (closes, closer) = counter();
        p.set_reservation_closer(&t, a, b"key", closer);
        let (t2, _rx2) = p.open();
        assert_eq!(runs(&closes), 1);
        assert!(p.reserve(&t, a, b"key").is_err());
        // `denrei pair` giving up.
        p.reserve(&t2, a, b"key").unwrap();
        let (closes, closer) = counter();
        p.set_reservation_closer(&t2, a, b"key", closer);
        assert!(p.cancel(&t2));
        assert_eq!(runs(&closes), 1);
        // A closer for a reservation already gone runs at once.
        let (t3, _rx3) = p.open();
        let (closes, closer) = counter();
        p.set_reservation_closer(&t3, a, b"key", closer);
        assert_eq!(runs(&closes), 1);
    }
}
