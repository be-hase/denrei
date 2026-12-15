//! The host's push state: the Mac app's APNs token and binding, the push addresses the host
//! issues to devices, and the ones devices give it (docs/spec/04-transport.md#push-addresses).
//!
//! Times here are Unix seconds, as in bindings and addresses.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use p256::ecdsa::VerifyingKey;
use rca_proto::ids::{b64, parse_pub};
use rca_proto::push::{Address, BindingBody, Purpose, Signed};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::Engine;
use crate::keys::HostKeys;
use crate::store::{DeviceAddressRec, DeviceRec, HostAddressRec};

const PUSH_TOKEN: &str = "push_token";
const PUSH_BINDING: &str = "push_binding";
/// The host-wide counter of issued addresses: the last `gen` used.
const PUSH_GEN: &str = "push_gen";

/// How long the Mac app's address for a device is valid, at most (its binding may end
/// sooner).
pub const HOST_ADDRESS_LIFETIME: u64 = 30 * 86_400;
/// The slots of device addresses the host keeps: the app, and its Live Activity
/// push-to-start token.
pub const DEVICE_SLOTS: &[&str] = &["ios", "ios-start"];
/// The slot of the Mac app's addresses, as devices name it in `address.ack`.
pub const HOST_SLOT: &str = "mac";
/// The binding `app` of the Mac app.
pub const MAC_APP: &str = "mac";
/// Most addresses taken from one message.
const MAX_ADDRESSES: usize = 8;
/// Longest signed address accepted, in bytes of `body`.
const MAX_ADDRESS_BODY: usize = 6 * 1024;
/// The largest `gen` and `expires` an address may carry: the gateway reads them as
/// JavaScript numbers, exact up to 2^53 − 1.
pub const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

/// Slots and generations to acknowledge.
pub type Acks = Vec<(String, u64)>;

/// What the Mac app said about its APNs registration (`push_token`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushToken {
    /// Lowercase hex; `None` when registration failed.
    pub token: Option<String>,
    /// `sandbox` or `production`.
    pub env: String,
    /// The Mac app's bundle ID.
    pub topic: String,
    /// The build's gateway URL.
    pub gateway: Option<String>,
}

/// The registration as stored, with the `seq` of the request that set it.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredToken {
    #[serde(flatten)]
    token: PushToken,
    /// Stored with the token, in one write, so neither is ever kept without the other.
    #[serde(default)]
    seq: u64,
}

/// What became of a `push_token`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenApplied {
    /// Kept; `changed` when the registration differs from the one before.
    Applied { changed: bool },
    /// Refused: a request with this `seq` or a higher one was applied already.
    Stale { applied: u64 },
}

/// The binding as received, and the gateway that issued it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredBinding {
    pub gateway: String,
    pub binding: Signed,
}

/// A discovery key, base64url, with its epoch: messages carry the two together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryKey {
    pub key: String,
    pub epoch: u64,
}

/// A host address its device hasn't acknowledged yet.
#[derive(Debug, Clone)]
pub struct PendingAddress {
    pub device: DeviceRec,
    pub address: Signed,
    pub generation: u64,
    pub issued_at: u64,
    /// The discovery key the address was issued with, which `host.address` carries.
    pub discovery_key: DiscoveryKey,
    /// The device's app address, when it has a usable one.
    pub ios: Option<Signed>,
}

/// Whether the address in `rec` must be replaced: it was issued with another binding or
/// discovery key, or less than a third of its lifetime is left and a new one would last
/// longer (a binding near its end caps both).
fn needs_reissue(
    rec: &HostAddressRec,
    binding_sig: &str,
    discovery_key: &DiscoveryKey,
    now: u64,
    binding_expires: u64,
) -> bool {
    if rec.binding_sig != binding_sig
        || rec.discovery_key != discovery_key.key
        || rec.discovery_epoch != discovery_key.epoch
        || now >= rec.expires
    {
        return true;
    }
    let life = rec.expires.saturating_sub(rec.issued_at);
    let left = rec.expires - now;
    left.saturating_mul(3) < life
        && (now + HOST_ADDRESS_LIFETIME).min(binding_expires) > rec.expires
}

impl Engine {
    /// The host's keys, which sign the addresses it issues. Without them there are none.
    pub fn set_host_keys(&mut self, keys: Arc<HostKeys>) {
        self.host_keys = Some(keys);
    }

    /// Changes when the token, the binding or any address changed, or an
    /// acknowledgement came in.
    pub fn watch_push(&self) -> tokio::sync::watch::Receiver<u64> {
        self.push_changes.subscribe()
    }

