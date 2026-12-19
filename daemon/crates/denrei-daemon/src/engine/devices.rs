//! Paired devices and the host's discovery key
//! (docs/spec/06-security.md#local-listener-pairing-and-the-gateway).

use anyhow::{Context, bail};
use denrei_proto::Text;
use denrei_proto::ids::{b64, unb64};
use rand_core::{OsRng, RngCore};

use super::Engine;
use crate::store::{DeviceRec, StoreOp, UnpairNotice};
use crate::util::{now_ms, now_secs};

const DISCOVERY_KEY: &str = "discovery_key";
/// The epoch of the discovery key: each key that replaces one has a higher epoch.
const DISCOVERY_EPOCH: &str = "discovery_epoch";

/// The epoch of a key that replaces one of epoch `prev`: from the clock (ms since the Unix
/// epoch), so a key minted after the database was restored from a backup still lands above
/// any epoch a device has seen.
fn next_discovery_epoch(prev: u64) -> u64 {
    prev.saturating_add(1).max(now_ms().max(0) as u64)
}
const LOCAL_PORT: &str = "local_port";
/// A pairing whose answer isn't written yet: the device record and the one it replaced.
pub(super) const PENDING_ENROLLMENT: &str = "pending_enrollment";

/// Who ended a device's enrollment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Revoker {
    /// The user at the Mac (the menu, `denrei devices revoke`): the device is told, with a
    /// sealed `unpaired` (docs/spec/06-security.md#revocation).
    Mac,
    /// The device itself (`unpaired`): it isn't told again.
    Device,
}

/// Which side of a refused device channel was too old for the other
/// (docs/spec/05-protocol.md#versions-and-compatibility).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TooOld {
    /// denrei on the device: it speaks only revisions older than this daemon's oldest.
    Device,
    /// This Mac's denrei: the device speaks only revisions newer than this daemon's own.
    Mac,
}

impl TooOld {
    /// As the database and the control socket name it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Device => "device",
            Self::Mac => "mac",
        }
    }

    /// The line `denrei status` shows for a device `name` refused so, and `denrei doctor`
    /// after the check's name.
    pub fn describe(self, name: &str) -> String {
        let name = crate::util::printable(name);
        match self {
            Self::Device => format!(
                "{name} was refused: denrei there is too old for this Mac; update denrei on {name}"
            ),
            Self::Mac => format!(
                "{name} was refused: denrei for Mac is too old for denrei there; update denrei for Mac"
            ),
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "device" => Some(Self::Device),
            "mac" => Some(Self::Mac),
            _ => None,
        }
    }
}

/// A paired device last refused for its revisions: which enrollment, and which side was
/// too old.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outdated {
    pub added_at: i64,
    pub too_old: TooOld,
}

