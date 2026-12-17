//! What the engine keeps for Live Activities (docs/spec/08-notifications.md#live-activities):
//! the activities devices told it about with `liveactivity.token`, the ones it started by
//! push-to-start until their tokens arrive, and the session details their content is made
//! from. The sender is `crate::push::live`.

use denrei_proto::push::{Address, Purpose, Signed};
use denrei_proto::{Agent, CommandResult, SessionStatus, TurnState};
use serde_json::{Value, json};

use super::Engine;
use super::push::{MAX_ADDRESS_BODY, MAX_SAFE_INTEGER};
use crate::store::{FactRow, LiveRec, LiveStartRec};

/// The binding `app` of a Live Activity's update token.
pub const LIVE_APP: &str = "ios-liveactivity";
/// The slot of an activity's address is this, then the activity id.
pub const LIVE_SLOT: &str = "liveactivity:";
/// Most activities a device has on this host.
pub const MAX_LIVE_PER_DEVICE: usize = 16;
/// How long a push-to-start reference is kept, and accepted.
pub const LIVE_REF_LIFETIME: u64 = 3600;
/// iOS ends an activity after this long; the daemon forgets it then.
pub const LIVE_LIFETIME: u64 = 8 * 3600;
/// Activities the device ended, kept per device so that late tokens don't revive them.
const ENDED_KEPT: usize = 64;

/// Whether `a` can be an ActivityKit activity id as the protocol takes it.
pub fn valid_activity(a: &str) -> bool {
    (1..=64).contains(&a.len()) && a.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// A session as Live Activities see it; text masked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveSession {
    pub agent: Agent,
    pub label: Option<String>,
    /// The last component of the session's directory.
    pub dir: String,
    /// rc on, and the session active.
    pub rc: bool,
    pub turn: TurnState,
    pub turn_gen: i64,
    /// The approval open on devices, if any.
    pub approval: Option<i64>,
    /// Approvals not decided yet, on devices or at the PC.
    pub approvals_pending: bool,
    /// Instructions queued for the session.
    pub queued: usize,
}

impl Engine {
    /// Changes when the Live Activities kept, or what decides their content outside the
    /// sessions (preferences, revocations), change.
    pub fn watch_live(&self) -> tokio::sync::watch::Receiver<u64> {
        self.live_changes.subscribe()
    }

    pub(super) fn live_changed(&self) {
        self.live_changes.send_modify(|g| *g += 1);
    }

    /// The session details a Live Activity shows.
    pub fn live_session(&self, sid: &str) -> Option<LiveSession> {
        let s = self.sessions.get(sid)?;
        Some(LiveSession {
            agent: s.rec.agent,
            label: s.rec.label.as_deref().map(|l| self.redactor.text(l)),
            dir: self.masked_dir(&s.rec.cwd),
            rc: s.rec.rc && s.rec.status == SessionStatus::Active,
            turn: s.rec.turn,
            turn_gen: s.rec.turn_gen,
            approval: s.open_approval().and_then(|a| a.n),
            approvals_pending: s.open_or_handed_back() > 0,
            queued: s.queue.len(),
        })
    }

    /// The last component of a session's directory, masked: the whole path first (so that a
    /// rule matching the path covers its last component too), then that component alone.
    pub(super) fn masked_dir(&self, cwd: &str) -> String {
        let path = self.redactor.text(cwd);
        let last = std::path::Path::new(&path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.redactor.text(&last)
    }

    /// `text`, masked like everything that leaves the daemon.
    pub fn mask(&self, text: &str) -> String {
        self.redactor.text(text)
    }

    /// The Live Activities kept.
    pub fn live_activities(&self) -> Vec<LiveRec> {
        self.store.live_activities().unwrap_or_else(|e| {
            tracing::warn!(error = %e, "reading the Live Activities failed");
            Vec::new()
        })
    }

    /// The push-to-start references kept.
    pub fn live_starts(&self) -> Vec<LiveStartRec> {
        self.store.live_starts().unwrap_or_else(|e| {
            tracing::warn!(error = %e, "reading the Live Activity starts failed");
            Vec::new()
        })
    }

    /// Keeps a push-to-start reference before its push leaves. False if it couldn't be
    /// kept: the push isn't sent then.
    pub fn put_live_start(&mut self, rec: &LiveStartRec) -> bool {
        if !self.push_writable() {
            return false;
        }
        match self.store.put_live_start(rec) {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!(error = %e, "cannot keep a Live Activity start");
                false
            }
        }
    }