    /// Nothing is written after shutdown: another daemon may own the database by then.
    fn push_writable(&self) -> bool {
        !self.stopped
    }

    pub(super) fn push_changed(&self) {
        self.push_changes.send_modify(|g| *g += 1);
    }

    fn meta_json<T: serde::de::DeserializeOwned>(&self, key: &str) -> Option<T> {
        let text = self.store.meta(key).ok()??;
        serde_json::from_str(&text).ok()
    }

    pub fn push_token(&self) -> Option<PushToken> {
        self.meta_json::<StoredToken>(PUSH_TOKEN).map(|s| s.token)
    }

    /// Keeps the Mac app's registration, unless a request with this `seq` or a higher one
    /// was applied already: the app numbers its requests, so one that was delayed (it timed
    /// out on the app's side, and the app sent a newer one) never replaces a newer token.
    pub fn set_push_token(&mut self, token: &PushToken, seq: u64) -> anyhow::Result<TokenApplied> {
        let stored: Option<StoredToken> = self.meta_json(PUSH_TOKEN);
        // One outside the range requests may carry can't have come from a valid request
        // (an earlier build stored it, or it is corrupt): it reads as 0, so the next valid
        // request replaces it instead of every one being refused.
        let applied = match stored.as_ref().map(|s| s.seq) {
            Some(q) if q > crate::push::MAX_TOKEN_SEQ => {
                tracing::warn!(
                    seq = q,
                    "the stored push_token seq is out of range; the next one replaces it"
                );
                0
            }
            Some(q) => q,
            None => 0,
        };
        if stored.is_some() && seq <= applied {
            return Ok(TokenApplied::Stale { applied });
        }
        anyhow::ensure!(self.push_writable(), "the daemon is stopping");
        let changed = stored.map(|s| s.token).as_ref() != Some(token);
        let record = StoredToken {
            token: token.clone(),
            seq,
        };
        self.store
            .set_meta(PUSH_TOKEN, &serde_json::to_string(&record)?)?;
        if changed {
            self.push_changed();
        }
        Ok(TokenApplied::Applied { changed })
    }

    /// The gateway: `push.gateway` from the config, or the one the Mac app gave.
    pub fn gateway_url(&self) -> Option<String> {
        self.cfg
            .push
            .gateway
            .clone()
            .or_else(|| self.push_token()?.gateway)
    }

    pub fn stored_binding(&self) -> Option<StoredBinding> {
        self.meta_json(PUSH_BINDING)
    }

    pub fn set_binding(&mut self, binding: &StoredBinding) -> anyhow::Result<()> {
        anyhow::ensure!(self.push_writable(), "the daemon is stopping");
        self.store
            .set_meta(PUSH_BINDING, &serde_json::to_string(binding)?)?;
        self.push_changed();
        Ok(())
    }

    fn host_key(&self) -> Option<VerifyingKey> {
        self.host_keys.as_ref().map(|k| *k.sign.verifying_key())
    }

    /// The Mac app's owner key in bindings: the host signing key, base64url.
    pub fn owner_text(&self) -> Option<String> {
        self.host_keys.as_ref().map(|k| b64(&k.public()))
    }

    /// Whether `body` binds the Mac app's current token to this host.
    pub fn binding_fits(&self, body: &BindingBody, token: &PushToken) -> bool {
        token.token.as_deref() == Some(body.token.as_str())
            && body.app == MAC_APP
            && body.env == token.env
            && body.topic == token.topic
            && self.owner_text().as_deref() == Some(body.owner.as_str())
    }

    /// The binding in use: one for the current token, this host and the current gateway,
    /// not yet expired.
    pub fn current_binding(&self, now: u64) -> Option<(Signed, BindingBody)> {
        let token = self.push_token()?;
        let stored = self.stored_binding()?;
        if Some(&stored.gateway) != self.gateway_url().as_ref() {
            return None;
        }
        let body: BindingBody = stored.binding.decode().ok()?;
        (self.binding_fits(&body, &token) && now < body.expires).then_some((stored.binding, body))
    }

