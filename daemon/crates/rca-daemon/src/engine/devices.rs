//! Paired devices and the signed device list the relay enforces
//! (docs/spec/06-security.md#relay-authorization).

use anyhow::{Context, bail};
use p256::ecdsa::SigningKey;
use rca_proto::frame::{DeviceEntry, DeviceList as ListBody};
use rca_proto::ids::{Id, b64, device_list_message, encode_id, sign};

use super::Engine;
use crate::store::DeviceRec;
use crate::util::now_ms;

const LIST_VERSION: &str = "device_list_version";

/// The device list as uploaded: the exact JSON text and the host's signature over it.
#[derive(Debug, Clone)]
pub struct DeviceList {
    pub version: u64,
    pub text: String,
    pub sig: [u8; 64],
}

/// A device name as given, trimmed: 1 to 64 characters, none of them control characters
/// (names are shown in terminals).
pub fn check_device_name(name: &str) -> anyhow::Result<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        bail!("a device name has 1 to 64 characters and no control characters");
    }
    Ok(name.to_owned())
}

impl Engine {
    /// Every device ever paired, revoked ones included.
    pub fn devices(&self) -> anyhow::Result<Vec<DeviceRec>> {
        Ok(self.store.devices()?)
    }

    /// A device that may connect.
    pub fn active_device(&self, id: &str) -> Option<DeviceRec> {
        self.store
            .devices()
            .ok()?
            .into_iter()
            .find(|d| d.id == id && d.revoked_at.is_none())
    }

    /// Whether the device was revoked since the daemon started (cheap; for every frame).
    pub fn device_revoked(&self, id: &str) -> bool {
        self.revoked_devices.contains(id)
    }

    /// Adds (or re-adds) a device. Returns the record it replaced, for `undo_add_device`.
    pub fn add_device(&mut self, mut rec: DeviceRec) -> anyhow::Result<Option<DeviceRec>> {
        rec.name = check_device_name(&rec.name)?;
        rec.model.retain(|c| !c.is_control());
        if self
            .devices()?
            .iter()
            .any(|d| d.name == rec.name && d.id != rec.id && d.revoked_at.is_none())
        {
            bail!("a device named {:?} is already paired", rec.name);
        }
        let previous = self.devices()?.into_iter().find(|d| d.id == rec.id);
        self.store.put_device(&rec)?;
        if let Err(e) = self.bump_list_version() {
            // Not added after all: put the row back as it was.
            let back = previous.clone().unwrap_or_else(|| DeviceRec {
                revoked_at: Some(now_ms()),
                ..rec.clone()
            });
            if let Err(u) = self.store.put_device(&back) {
                tracing::error!(error = %u, "cannot undo a device that failed to be added");
                self.revoked_devices.insert(rec.id.clone());
            }
            return Err(e);
        }
        self.revoked_devices.remove(&rec.id);
        Ok(previous)
    }

    /// Takes back an `add_device` whose pairing didn't complete: the earlier record of the
    /// same device comes back as it was, or a new device is revoked.
    /// The attempt is known by its `added_at`. Does nothing if the device was revoked or
    /// paired again since: a later decision stands. A rename is kept.
    pub fn undo_add_device(
        &mut self,
        added: &DeviceRec,
        previous: Option<DeviceRec>,
    ) -> anyhow::Result<()> {
        let id = added.id.as_str();
        let current = self.devices()?.into_iter().find(|d| d.id == id);
        let Some(mut current) = current else {
            return Ok(());
        };
        if current.revoked_at.is_some() || current.added_at != added.added_at {
            return Ok(());
        }
        match previous {
            Some(prev) => {
                if prev.revoked_at.is_some() {
                    self.revoked_devices.insert(prev.id.clone());
                }
                // A rename made meanwhile is kept, and so is the current name when the
                // earlier one went to another device meanwhile.
                let kept = current.name;
                let taken = self
                    .devices()?
                    .iter()
                    .any(|o| o.name == prev.name && o.id != prev.id && o.revoked_at.is_none());
                let keep = kept != added.name || (prev.revoked_at.is_none() && taken);
                current = prev;
                if keep {
                    current.name = kept;
                }
            }
            None => {
                current.revoked_at = Some(now_ms());
                self.revoked_devices.insert(current.id.clone());
            }
        }
        self.store.put_device(&current)?;
        self.bump_list_version()
    }