    /// A push-to-start that didn't leave.
    pub fn drop_live_start(&mut self, device_id: &str, ref_id: &str) {
        if !self.push_writable() {
            return;
        }
        if let Err(e) = self.store.drop_live_start(device_id, ref_id) {
            tracing::warn!(error = %e, "cannot drop a Live Activity start");
        }
    }

    /// What was pushed to an activity last, through its address `sig`.
    pub fn set_live_sent(&mut self, device_id: &str, activity: &str, sig: &str, sent: &str) {
        if !self.push_writable() {
            return;
        }
        if let Err(e) = self.store.set_live_sent(device_id, activity, sig, sent) {
            tracing::warn!(error = %e, "cannot keep what a Live Activity was sent");
        }
    }

    /// The gateway answered `410` for an activity's address.
    pub fn live_address_gone(&mut self, device_id: &str, activity: &str, sig: &str) {
        if !self.push_writable() {
            return;
        }
        if let Err(e) = self.store.live_address_gone(device_id, activity, sig) {
            tracing::warn!(error = %e, "cannot drop a Live Activity's address");
        }
    }

    /// An activity whose `end` went is kept as ended, so that no token (a newer one
    /// included: it is still the activity iOS ended) brings it back.
    pub fn forget_live_activity(&mut self, device_id: &str, activity: &str) {
        if !self.push_writable() {
            return;
        }
        let now = crate::util::now_secs();
        if let Err(e) = self
            .store
            .ended_live_activity(device_id, activity, now, ENDED_KEPT)
        {
            tracing::warn!(error = %e, "cannot forget a Live Activity");
        }
    }

    /// One Live Activity kept, if it is.
    pub fn live_activity(&self, device_id: &str, activity: &str) -> Option<LiveRec> {
        self.store
            .live_activity(device_id, activity)
            .unwrap_or_else(|e| {
                tracing::warn!(error = %e, "reading a Live Activity failed");
                None
            })
    }

    /// A device's Live Activities.
    pub fn live_activities_of(&self, device_id: &str) -> Vec<LiveRec> {
        self.store
            .live_activities_of(device_id)
            .unwrap_or_else(|e| {
                tracing::warn!(error = %e, "reading the Live Activities failed");
                Vec::new()
            })
    }