    fn next_gen(&self) -> u64 {
        self.store
            .meta(PUSH_GEN)
            .ok()
            .flatten()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0)
            + 1
    }

    /// The Mac app's address for a paired device, issued anew when the binding or the
    /// discovery key changed or it nears its end. `None` without a binding.
    pub fn host_address_for(&mut self, device_id: &str, now: u64) -> Option<Signed> {
        self.ensure_host_address(device_id, now).map(|(a, _, _)| a)
    }

    /// As [`Self::host_address_for`], with the discovery key the address goes with. A
    /// message that carries the address carries this key too.
    pub fn host_address_with_key(
        &mut self,
        device_id: &str,
        now: u64,
    ) -> Option<(Signed, DiscoveryKey)> {
        self.ensure_host_address(device_id, now)
            .map(|(a, k, _)| (a, k))
    }

    /// As [`Self::host_address_with_key`]; also says whether it was issued now.
    fn ensure_host_address(
        &mut self,
        device_id: &str,
        now: u64,
    ) -> Option<(Signed, DiscoveryKey, bool)> {
        let (binding, body) = self.current_binding(now)?;
        let device = self.active_device(device_id)?;
        let (key, epoch) = self.discovery().ok()?;
        let discovery_key = DiscoveryKey {
            key: b64(&key),
            epoch,
        };
        let current = match self.store.host_address(device_id) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(error = %e, "cannot read push addresses");
                return None;
            }
        };
        if let Some(rec) = &current
            && !needs_reissue(rec, &binding.sig, &discovery_key, now, body.expires)
        {
            return Some((rec.address.clone(), discovery_key, false));
        }
        if !self.push_writable() {
            return None;
        }
        let keys = self.host_keys.clone()?;
        let sender = parse_pub(&device.sign_key).ok()?;
        let generation = self.next_gen();
        let expires = (now + HOST_ADDRESS_LIFETIME).min(body.expires);
        let address = Address::issue(
            &keys.sign,
            binding.clone(),
            &sender,
            Purpose::Peer,
            generation,
            expires,
        )
        .ok()?;
        let rec = HostAddressRec {
            device_id: device_id.to_owned(),
            address: address.clone(),
            generation,
            issued_at: now,
            expires,
            binding_sig: binding.sig,
            discovery_key: discovery_key.key.clone(),
            acked_gen: current.map_or(0, |c| c.acked_gen),
            discovery_epoch: discovery_key.epoch,
        };
        if let Err(e) = self.store.put_host_address(&rec, PUSH_GEN) {
            tracing::warn!(error = %e, "cannot keep a push address");
            return None;
        }
        tracing::info!(device = device.name, generation, "issued a push address");
        // Open channels of the device get it at once.
        self.host_changes.send_modify(|g| *g += 1);
        self.push_changed();
        Some((address, discovery_key, true))
    }

    /// Issues what [`Self::host_address_for`] would, for every paired device. Returns how
    /// many addresses were issued.
    pub fn refresh_host_addresses(&mut self, now: u64) -> usize {
        if self.current_binding(now).is_none() {
            return 0;
        }
        let devices = self.devices().unwrap_or_default();
        devices
            .iter()
            .filter(|d| d.revoked_at.is_none())
            .filter(|d| matches!(self.ensure_host_address(&d.id, now), Some((_, _, true))))
            .count()
    }

    /// The pairing address for a ticket: its sender is the ticket's pairing push key, and it
    /// expires with the ticket. `None` without a binding.
    pub fn pairing_address(
        &mut self,
        sender: &VerifyingKey,
        expires: u64,
        now: u64,
    ) -> Option<Signed> {
        let (binding, _) = self.current_binding(now)?;
        if !self.push_writable() {
            return None;
        }
        let keys = self.host_keys.clone()?;
        let generation = self.next_gen();
        let address = Address::issue(
            &keys.sign,
            binding,
            sender,
            Purpose::Pair,
            generation,
            expires,
        )
        .ok()?;
        if let Err(e) = self.store.set_meta(PUSH_GEN, &generation.to_string()) {
            tracing::warn!(error = %e, "cannot count a push address");
            return None;
        }
        Some(address)
    }

    /// A device acknowledged the host's address of `generation`.
    pub fn host_address_acked(
        &mut self,
        device_id: &str,
        slot: &str,
        generation: u64,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(slot == HOST_SLOT, "unknown slot");
        anyhow::ensure!(self.push_writable(), "the daemon is stopping");
        let Some(rec) = self.store.host_address(device_id)? else {
            return Ok(());
        };
        // A generation that was never issued acknowledges nothing: the current one stays
        // pending.
        if generation > rec.generation {
            anyhow::bail!("no such generation");
        }
        if generation > rec.acked_gen {
            self.store.set_host_acked(device_id, generation)?;
            self.push_changed();
        }
        Ok(())
    }

    /// The newest generation of the host's address a device has acknowledged, and the one
    /// it has now.
    pub fn host_address_state(&self, device_id: &str) -> Option<(u64, u64)> {
        let rec = self.store.host_address(device_id).ok()??;
        Some((rec.acked_gen, rec.generation))
    }

    /// Current host addresses their devices haven't acknowledged.
    pub fn pending_host_addresses(&self, now: u64) -> Vec<PendingAddress> {
        let Some((binding, _)) = self.current_binding(now) else {
            return Vec::new();
        };
        let devices: HashMap<String, DeviceRec> = self
            .devices()
            .unwrap_or_default()
            .into_iter()
            .filter(|d| d.revoked_at.is_none() && !self.device_revoked(&d.id))
            .map(|d| (d.id.clone(), d))
            .collect();
        self.store
            .host_addresses()
            .unwrap_or_default()
            .into_iter()
            // One issued before discovery epochs were kept waits to be issued anew.
            .filter(|r| {
                r.acked_gen < r.generation
                    && r.binding_sig == binding.sig
                    && now < r.expires
                    && r.discovery_epoch > 0
            })
            .filter_map(|r| {
                let device = devices.get(&r.device_id)?.clone();
                Some(PendingAddress {
                    ios: self.device_address(&r.device_id, "ios", now),
                    device,
                    address: r.address,
                    generation: r.generation,
                    issued_at: r.issued_at,
                    discovery_key: DiscoveryKey {
                        key: r.discovery_key,
                        epoch: r.discovery_epoch,
                    },
                })
            })
            .collect()
    }

    /// Keeps a paired device's push addresses from `push.addresses`. Each must be the
    /// device's own, for this host, and per slot newer than any held before; others are
    /// ignored. Returns the slots and generations to acknowledge: the new ones and those
    /// already held.
    pub fn accept_device_addresses(
        &mut self,
        device_id: &str,
        addresses: &BTreeMap<String, Value>,
        now: u64,
    ) -> Vec<(String, u64)> {
        let Some((writes, acks)) = self.plan_device_addresses(device_id, addresses, now, false)
        else {
            return Vec::new();
        };
        if writes.is_empty() {
            return acks;
        }
        if let Err(e) = self.store.put_device_addresses(&writes, None) {
            tracing::warn!(error = %e, "cannot keep push addresses");
            return Vec::new();
        }
        self.push_changed();
        acks
    }

    /// What keeping `addresses` changes: the records to write, and the acknowledgements.
    /// A pairing (`fresh`) brings the device's current addresses: a held slot it doesn't
    /// renew is marked unusable. Either way each slot keeps its highest `gen` and its `410`
    /// mark, so a pairing can't bring back an address that was replaced or dropped.
    /// `None` when nothing may be written.
    pub(super) fn plan_device_addresses(
        &self,
        device_id: &str,
        addresses: &BTreeMap<String, Value>,
        now: u64,
        fresh: bool,
    ) -> Option<(Vec<DeviceAddressRec>, Acks)> {
        let device = self.active_device(device_id)?;
        let host = self.host_key()?;
        let owner = parse_pub(&device.sign_key).ok()?;
        if !self.push_writable() {
            return None;
        }
        let held: HashMap<String, DeviceAddressRec> = match self.store.device_addresses(device_id) {
            Ok(list) => list.into_iter().map(|a| (a.slot.clone(), a)).collect(),
            Err(e) => {
                tracing::warn!(error = %e, "cannot read push addresses");
                return None;
            }
        };
        let mut acks: Acks = Vec::new();
        let mut writes = Vec::new();
        for (slot, raw) in addresses.iter().take(MAX_ADDRESSES) {
            if !DEVICE_SLOTS.contains(&slot.as_str()) {
                tracing::debug!("ignored a push address for an unknown slot");
                continue;
            }
            let Ok(signed) = serde_json::from_value::<Signed>(raw.clone()) else {
                tracing::warn!(device = device.name, "ignored a malformed push address");
                continue;
            };
            if signed.body.len() > MAX_ADDRESS_BODY || signed.sig.len() > 128 {
                tracing::warn!(device = device.name, "ignored an oversized push address");
                continue;
            }
            let fits = Address::open(&signed).ok().filter(|a| {
                a.body.v == 1
                    && a.body.r#gen <= MAX_SAFE_INTEGER
                    && a.body.expires <= MAX_SAFE_INTEGER
                    && a.binding.owner_key().ok() == Some(owner)
                    && a.sender_key().ok() == Some(host)
                    && a.body.purpose == Purpose::Peer
                    && a.binding.app == *slot
                    && a.valid_at(now)
            });
            let Some(address) = fits else {
                tracing::warn!(
                    device = device.name,
                    slot,
                    "ignored a push address that isn't a valid one of the device's for this host"
                );
                continue;
            };
            let generation = address.body.r#gen;
            match held.get(slot) {
                Some(h) if h.generation > generation => continue,
                // The same one: acknowledged again, and a `410` mark stays.
                Some(h) if h.generation == generation => {}
                _ => writes.push(DeviceAddressRec {
                    device_id: device_id.to_owned(),
                    slot: slot.clone(),
                    generation,
                    address: signed,
                    expires: address.body.expires.min(address.binding.expires),
                    gone: false,
                }),
            }
            acks.push((slot.clone(), generation));
        }
        if fresh {
            for (slot, h) in &held {
                if !h.gone && !acks.iter().any(|(s, _)| s == slot) {
                    writes.push(DeviceAddressRec {
                        gone: true,
                        ..h.clone()
                    });
                }
            }
        }
        Some((writes, acks))
    }

    /// Keeps the push addresses of a pairing's request, in the same transaction that
    /// clears the pending enrollment (`pending_key`): the enrollment becomes final with its
    /// addresses, or stays pending without them.
    pub(super) fn keep_pairing_addresses(
        &mut self,
        device_id: &str,
        addresses: &BTreeMap<String, Value>,
        now: u64,
        pending_key: &str,
    ) -> anyhow::Result<()> {
        let writes = self
            .plan_device_addresses(device_id, addresses, now, true)
            .map(|(w, _)| w)
            .unwrap_or_default();
        self.store
            .put_device_addresses(&writes, Some(pending_key))?;
        if !writes.is_empty() {
            self.push_changed();
        }
        Ok(())
    }

    /// A device's address for `slot` that may be used now.
    pub fn device_address(&self, device_id: &str, slot: &str, now: u64) -> Option<Signed> {
        self.store
            .device_addresses(device_id)
            .ok()?
            .into_iter()
            .find(|a| a.slot == slot && !a.gone && now < a.expires)
            .map(|a| a.address)
    }

    /// The gateway answered `410` for `address`: it isn't used again, and a newer one from
    /// the device replaces it.
    pub fn device_address_gone(&mut self, device_id: &str, slot: &str, address_sig: &str) {
        if !self.push_writable() {
            return;
        }
        let Ok(list) = self.store.device_addresses(device_id) else {
            return;
        };
        if let Some(mut rec) = list
            .into_iter()
            .find(|a| a.slot == slot && a.address.sig == address_sig)
        {
            rec.gone = true;
            if let Err(e) = self.store.put_device_address(&rec) {
                tracing::warn!(error = %e, "cannot drop a push address");
            }
            self.push_changed();
        }
    }

    /// Forgets the host's addresses for a device and the results kept for it, and marks
    /// the device's own addresses unusable (their generations stay, see
    /// [`Self::plan_device_addresses`]). For a pairing taken back; a revocation does the same
    /// in its own transaction.
    pub(super) fn drop_push_state(&mut self, device_id: &str) {
        if !self.push_writable() {
            return;
        }
        if let Err(e) = self.store.drop_addresses(device_id) {
            tracing::warn!(error = %e, "cannot drop push addresses");
        }
        self.push_changed();
    }

    /// For `status`: how many devices have the host's current address.
    pub fn push_address_counts(&self, now: u64) -> (usize, usize) {
        let pending = self.pending_host_addresses(now).len();
        let issued = match self.current_binding(now) {
            Some((b, _)) => self
                .store
                .host_addresses()
                .unwrap_or_default()
                .iter()
                .filter(|r| r.binding_sig == b.sig && now < r.expires)
                .count(),
            None => 0,
        };
        (issued, pending)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_from_another_discovery_epoch_is_issued_anew() {
        let rec = HostAddressRec {
            device_id: "d".into(),
            address: Signed {
                body: String::new(),
                sig: String::new(),
            },
            generation: 1,
            issued_at: 0,
            expires: HOST_ADDRESS_LIFETIME,
            binding_sig: "b".into(),
            discovery_key: "k".into(),
            acked_gen: 0,
            discovery_epoch: 1,
        };
        let key = |key: &str, epoch| DiscoveryKey {
            key: key.into(),
            epoch,
        };
        let end = HOST_ADDRESS_LIFETIME;
        assert!(!needs_reissue(&rec, "b", &key("k", 1), 1, end));
        assert!(needs_reissue(&rec, "b", &key("k2", 2), 1, end));
        assert!(
            needs_reissue(&rec, "b", &key("k", 2), 1, end),
            "the epoch alone"
        );
        let before = HostAddressRec {
            discovery_epoch: 0,
            ..rec
        };
        assert!(
            needs_reissue(&before, "b", &key("k", 1), 1, end),
            "issued before epochs were kept"
        );
    }
}