    /// Finds an active device by name or id.
    fn find_device(&self, which: &str) -> anyhow::Result<DeviceRec> {
        let all: Vec<DeviceRec> = self
            .devices()?
            .into_iter()
            .filter(|d| d.revoked_at.is_none())
            .collect();
        let found: Vec<&DeviceRec> = all
            .iter()
            .filter(|d| d.name == which || d.id == which)
            .collect();
        match found.as_slice() {
            [d] => Ok((*d).clone()),
            [] => bail!("no paired device {which:?}"),
            _ => bail!("{which:?} names several devices; use the id"),
        }
    }

    pub fn revoke_device(&mut self, which: &str) -> anyhow::Result<DeviceRec> {
        let mut d = self.find_device(which)?;
        d.revoked_at = Some(now_ms());
        self.store.put_device(&d)?;
        self.revoked_devices.insert(d.id.clone());
        // The revocation stands even so: the relay acks an upload that isn't newer with
        // the version it holds, and the list goes up again past it.
        if let Err(e) = self.bump_list_version() {
            tracing::error!(error = %e, "cannot raise the device list version");
        }
        Ok(d)
    }

    pub fn rename_device(&mut self, which: &str, name: &str) -> anyhow::Result<()> {
        let name = check_device_name(name)?;
        let name = name.as_str();
        let mut d = self.find_device(which)?;
        if self
            .devices()?
            .iter()
            .any(|o| o.name == name && o.id != d.id && o.revoked_at.is_none())
        {
            bail!("a device named {name:?} is already paired");
        }
        d.name = name.to_owned();
        Ok(self.store.put_device(&d)?)
    }

    pub fn device_seen(&mut self, id: &str) {
        if let Some(mut d) = self.active_device(id) {
            d.last_seen_at = Some(now_ms());
            if let Err(e) = self.store.put_device(&d) {
                tracing::warn!(error = %e, "cannot record device activity");
            }
        }
    }

    /// Versions are milliseconds, so they keep growing even across a reinstall of the relay
    /// or of the daemon's database, and stay exact in JavaScript.
    fn bump_list_version(&mut self) -> anyhow::Result<()> {
        self.raise_list_version(0)
    }

    /// Moves the list version past `above` (and past the current one): the relay holds a
    /// list from an earlier database, and a new list must be newer to be accepted.
    pub fn raise_list_version(&mut self, above: u64) -> anyhow::Result<()> {
        let prev: i64 = self
            .store
            .meta(LIST_VERSION)?
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let above = i64::try_from(above).unwrap_or(i64::MAX - 1);
        let next = now_ms().max(prev + 1).max(above + 1);
        self.store.set_meta(LIST_VERSION, &next.to_string())?;
        Ok(())
    }