/// A device name as given, trimmed: 1 to 64 characters, none of them control characters
/// (names are shown in terminals).
pub fn check_device_name(name: &str) -> anyhow::Result<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        bail!(Text::bad_device_name());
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
        if self.revoked_devices.contains(id) {
            return None;
        }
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

    /// Takes a signaling message's id (docs/spec/05-protocol.md#signaling-messages): kept
    /// in the database until `until`, so a replay is refused after a restart too. `None`
    /// when too many are kept, or the database can't be read or written (the message is
    /// refused either way).
    pub fn take_signal_id(
        &mut self,
        id: &[u8; 16],
        until: u64,
        now: u64,
        max: usize,
    ) -> Option<bool> {
        if self.stopped || self.store_failed {
            return None;
        }
        match self.store.take_signal_id(id, until, now, max) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(error = %e, "cannot record a signaling message id");
                None
            }
        }
    }

    /// Changes whenever a device is added, taken back or revoked.
    pub fn device_epoch(&self) -> u64 {
        self.device_epoch
    }

    /// Cuts a device off until it is paired again or the daemon restarts: for a pairing that
    /// could not be taken back.
    fn block_device(&mut self, id: &str) {
        self.revoked_devices.insert(id.to_owned());
        self.device_epoch += 1;
    }

    /// Adds (or re-adds) a device. Returns the record it replaced, for `undo_add_device`.
    pub fn add_device(&mut self, mut rec: DeviceRec) -> anyhow::Result<Option<DeviceRec>> {
        anyhow::ensure!(!self.stopped, Text::daemon_stopping());
        rec.name = check_device_name(&rec.name)?;
        rec.model.retain(|c| !c.is_control());
        if self
            .devices()?
            .iter()
            .any(|d| d.name == rec.name && d.id != rec.id && d.revoked_at.is_none())
        {
            bail!(Text::name_taken(&rec.name));
        }
        let previous = self.devices()?.into_iter().find(|d| d.id == rec.id);
        self.store.put_device(&rec)?;
        self.revoked_devices.remove(&rec.id);
        self.device_epoch += 1;
        Ok(previous)
    }

    /// Adds a device for a pairing whose answer isn't written yet. If the daemon stops
    /// before `finish_enrollment`, the next start takes it back. `rec.added_at` is moved
    /// past the replaced record's, so each enrollment of a device has its own.
    pub fn enroll_device(&mut self, rec: &mut DeviceRec) -> anyhow::Result<Option<DeviceRec>> {
        // One that couldn't be taken back earlier goes first.
        self.recover_enrollment()
            .context("an earlier pairing can't be taken back")?;
        let previous = self.devices()?.into_iter().find(|d| d.id == rec.id);
        if let Some(p) = &previous {
            rec.added_at = rec.added_at.max(p.added_at + 1);
        }
        // Set only by a connection made with this enrollment (see `recover_enrollment`).
        rec.last_seen_at = None;
        self.store.set_meta(
            PENDING_ENROLLMENT,
            &serde_json::to_string(&(&*rec, &previous))?,
        )?;
        match self.add_device(rec.clone()) {
            Ok(p) => Ok(p),
            Err(e) => {
                self.finish_enrollment();
                Err(e)
            }
        }
    }

    /// The pairing was answered: the enrollment is final. The device's push addresses come
    /// later, over its channels or as sealed pushes, once it has the answer.
    pub fn confirm_enrollment(&mut self, added: &DeviceRec, now: u64) {
        // Remembered here too, in case the record below can't be cleared.
        self.answered_enrollment = Some((added.id.clone(), added.added_at));
        tracing::info!(device = %added.name, id = %added.id, "paired a device");
        if let Err(e) = self.keep_pairing_addresses(
            &added.id,
            &std::collections::BTreeMap::new(),
            now,
            PENDING_ENROLLMENT,
        ) {
            tracing::warn!(error = %e, "cannot finish a pairing's push state");
            self.finish_enrollment();
        }
    }

    /// The pairing was answered, or taken back.
    pub fn finish_enrollment(&mut self) {
        if let Err(e) = self.store.set_meta(PENDING_ENROLLMENT, "") {
            tracing::error!(error = %e, "cannot clear the pending enrollment");
        }
    }

    /// Takes back a pairing whose answer wasn't written. If that fails, the device is cut
    /// off and the pairing stays pending, to be taken back by the next enrollment or start.
    pub fn abandon_enrollment(&mut self, added: &DeviceRec, previous: Option<DeviceRec>) {
        match self.undo_add_device(added, previous) {
            Ok(()) => self.finish_enrollment(),
            Err(e) => {
                tracing::error!(error = %e, "cannot take back an unfinished pairing");
                self.block_device(&added.id);
            }
        }
    }

    /// Takes back a pairing a daemon didn't finish answering (at start, or before the next
    /// one). One known to be answered, or whose device has connected since, is kept.
    pub(super) fn recover_enrollment(&mut self) -> anyhow::Result<()> {
        let Some(text) = self
            .store
            .meta(PENDING_ENROLLMENT)?
            .filter(|t| !t.is_empty())
        else {
            return Ok(());
        };
        match serde_json::from_str::<(DeviceRec, Option<DeviceRec>)>(&text) {
            Ok((rec, previous)) => {
                // A paired record starts without `last_seen_at`: any is from a connection
                // made with this enrollment (whatever the clock did meanwhile).
                let answered = self.answered_enrollment == Some((rec.id.clone(), rec.added_at))
                    || self.devices()?.iter().any(|d| {
                        d.id == rec.id && d.added_at == rec.added_at && d.last_seen_at.is_some()
                    });
                if !answered {
                    tracing::warn!(
                        device = rec.name,
                        "taking back a pairing that was never answered"
                    );
                    self.undo_add_device(&rec, previous)?;
                }
            }
            Err(e) => tracing::error!(error = %e, "unreadable pending enrollment"),
        }
        self.finish_enrollment();
        Ok(())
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
        if current.revoked_at.is_some() {
            self.drop_push_state(&current.id);
        }
        if current.revoked_at.is_none() {
            // The earlier record is back: a block from a failed attempt is lifted.
            self.revoked_devices.remove(&current.id);
        }
        self.device_epoch += 1;
        Ok(())
    }

    /// Finds an active device by name or id.
    pub(crate) fn find_device(&self, which: &str) -> anyhow::Result<DeviceRec> {
        let all: Vec<DeviceRec> = self
            .devices()?
            .into_iter()
            .filter(|d| d.revoked_at.is_none())
            .collect();
        // An id is exact: it wins over a name that happens to equal it.
        if let Some(d) = all.iter().find(|d| d.id == which) {
            return Ok(d.clone());
        }
        let found: Vec<&DeviceRec> = all.iter().filter(|d| d.name == which).collect();
        match found.as_slice() {
            [d] => Ok((*d).clone()),
            [] => bail!("no paired device {which:?}"),
            _ => bail!("{which:?} names several devices; use the id"),
        }
    }

    /// The refused devices the database keeps, at start. Notes of enrollments that ended
    /// (revoked, or paired anew since) go.
    pub(super) fn load_outdated(&mut self) {
        let rows = match self.store.outdated_devices() {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(error = %e, "cannot read the devices refused for their revisions");
                return;
            }
        };
        // Without the devices, nothing is pruned: the notes are kept, and shown once they
        // can be read.
        let devices = match self.store.devices() {
            Ok(d) => d,
            Err(e) => {
                tracing::warn!(error = %e, "cannot read the devices for their notes");
                return;
            }
        };
        for (id, added_at, too_old) in rows {
            let current = !self.revoked_devices.contains(&id)
                && devices
                    .iter()
                    .any(|d| d.id == id && d.revoked_at.is_none() && d.added_at == added_at);
            match TooOld::parse(&too_old) {
                Some(too_old) if current => {
                    self.outdated.insert(id, Outdated { added_at, too_old });
                }
                _ => {
                    if let Err(e) = self.store.drop_outdated(&id) {
                        tracing::warn!(error = %e, "cannot drop a note of a refused device");
                    }
                }
            }
        }
    }

    /// A channel or a sealed command of paired device `id` was refused: one side is too old
    /// for the other. Kept, in the database too, for its current enrollment.
    pub fn note_outdated(&mut self, id: &str, too_old: TooOld) {
        let Some(d) = self.active_device(id) else {
            return;
        };
        let note = Outdated {
            added_at: d.added_at,
            too_old,
        };
        if self.outdated.get(id) == Some(&note) && !self.outdated_unsaved.contains(id) {
            return;
        }
        // After shutdown another daemon may own the database.
        if !self.stopped {
            match self.store.put_outdated(id, note.added_at, too_old.as_str()) {
                Ok(()) => {
                    self.outdated_unsaved.remove(id);
                }
                Err(e) => {
                    tracing::warn!(error = %e, "cannot store a note of a refused device");
                    // Tried again at the next refusal.
                    self.outdated_unsaved.insert(id.to_owned());
                }
            }
        }
        self.outdated.insert(id.to_owned(), note);
    }

    /// A channel of `id` was served: the device and this daemon speak a revision in common.
    pub fn clear_outdated(&mut self, id: &str) {
        let noted = self.outdated.remove(id).is_some();
        if (noted || self.outdated_unsaved.contains(id)) && !self.stopped {
            match self.store.drop_outdated(id) {
                Ok(()) => {
                    self.outdated_unsaved.remove(id);
                }
                Err(e) => {
                    tracing::warn!(error = %e, "cannot drop a note of a refused device");
                    // Tried again at its next channel.
                    self.outdated_unsaved.insert(id.to_owned());
                }
            }
        }
    }

    /// The paired devices last refused for their revisions, by their current name, with the
    /// side that was too old (for the Mac app's menu). Revoked devices, and those paired
    /// anew since, aren't listed.
    pub fn outdated_devices(&self) -> Vec<(String, TooOld)> {
        self.outdated
            .iter()
            .filter_map(|(id, o)| {
                let d = self.active_device(id)?;
                (d.added_at == o.added_at).then_some((d.name, o.too_old))
            })
            .collect()
    }

    /// A hook of `agent` came, run by a plugin of `version` (as its launcher gave it).
    /// `arrival` is the hook's place in the order hooks arrived in (`next_arrival`).
    pub fn plugin_hook(&mut self, agent: denrei_proto::Agent, version: Option<&str>, arrival: u64) {
        self.plugins.hook(agent, version, now_secs(), arrival);
    }

    /// What the latest hook of each agent's plugin reported, since the daemon started.
    pub fn plugins_seen(&self) -> Vec<crate::plugins::PluginSeen> {
        self.plugins.seen()
    }

    pub fn revoke_device(&mut self, which: &str) -> anyhow::Result<DeviceRec> {
        let d = self.find_device(which)?;
        self.revoke(d)
    }

    /// Revokes a device already looked up, at the Mac, and cuts it off.
    pub(crate) fn revoke(&mut self, d: DeviceRec) -> anyhow::Result<DeviceRec> {
        let d = self.revoke_as(d, Revoker::Mac)?;
        self.cut_off(&d.id);
        Ok(d)
    }

    /// The device unpaired itself, in enrollment `enrollment` (its `added_at`): revoked as at
    /// the Mac, without telling it. Returns the record and the device's app address as it
    /// was, for the acknowledgement. What it has open is cut off only with `cut_off`: a
    /// channel that carried the request first writes its answer, then calls
    /// [`Self::cut_off`].
    pub fn unpaired_by_device(
        &mut self,
        id: &str,
        enrollment: i64,
        cut_off: bool,
    ) -> anyhow::Result<(DeviceRec, Option<denrei_proto::push::Signed>)> {
        let d = self
            .active_device(id)
            .filter(|d| d.added_at == enrollment)
            .context("not the device's current enrollment")?;
        let address = self.device_address(id, "ios", now_secs());
        let d = self.revoke_as(d, Revoker::Device)?;
        if cut_off {
            self.cut_off(&d.id);
        }
        Ok((d, address))
    }

    /// Sets what ends a revoked device's connections, channels and internet attempts.
    pub fn set_cut_off(&mut self, f: super::CutOff) {
        self.cut_off = Some(f);
    }

    /// Ends what the revoked device `id` still has open, with the engine locked: a
    /// connection that passed its device check before the revocation is registered by now
    /// (see `link::Register`).
    pub fn cut_off(&self, id: &str) {
        if let Some(f) = &self.cut_off {
            f(id);
        }
    }

    /// Revokes a device: the work it asked for and that hasn't run is dropped, and its push
    /// state goes, all in one transaction. A revocation at the Mac keeps a notice to tell the
    /// device, with the address it needs, taken before the push state goes.
    pub(crate) fn revoke_as(&mut self, mut d: DeviceRec, by: Revoker) -> anyhow::Result<DeviceRec> {
        // After shutdown another daemon may own the database.
        anyhow::ensure!(!self.stopped, Text::daemon_stopping());
        anyhow::ensure!(
            !self.store_failed,
            "cannot revoke the device: the database failed"
        );
        let notice = match by {
            Revoker::Mac => self.unpair_notice(&d),
            Revoker::Device => None,
        };
        d.revoked_at = Some(now_ms());
        // The revoked device knows the discovery key: the others get a new one. Its push
        // state goes in the same transaction, so nothing issued for it can carry the new
        // key. The others get new addresses, which carry it.
        let mut key = [0u8; 32];
        OsRng.fill_bytes(&mut key);
        let epoch = next_discovery_epoch(self.stored_discovery_epoch()?).to_string();
        let live = self.withdraw_live(&d.id);
        // What it asked for and that hasn't run yet doesn't run: its queued instructions,
        // its launches still starting, and the first prompt of one bound but not yet
        // confirmed. Sessions it launched are the user's now. Its sealed results go with its
        // push state. All of it is stored with the revocation, in one transaction.
        self.discard_queued_from(&d.id, Text::sender_revoked());
        self.cancel_launches_of(&d.id, Text::sender_revoked());
        self.ops.push(StoreOp::RevokeDevice {
            device: Box::new(d.clone()),
            meta: vec![
                (DISCOVERY_KEY.to_owned(), b64(&key)),
                (DISCOVERY_EPOCH.to_owned(), epoch),
            ],
            notice: notice.map(Box::new),
        });
        self.commit();
        anyhow::ensure!(
            !self.store_failed,
            "cannot revoke the device: the database failed"
        );
        match by {
            Revoker::Mac => tracing::info!(device = %d.name, id = %d.id, "revoked a device"),
            Revoker::Device => {
                tracing::info!(device = %d.name, id = %d.id, "a device unpaired itself");
            }
        }
        self.revoked_devices.insert(d.id.clone());
        // Its note as a refused device went with the revocation's transaction.
        self.outdated.remove(&d.id);
        self.outdated_unsaved.remove(&d.id);
        self.give_up_uploads(&d.id);
        self.forget_foreground(&d.id);
        self.live_withdrawals.extend(live);
        self.live_changed();
        self.device_epoch += 1;
        self.push_changed();
        // Connected devices learn the new key at once.
        self.host_changes.send_modify(|g| *g += 1);
        Ok(d)
    }

    /// What telling `d` of its revocation needs: its app address, while it has one.
    fn unpair_notice(&self, d: &DeviceRec) -> Option<UnpairNotice> {
        let now = now_secs();
        let a = self
            .store
            .device_addresses(&d.id)
            .ok()?
            .into_iter()
            .find(|a| a.slot == "ios" && !a.gone && now < a.expires)?;
        Some(UnpairNotice {
            device_id: d.id.clone(),
            enrollment: d.added_at,
            box_key: d.box_key.clone(),
            address: a.address,
            expires: a.expires,
            attempts: 0,
            // Due at once.
            next_at: 0,
            last_at: 0,
        })
    }

    /// A device's record if its latest enrollment was revoked (and it isn't being paired
    /// anew): the device may still be told.
    pub fn revoked_record(&self, id: &str) -> Option<DeviceRec> {
        self.store
            .devices()
            .ok()?
            .into_iter()
            .find(|d| d.id == id && d.revoked_at.is_some())
    }

    /// The revocations still to be told to their devices.
    pub fn unpair_notices(&self) -> Vec<UnpairNotice> {
        self.store.unpair_notices().unwrap_or_else(|e| {
            tracing::warn!(error = %e, "cannot read the revocations to tell");
            Vec::new()
        })
    }

    /// Records a try of a revocation's notice.
    pub fn unpair_notice_tried(&mut self, n: &UnpairNotice) {
        if let Err(e) = self.store.unpair_notice_tried(
            &n.device_id,
            n.enrollment,
            n.attempts,
            n.next_at,
            n.last_at,
        ) {
            tracing::warn!(error = %e, "cannot record a notice of a revocation");
        }
    }

    /// The device acknowledged its revocation's notice, or it can't be told any more: the
    /// notice for `enrollment` goes. True if one was kept.
    pub fn drop_unpair_notice(&mut self, id: &str, enrollment: i64) -> bool {
        self.store
            .drop_unpair_notice(id, Some(enrollment))
            .unwrap_or_else(|e| {
                tracing::warn!(error = %e, "cannot drop the notice of a revocation");
                false
            })
    }

    pub fn rename_device(&mut self, which: &str, name: &str) -> anyhow::Result<()> {
        anyhow::ensure!(!self.stopped, Text::daemon_stopping());
        let name = check_device_name(name)?;
        let name = name.as_str();
        let mut d = self.find_device(which)?;
        if self
            .devices()?
            .iter()
            .any(|o| o.name == name && o.id != d.id && o.revoked_at.is_none())
        {
            bail!(Text::name_taken(name));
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

    /// The secret behind the local discovery tags, created on first use.
    pub fn discovery_key(&mut self) -> anyhow::Result<[u8; 32]> {
        Ok(self.discovery()?.0)
    }

    /// The discovery key with its epoch, which grows each time the key is replaced.
    /// Messages carry the two together: a device keeps the key of the highest epoch.
    pub fn discovery(&mut self) -> anyhow::Result<([u8; 32], u64)> {
        if let Some(v) = self.store.meta(DISCOVERY_KEY)?
            && let Ok(bytes) = unb64(&v)
            && let Ok(key) = <[u8; 32]>::try_from(bytes)
        {
            return Ok((key, self.stored_discovery_epoch()?.max(1)));
        }
        self.rotate_discovery_key()
    }

    /// The stored epoch: 1 for a key kept before epochs were, 0 before any key.
    fn stored_discovery_epoch(&self) -> anyhow::Result<u64> {
        match self.store.meta(DISCOVERY_EPOCH)? {
            Some(v) => v.parse().context("unreadable discovery epoch"),
            None => Ok(u64::from(self.store.meta(DISCOVERY_KEY)?.is_some())),
        }
    }

    /// The TCP port the local path last listened on, to listen on it again.
    pub fn last_local_port(&self) -> Option<u16> {
        self.store.meta(LOCAL_PORT).ok().flatten()?.parse().ok()
    }

    pub fn set_last_local_port(&mut self, port: u16) {
        if let Err(e) = self.store.set_meta(LOCAL_PORT, &port.to_string()) {
            tracing::warn!(error = %e, "cannot keep the local port");
        }
    }

    /// Replaces the discovery key, with the next epoch, so devices revoked so far can't
    /// recognize the host.
    pub fn rotate_discovery_key(&mut self) -> anyhow::Result<([u8; 32], u64)> {
        let mut key = [0u8; 32];
        OsRng.fill_bytes(&mut key);
        let epoch = next_discovery_epoch(self.stored_discovery_epoch()?);
        self.store.set_metas(&[
            (DISCOVERY_KEY, &b64(&key)),
            (DISCOVERY_EPOCH, &epoch.to_string()),
        ])?;
        Ok((key, epoch))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::store::Store;
    use denrei_proto::ids::{encode_id, id_of, pub_bytes};
    use p256::ecdsa::SigningKey;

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
    fn add_rename_revoke() {
        let mut e = Engine::new(Config::default(), Store::open_in_memory().unwrap()).unwrap();
        let a = rec("phone");
        e.add_device(a.clone()).unwrap();
        assert!(e.add_device(rec("phone")).is_err(), "names are unique");
        let before = now_ms() as u64;
        let key = e.discovery().unwrap();
        assert!(key.1 >= before, "an epoch from the clock");
        assert_eq!(e.discovery().unwrap(), key, "kept");

        e.rename_device("phone", "pad").unwrap();
        assert!(e.active_device(&a.id).is_some());
        e.revoke_device("pad").unwrap();
        assert!(e.active_device(&a.id).is_none());
        assert!(e.revoke_device("pad").is_err());
        assert!(e.device_revoked(&a.id));
        let new = e.discovery().unwrap();
        assert_ne!(new.0, key.0, "replaced on revocation");
        assert!(new.1 > key.1, "with a higher epoch");
    }

    #[test]
    fn a_new_discovery_epoch_is_above_the_last_and_the_clock() {
        let now = now_ms() as u64;
        // After a restore from an older backup: the clock lifts it above what devices hold.
        assert!(next_discovery_epoch(5) >= now);
        // An epoch ahead of the clock (it was set back): still one more.
        assert_eq!(next_discovery_epoch(now + 1_000_000), now + 1_000_001);
        assert_eq!(next_discovery_epoch(u64::MAX), u64::MAX);
    }

    #[test]
    fn a_pairing_left_unanswered_is_taken_back_at_start() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("denrei.db");
        let mut a = rec("phone");
        {
            let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
            e.enroll_device(&mut a).unwrap();
            assert!(e.active_device(&a.id).is_some());
            // The daemon stops before the answer is written.
        }
        let e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        assert!(e.active_device(&a.id).is_none());

        let mut b = rec("pad");
        let mut e = e;
        e.enroll_device(&mut b).unwrap();
        e.finish_enrollment();
        drop(e);
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        assert!(
            e.active_device(&b.id).is_some(),
            "an answered pairing stays"
        );

        // Answered, and the device connected, but the daemon stopped before recording it.
        let mut c = rec("cam");
        e.enroll_device(&mut c).unwrap();
        e.device_seen(&c.id);
        drop(e);
        let e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        assert!(
            e.active_device(&c.id).is_some(),
            "a pairing whose device connected stays"
        );
    }

    /// The note of a device refused for its revisions survives a restart, for its
    /// enrollment: a fitting channel, a revocation or a new pairing ends it.
    #[test]
    fn a_refused_device_is_noted_across_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("denrei.db");
        let open = || Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        let (mut a, mut b, mut c) = (rec("phone"), rec("pad"), rec("cam"));
        {
            let mut e = open();
            for d in [&mut a, &mut b, &mut c] {
                e.enroll_device(d).unwrap();
                e.finish_enrollment();
            }
            e.note_outdated(&a.id, TooOld::Device);
            e.note_outdated(&b.id, TooOld::Device);
            e.note_outdated(&b.id, TooOld::Mac);
            e.note_outdated(&c.id, TooOld::Mac);
            e.note_outdated("unknown", TooOld::Mac);
        }
        let mut e = open();
        let mut listed = e.outdated_devices();
        listed.sort_by(|x, y| x.0.cmp(&y.0));
        assert_eq!(
            listed,
            vec![
                ("cam".to_owned(), TooOld::Mac),
                ("pad".to_owned(), TooOld::Mac),
                ("phone".to_owned(), TooOld::Device),
            ]
        );
        assert_eq!(
            TooOld::Device.describe("phone"),
            "phone was refused: denrei there is too old for this Mac; update denrei on phone"
        );
        assert_eq!(TooOld::parse(TooOld::Mac.as_str()), Some(TooOld::Mac));
        // A fitting channel, a revocation, a new pairing.
        e.clear_outdated(&a.id);
        e.revoke_device(&b.id).unwrap();
        let mut again = c.clone();
        e.enroll_device(&mut again).unwrap();
        e.finish_enrollment();
        assert!(e.outdated_devices().is_empty());
        drop(e);
        let e = open();
        assert!(e.outdated_devices().is_empty());
        assert!(
            e.store.outdated_devices().unwrap().is_empty(),
            "notes of ended enrollments go at start"
        );
    }

    #[test]
    fn each_enrollment_of_a_device_is_its_own() {
        let mut e = Engine::new(Config::default(), Store::open_in_memory().unwrap()).unwrap();
        let mut a = rec("phone");
        e.enroll_device(&mut a).unwrap();
        e.finish_enrollment();
        let epoch = e.device_epoch();
        // Paired again within the same millisecond.
        let mut again = a.clone();
        e.enroll_device(&mut again).unwrap();
        e.finish_enrollment();
        assert!(again.added_at > a.added_at);
        assert_eq!(e.active_device(&a.id).unwrap().added_at, again.added_at);
        assert_ne!(e.device_epoch(), epoch);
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
