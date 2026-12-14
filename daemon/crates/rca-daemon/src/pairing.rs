//! Pairing a new device (docs/spec/06-security.md#pairing).
//!
//! `rca pair` opens a slot with a fresh ticket. A pairing connection runs the pairing
//! handshake with the ticket; the first one that proves knowledge of it claims the slot.
//! The daemon checks the device's proof of possession and asks the user at the terminal to
//! compare the fingerprint words. Only a confirmed device is added.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};

/// How long a ticket stays valid.
pub const TICKET_TTL: Duration = Duration::from_secs(300);

/// What the waiting `rca pair` learns.
pub enum PairEvent {
    /// A device completed the handshake: confirm it (or not) through `reply`.
    Candidate {
        name: String,
        model: String,
        words: [String; 6],
        reply: oneshot::Sender<bool>,
    },
    /// The pairing ended.
    Done { ok: bool, message: String },
}

pub struct PairSlot {
    pub ticket: [u8; 32],
    pub expires: Instant,
    claimed: bool,
    /// `rca pair` went away while a device was pairing: the device isn't added.
    cancelled: bool,
    pub events: mpsc::Sender<PairEvent>,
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
        let old = slot.replace(PairSlot {
            ticket,
            expires: Instant::now() + TICKET_TTL,
            claimed: false,
            cancelled: false,
            events: tx,
        });
        drop(slot);
        self.changed();
        if let Some(old) = old {
            let _ = old.events.try_send(PairEvent::Done {
                ok: false,
                message: "another pairing started".into(),
            });
        }
        (ticket, rx)
    }

    /// Claims the slot for a connection that proved knowledge of `ticket`, once: a second
    /// device gets nothing, and neither does a connection made with a replaced ticket.
    pub fn claim(&self, ticket: &[u8; 32]) -> Option<mpsc::Sender<PairEvent>> {
        let mut slot = self.lock();
        let s = slot.as_mut()?;
        if s.claimed || Instant::now() > s.expires || s.events.is_closed() || &s.ticket != ticket {
            return None;
        }
        s.claimed = true;
        let events = s.events.clone();
        drop(slot);
        self.changed();
        Some(events)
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

    /// Ends the slot if it still belongs to `ticket`. Returns whether it did.
    pub fn close(&self, ticket: &[u8; 32]) -> bool {
        let mut slot = self.lock();
        if slot.as_ref().is_some_and(|s| &s.ticket == ticket) {
            *slot = None;
            drop(slot);
            self.changed();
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

    /// `rca pair` stopped waiting. An unclaimed ticket ends here: returns true. A claimed one
    /// is marked cancelled; its pairing task answers the device and closes it.
    pub fn cancel(&self, ticket: &[u8; 32]) -> bool {
        let mut slot = self.lock();
        match slot.as_mut() {
            Some(s) if &s.ticket == ticket && s.claimed => {
                s.cancelled = true;
                false
            }
            Some(s) if &s.ticket == ticket => {
                *slot = None;
                drop(slot);
                self.changed();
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

    /// Runs `add` while `ticket` is still the open, uncancelled pairing: a newer `rca pair`
    /// can't replace it meanwhile.
    pub fn enroll<R>(
        &self,
        ticket: &[u8; 32],
        add: impl FnOnce() -> anyhow::Result<R>,
    ) -> anyhow::Result<R> {
        let slot = self.lock();
        match slot.as_ref() {
            Some(s) if &s.ticket == ticket && !s.cancelled => add(),
            Some(s) if &s.ticket == ticket => anyhow::bail!("rca pair was stopped"),
            _ => anyhow::bail!("another pairing started meanwhile"),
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
    /// Box key for sealed pushes, uncompressed SEC1, base64url.
    pub box_key: String,
    /// `Sign(sign_key, "rca-pair/1" || TH3)`, base64url.
    pub proof: String,
}

/// The daemon's answer to `pair`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairResponse {
    pub t: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<PairedHost>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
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
}

/// The pairing link shown as a QR code (docs/spec/06-security.md#pairing).
pub fn link(host_id: &str, host_key: &[u8], box_key: &[u8], ticket: &[u8; 32]) -> String {
    let mut u = url::Url::parse("rca://pair").expect("valid");
    u.query_pairs_mut()
        .append_pair("v", "2")
        .append_pair("host", host_id)
        .append_pair("hk", &rca_proto::ids::b64(host_key))
        .append_pair("bk", &rca_proto::ids::b64(box_key))
        .append_pair("t", &rca_proto::ids::b64(ticket));
    u.to_string()
}

/// The parts of a pairing link.
pub struct PairLink {
    pub host_id: String,
    pub host_key: Vec<u8>,
    pub box_key: Vec<u8>,
    pub ticket: [u8; 32],
}

pub fn parse_link(s: &str) -> anyhow::Result<PairLink> {
    let u = url::Url::parse(s.trim())?;
    anyhow::ensure!(
        u.scheme() == "rca" && u.host_str() == Some("pair"),
        "not an rca pairing link"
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
    let host_key = rca_proto::ids::unb64(&get("hk")?)?;
    let key = rca_proto::ids::parse_pub(&host_key)?;
    let host_id = get("host")?;
    anyhow::ensure!(
        rca_proto::ids::encode_id(&rca_proto::ids::id_of(&key)) == host_id,
        "the host id does not match its key"
    );
    let box_key = rca_proto::ids::unb64(&get("bk")?)?;
    rca_proto::ids::parse_pub(&box_key)?;
    let ticket: [u8; 32] = rca_proto::ids::unb64(&get("t")?)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("bad ticket"))?;
    Ok(PairLink {
        host_id,
        host_key,
        box_key,
        ticket,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::SigningKey;

    #[test]
    fn link_round_trip() {
        let k = SigningKey::random(&mut OsRng);
        let id = rca_proto::ids::encode_id(&rca_proto::ids::id_of(k.verifying_key()));
        let pk = rca_proto::ids::pub_bytes(k.verifying_key());
        let other = SigningKey::random(&mut OsRng);
        let bk = rca_proto::ids::pub_bytes(other.verifying_key());
        let l = link(&id, &pk, &bk, &[7; 32]);
        let p = parse_link(&l).unwrap();
        assert_eq!(p.host_id, id);
        assert_eq!(p.box_key, bk);
        assert_eq!(p.ticket, [7; 32]);
        let bad = link(&id, &bk, &bk, &[7; 32]);
        assert!(parse_link(&bad).is_err());
        assert!(parse_link("rca://pair?v=1&host=x").is_err());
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
}