    /// The current list, signed with the host key.
    pub fn device_list(
        &mut self,
        host_key: &SigningKey,
        host_id: &Id,
    ) -> anyhow::Result<DeviceList> {
        if self.store.meta(LIST_VERSION)?.is_none() {
            self.bump_list_version()?;
        }
        let version: u64 = self
            .store
            .meta(LIST_VERSION)?
            .and_then(|v| v.parse().ok())
            .context("bad device list version")?;
        let body = ListBody {
            version,
            host: encode_id(host_id),
            devices: self
                .devices()?
                .into_iter()
                .map(|d| DeviceEntry {
                    id: d.id,
                    key: b64(&d.sign_key),
                    revoked: d.revoked_at.is_some(),
                })
                .collect(),
        };
        let text = serde_json::to_string(&body)?;
        let sig = sign(host_key, &device_list_message(host_id, &text));
        Ok(DeviceList { version, text, sig })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::store::Store;
    use rand_core::OsRng;
    use rca_proto::ids::{id_of, pub_bytes, verify};

    fn rec(name: &str) -> DeviceRec {
        let k = SigningKey::random(&mut OsRng);
        DeviceRec {
            id: encode_id(&id_of(k.verifying_key())),
            name: name.into(),
            model: "iPhone".into(),
            sign_key: pub_bytes(k.verifying_key()).to_vec(),
            box_key: vec![4; 65],
            added_at: now_ms(),
            revoked_at: None,
            last_seen_at: None,
        }
    }

    #[test]
    fn add_rename_revoke_and_sign() {
        let mut e = Engine::new(Config::default(), Store::open_in_memory().unwrap()).unwrap();
        let host = SigningKey::random(&mut OsRng);
        let host_id = id_of(host.verifying_key());
        let a = rec("phone");
        e.add_device(a.clone()).unwrap();
        assert!(e.add_device(rec("phone")).is_err(), "names are unique");
        let l1 = e.device_list(&host, &host_id).unwrap();
        verify(
            host.verifying_key(),
            &device_list_message(&host_id, &l1.text),
            &l1.sig,
        )
        .unwrap();
        let body: ListBody = serde_json::from_str(&l1.text).unwrap();
        assert_eq!(body.devices.len(), 1);
        assert!(!body.devices[0].revoked);

        e.rename_device("phone", "pad").unwrap();
        assert!(e.active_device(&a.id).is_some());
        e.revoke_device("pad").unwrap();
        assert!(e.active_device(&a.id).is_none());
        let l2 = e.device_list(&host, &host_id).unwrap();
        let body2: ListBody = serde_json::from_str(&l2.text).unwrap();
        assert!(body2.devices[0].revoked);
        assert!(body2.version > body.version);
        assert!(e.revoke_device("pad").is_err());
        assert!(e.device_revoked(&a.id));
    }

    #[test]
    fn an_unfinished_pairing_is_taken_back() {
        let mut e = Engine::new(Config::default(), Store::open_in_memory().unwrap()).unwrap();
        // A new device: revoked again.
        let a = rec("phone");
        let prev = e.add_device(a.clone()).unwrap();
        assert!(prev.is_none());
        e.undo_add_device(&a, prev).unwrap();
        assert!(e.active_device(&a.id).is_none());
        // A device paired before: its earlier record comes back.
        let b = rec("pad");
        e.add_device(b.clone()).unwrap();
        let mut again = b.clone();
        again.name = "pad two".into();
        let prev = e.add_device(again.clone()).unwrap();
        assert_eq!(prev.as_ref().map(|d| d.name.as_str()), Some("pad"));
        e.undo_add_device(&again, prev.clone()).unwrap();
        assert_eq!(e.active_device(&b.id).unwrap().name, "pad");
        assert!(!e.device_revoked(&b.id));
        // Renamed meanwhile: still taken back, keeping the name.
        let c = rec("cam");
        let none = e.add_device(c.clone()).unwrap();
        e.rename_device(&c.id, "camera").unwrap();
        e.undo_add_device(&c, none).unwrap();
        assert!(e.active_device(&c.id).is_none());
        // The earlier name went to another device meanwhile: the current one is kept.
        let d = rec("tab");
        e.add_device(d.clone()).unwrap();
        let mut d2 = d.clone();
        d2.name = "tab two".into();
        d2.added_at += 1;
        let prev_d = e.add_device(d2.clone()).unwrap();
        let other = rec("other");
        e.add_device(other.clone()).unwrap();
        e.rename_device(&other.id, "tab").unwrap();
        e.undo_add_device(&d2, prev_d).unwrap();
        assert_eq!(e.active_device(&d.id).unwrap().name, "tab two");
        // Revoked meanwhile: the revocation stands.
        e.add_device(again.clone()).unwrap();
        e.revoke_device(&b.id).unwrap();
        e.undo_add_device(&again, prev).unwrap();
        assert!(e.active_device(&b.id).is_none());
    }
}