    /// The newest `limit` events of a session that decide what its Live Activities show,
    /// newest first.
    pub fn live_facts(&self, sid: &str, limit: usize) -> Vec<FactRow> {
        self.store.live_facts(sid, limit).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "reading a session's events failed");
            Vec::new()
        })
    }

    /// The sessions with an approval open on devices: id and number.
    pub fn live_open_approvals(&self) -> Vec<(String, i64)> {
        self.sessions
            .iter()
            .filter_map(|(sid, s)| Some((sid.clone(), s.open_approval()?.n?)))
            .collect()
    }

    /// A device paired anew: its activities' addresses are gone (what else is kept of them
    /// stays, so that a late token can't bring one back).
    pub(super) fn drop_device_live(&mut self, device_id: &str) {
        if let Err(e) = self.store.drop_device_live(device_id) {
            tracing::warn!(error = %e, "cannot forget a device's Live Activities");
        }
        self.live_changed();
    }

    /// Forgets activities iOS has ended by now, and references no longer accepted.
    pub fn prune_live(&mut self, now: u64) {
        if !self.push_writable() {
            return;
        }
        let r = self.store.prune_live(
            now.saturating_sub(LIVE_LIFETIME),
            now.saturating_sub(LIVE_REF_LIFETIME),
        );
        if let Err(e) = r {
            tracing::warn!(error = %e, "cannot forget old Live Activities");
        }
    }

    /// The activities of devices revoked since this was last called, with the addresses
    /// they had: each gets one `end`.
    pub fn take_live_withdrawals(&mut self) -> Vec<LiveRec> {
        std::mem::take(&mut self.live_withdrawals)
    }

    /// Before a device's push state goes: its activities, to end them.
    pub(super) fn withdraw_live(&mut self, device_id: &str) -> Vec<LiveRec> {
        self.live_activities_of(device_id)
            .into_iter()
            .filter(|a| a.address.is_some() && !a.ended)
            .collect()
    }

    /// `liveactivity.token` (docs/spec/05-protocol.md#live-activities).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn live_token(
        &mut self,
        id: &str,
        device_id: &str,
        activity: &str,
        sid: &str,
        address: &Value,
        reference: Option<&str>,
        now: u64,
    ) -> CommandResult {
        let err = |code: &str, msg: &str| CommandResult::err(id, code, msg);
        if !valid_activity(activity) {
            return err(
                "bad_request",
                "activity: 1 to 64 letters, digits and dashes",
            );
        }
        let known = self.live_activity(device_id, activity);
        // A reference for this device and session, made in the last hour, that no other
        // activity took.
        let fresh_ref = |e: &Self, r: &str| {
            e.live_starts().into_iter().any(|st| {
                st.device_id == device_id
                    && st.ref_id == r
                    && st.session_id == sid
                    && st.created_at + LIVE_REF_LIFETIME > now
                    && st.activity.as_deref().is_none_or(|a| a == activity)
            })
        };
        // Ended: no token brings it back, whatever its generation or the session's state.
        // A reference it brings is taken all the same, so it holds no room.
        if known.as_ref().is_some_and(|a| a.ended) {
            if let Some(r) = reference
                && fresh_ref(self, r)
                && let Err(e) = self.store.claim_live_start(device_id, r, activity)
            {
                tracing::warn!(error = %e, "cannot keep a Live Activity start");
            }
            return err("ended", "this Live Activity has ended");
        }
        // A new activity needs its session rc on; a known one takes new tokens whatever the
        // session does, so that its end can go to them.
        if !known.as_ref().is_some_and(|a| a.session_id == sid) {
            let Some(s) = self.sessions.get(sid) else {
                return err("no_session", "unknown session");
            };
            if !(s.rec.rc && s.rec.status == SessionStatus::Active) {
                return err("rc_off", "this session is not connected (rc is off)");
            }
        }
        let (Some(device), Some(host)) = (self.active_device(device_id), self.host_key()) else {
            return err("not_paired", "only paired devices have Live Activities");
        };
        if !self.push_writable() {
            return err("storage", "the denrei daemon is stopping");
        }
        let signed = serde_json::from_value::<Signed>(address.clone())
            .ok()
            .filter(|a| a.body.len() <= MAX_ADDRESS_BODY && a.sig.len() <= 128);
        let owner = denrei_proto::ids::parse_pub(&device.sign_key).ok();
        let opened = signed
            .as_ref()
            .and_then(|a| Address::open(a).ok())
            .filter(|a| {
                a.body.v == 1
                    && a.body.r#gen <= MAX_SAFE_INTEGER
                    && a.body.expires <= MAX_SAFE_INTEGER
                    && owner.is_some()
                    && a.binding.owner_key().ok() == owner
                    && a.sender_key().ok() == Some(host)
                    && a.body.purpose == Purpose::Peer
                    && a.binding.app == LIVE_APP
                    && a.valid_at(now)
            });
        let (Some(signed), Some(opened)) = (signed, opened) else {
            return err(
                "bad_request",
                "address: not a valid Live Activity address of this device for this host",
            );
        };
        let all = match self.store.live_activities_of(device_id) {
            Ok(all) => all,
            Err(e) => {
                tracing::warn!(error = %e, "reading the Live Activities failed");
                return err("storage", "the denrei daemon can't read its database");
            }
        };
        let held = all
            .iter()
            .find(|a| a.device_id == device_id && a.activity == activity);
        let generation = opened.body.r#gen;
        let ok = |generation: u64| {
            let mut r = CommandResult::ok(id, None);
            r.data = Some(json!({"activity": activity, "gen": generation}));
            r
        };
        if held.is_some_and(|h| h.session_id != sid) {
            return err("bad_request", "this activity shows another session");
        }
        // A reference is taken by one activity, which may send its token again.
        if let Some(r) = reference
            && !fresh_ref(self, r)
        {
            return err(
                "bad_ref",
                "this Live Activity's reference isn't known (any more)",
            );
        }
        // Room: its activities, and those started for it whose tokens haven't come (but
        // this one's).
        let live = all
            .iter()
            .filter(|a| a.device_id == device_id && !a.ended && a.created_at + LIVE_LIFETIME > now)
            .count();
        let waiting = self
            .live_starts()
            .iter()
            .filter(|st| {
                st.device_id == device_id
                    && st.activity.is_none()
                    && st.created_at + LIVE_REF_LIFETIME > now
                    && Some(st.ref_id.as_str()) != reference
            })
            .count();
        if held.is_none() && live + waiting >= MAX_LIVE_PER_DEVICE {
            return err(
                "limit",
                "this device has too many Live Activities on this Mac",
            );
        }
        // An older address changes nothing; the same one is acknowledged again (and one the
        // gateway dropped stays dropped).
        if let Some(h) = held
            && h.generation >= generation
        {
            if let Some(r) = reference
                && let Err(e) = self.store.claim_live_start(device_id, r, activity)
            {
                tracing::warn!(error = %e, "cannot keep a Live Activity start");
                return err("storage", "the denrei daemon can't write its database");
            }
            return ok(h.generation);
        }
        let rec = LiveRec {
            device_id: device_id.to_owned(),
            activity: activity.to_owned(),
            session_id: sid.to_owned(),
            address: Some(signed),
            generation,
            expires: opened.body.expires.min(opened.binding.expires),
            replaced: held.is_some_and(|h| h.replaced),
            ended: false,
            // Kept for its priority-10 budget; the new address gets the content at once, as
            // what was sent went to another address.
            sent: held.and_then(|h| h.sent.clone()),
            created_at: held.map_or(now, |h| h.created_at),
        };
        if let Err(e) = self.store.put_live_activity(&rec, reference) {
            tracing::warn!(error = %e, "cannot keep a Live Activity");
            return err("storage", "the denrei daemon can't write its database");
        }
        self.live_changed();
        ok(generation)
    }

    /// `liveactivity.end`: the activity ended on the device.
    pub(super) fn live_end(&mut self, id: &str, device_id: &str, activity: &str) -> CommandResult {
        if !valid_activity(activity) {
            return CommandResult::err(
                id,
                "bad_request",
                "activity: 1 to 64 letters, digits and dashes",
            );
        }
        if !self.push_writable() {
            return CommandResult::err(id, "storage", "the denrei daemon is stopping");
        }
        let now = crate::util::now_secs();
        if let Err(e) = self
            .store
            .end_live_activity(device_id, activity, now, ENDED_KEPT)
        {
            tracing::warn!(error = %e, "cannot forget a Live Activity");
            return CommandResult::err(id, "storage", "the denrei daemon can't write its database");
        }
        self.live_changed();
        CommandResult::ok(id, None)
    }
}
