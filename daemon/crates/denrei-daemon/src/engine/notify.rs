//! What the engine keeps for notifications (docs/spec/08-notifications.md): each device's
//! preferences, which channels are open in the foreground, and the session details an alert
//! is made from.

use std::collections::{HashMap, VecDeque};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Engine, Session, TurnState};
use crate::store::DeviceRec;
use denrei_proto::Agent;

/// When a device wants an alert for a finished turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TurnPref {
    Off,
    Device,
    All,
}

/// Quiet hours: from `start` up to `end`, minutes after local midnight, local being UTC
/// plus `utc_offset` seconds. Wraps past midnight when `start > end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quiet {
    pub start: u32,
    pub end: u32,
    pub utc_offset: i32,
}

impl Quiet {
    /// Whether Unix time `now` (seconds) falls in the window.
    pub fn contains(&self, now: u64) -> bool {
        if self.start == self.end {
            return false;
        }
        let local = now as i64 + i64::from(self.utc_offset);
        let minute = (local.rem_euclid(86_400) / 60) as u32;
        if self.start < self.end {
            (self.start..self.end).contains(&minute)
        } else {
            minute >= self.start || minute < self.end
        }
    }
}

/// A device's notification preferences, with the defaults of the spec.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushPrefs {
    pub approval: bool,
    pub question: bool,
    pub turn: TurnPref,
    pub connection: bool,
    pub problem: bool,
    pub quiet: Option<Quiet>,
    /// `off`, `minimal` or `standard`.
    pub live_activity: String,
    /// Whether the daemon may start a Live Activity for a session that needs the user.
    #[serde(default)]
    pub live_activity_start: bool,
}

impl Default for PushPrefs {
    fn default() -> Self {
        Self {
            approval: true,
            question: true,
            turn: TurnPref::Device,
            connection: false,
            problem: true,
            quiet: None,
            live_activity: "minimal".into(),
            live_activity_start: false,
        }
    }
}

impl PushPrefs {
    /// Reads preferences sent by a device: a missing field takes its default, and any value
    /// outside the spec's refuses the whole object. Fields it doesn't know are ignored.
    pub fn parse(v: &Value) -> Result<Self, String> {
        let o = v.as_object().ok_or("prefs: an object")?;
        let mut p = Self::default();
        let flag = |k: &str, into: &mut bool| -> Result<(), String> {
            match o.get(k) {
                None => Ok(()),
                Some(Value::Bool(b)) => {
                    *into = *b;
                    Ok(())
                }
                Some(_) => Err(format!("prefs.{k}: true or false")),
            }
        };
        flag("approval", &mut p.approval)?;
        flag("question", &mut p.question)?;
        flag("connection", &mut p.connection)?;
        flag("problem", &mut p.problem)?;
        flag("live_activity_start", &mut p.live_activity_start)?;
        if let Some(t) = o.get("turn") {
            p.turn = serde_json::from_value(t.clone())
                .map_err(|_| "prefs.turn: off, device or all".to_owned())?;
        }
        match o.get("quiet") {
            None | Some(Value::Null) => {}
            Some(q) => {
                let minute = |k: &str| {
                    q.get(k)
                        .and_then(Value::as_u64)
                        .filter(|m| *m < 1440)
                        .map(|m| m as u32)
                        .ok_or(format!("prefs.quiet.{k}: minutes, 0 to 1439"))
                };
                let utc_offset = q
                    .get("utc_offset")
                    .and_then(Value::as_i64)
                    .filter(|o| (-50_400..=50_400).contains(o))
                    .ok_or("prefs.quiet.utc_offset: seconds, -50400 to 50400")?;
                p.quiet = Some(Quiet {
                    start: minute("start")?,
                    end: minute("end")?,
                    utc_offset: utc_offset as i32,
                });
            }
        }
        if let Some(la) = o.get("live_activity") {
            match la.as_str() {
                Some(d @ ("off" | "minimal" | "standard")) => p.live_activity = d.to_owned(),
                _ => return Err("prefs.live_activity: off, minimal or standard".into()),
            }
        }
        Ok(p)
    }
}

/// An open channel: whose it is, and whether the app shows it in the foreground.
#[derive(Debug, Clone)]
pub(super) struct Channel {
    device: Option<String>,
    foreground: bool,
    /// The backlog was sent: only then is what the app shows current.
    caught_up: bool,
    /// It has a transport: a channel kept for resumption without one shows nothing.
    attached: bool,
}

/// What an alert needs to know about a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlertSession {
    pub agent: Agent,
    pub label: Option<String>,
    /// The last component of the session's directory.
    pub dir: String,
    pub rc: bool,
    pub rc_epoch: i64,
    pub turn_gen: i64,
    pub running: bool,
}

/// A paired device as alerts see it.
#[derive(Debug, Clone)]
pub struct AlertDevice {
    pub device: DeviceRec,
    pub prefs: PushPrefs,
}

/// How long a device must have had a channel in the foreground after an event for it to
/// count as shown there (docs/spec/08-notifications.md): leaving the foreground reaches the
/// daemon a moment late, and the app ignores events in between.
pub const SEEN_AFTER_MS: i64 = 3000;

/// Whether a device was shown an event on a channel in the foreground.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    Yes,
    No,
    /// In the foreground, not yet for `SEEN_AFTER_MS`: known at this time (ms).
    NotYet(i64),
}

/// A device's times in the foreground, as the daemon learns of them (ms).
#[derive(Debug, Default)]
struct Foreground {
    /// Since when it has had a channel in the foreground, if it does.
    since: Option<i64>,
    /// Its latest past times in the foreground: start, end.
    past: VecDeque<(i64, i64)>,
}

/// Past times in the foreground kept per device.
const PAST_KEPT: usize = 8;

#[derive(Default)]
pub(super) struct Channels {
    next: u64,
    open: HashMap<u64, Channel>,
    /// Per paired device.
    foreground: HashMap<String, Foreground>,
}

impl Engine {
    /// A channel opened, for a paired device or (`None`) a local client. Returns its id.
    /// It counts as in the foreground once it has caught up (`channel_caught_up`) and until
    /// `app.state` says otherwise.
    pub fn channel_opened(&mut self, device: Option<&str>) -> u64 {
        let was = device.is_some_and(|d| self.device_in_foreground(d));
        self.channels.next += 1;
        let id = self.channels.next;
        self.channels.open.insert(
            id,
            Channel {
                device: device.map(str::to_owned),
                foreground: true,
                caught_up: false,
                attached: true,
            },
        );
        self.note_foreground(device.map(str::to_owned), was);
        id
    }

    pub fn channel_closed(&mut self, id: u64) {
        let device = self.channels.open.get(&id).and_then(|c| c.device.clone());
        let was = device
            .as_deref()
            .is_some_and(|d| self.device_in_foreground(d));
        self.channels.open.remove(&id);
        self.note_foreground(device, was);
    }

    /// The channel's backlog was sent (`caught_up`).
    pub fn channel_caught_up(&mut self, id: u64) {
        let device = self.channels.open.get(&id).and_then(|c| c.device.clone());
        let was = device
            .as_deref()
            .is_some_and(|d| self.device_in_foreground(d));
        if let Some(c) = self.channels.open.get_mut(&id) {
            c.caught_up = true;
        }
        self.note_foreground(device, was);
    }

    /// Whether the channel has a transport now (it is kept for resumption without one).
    pub fn channel_attached(&mut self, id: u64, attached: bool) {
        let device = self.channels.open.get(&id).and_then(|c| c.device.clone());
        let was = device
            .as_deref()
            .is_some_and(|d| self.device_in_foreground(d));
        if let Some(c) = self.channels.open.get_mut(&id) {
            c.attached = attached;
        }
        self.note_foreground(device, was);
    }

    /// `app.state`: whether the app shows the channel in the foreground.
    pub fn channel_foreground(&mut self, id: u64, foreground: bool) {
        let device = self.channels.open.get(&id).and_then(|c| c.device.clone());
        let was = device
            .as_deref()
            .is_some_and(|d| self.device_in_foreground(d));
        if let Some(c) = self.channels.open.get_mut(&id) {
            c.foreground = foreground;
        }
        self.note_foreground(device, was);
    }

    /// Records when a device came to or left the foreground.
    fn note_foreground(&mut self, device: Option<String>, was: bool) {
        let Some(d) = device else {
            return;
        };
        let now_in = self.device_in_foreground(&d);
        if was == now_in || self.revoked_devices.contains(&d) {
            return;
        }
        let now = crate::util::now_ms();
        let f = self.channels.foreground.entry(d).or_default();
        if now_in {
            f.since = Some(now);
        } else if let Some(start) = f.since.take() {
            f.past.push_back((start, now));
            while f.past.len() > PAST_KEPT {
                f.past.pop_front();
            }
        }
    }

    /// A revoked device's time in the foreground no longer matters.
    pub(super) fn forget_foreground(&mut self, device: &str) {
        self.channels.foreground.remove(device);
    }

    /// Whether the device was shown an event that happened at `at` (ms) on a channel in the
    /// foreground: it had one there for `SEEN_AFTER_MS` or more after the event (or after
    /// it came to the foreground, if later), until `now`.
    pub fn device_saw(&self, device: &str, at: i64, now: i64) -> Seen {
        let Some(f) = self.channels.foreground.get(device) else {
            return Seen::No;
        };
        let long_enough = |start: i64, end: i64| end - start.max(at) >= SEEN_AFTER_MS;
        if f.past.iter().any(|&(start, end)| long_enough(start, end)) {
            return Seen::Yes;
        }
        match f.since {
            Some(start) if long_enough(start, now) => Seen::Yes,
            Some(start) => Seen::NotYet(start.max(at) + SEEN_AFTER_MS),
            None => Seen::No,
        }
    }

    /// Open channels, of devices and local clients.
    pub(super) fn channel_count(&self) -> usize {
        self.channels.open.len()
    }

    /// Whether a channel of `device` is open in the foreground.
    pub fn device_in_foreground(&self, device: &str) -> bool {
        self.channels.open.values().any(|c| {
            c.foreground && c.caught_up && c.attached && c.device.as_deref() == Some(device)
        })
    }

    /// The device's preferences (the defaults if it never sent any).
    pub fn push_prefs(&self, device: &str) -> PushPrefs {
        self.store
            .push_prefs(device)
            .ok()
            .flatten()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub(super) fn set_push_prefs(
        &mut self,
        device: &str,
        prefs: &Value,
    ) -> Result<PushPrefs, String> {
        let p = PushPrefs::parse(prefs)?;
        let text = serde_json::to_string(&p).map_err(|e| e.to_string())?;
        self.store
            .put_push_prefs(device, &text)
            .map_err(|e| format!("cannot store the preferences: {e}"))?;
        self.live_changed();
        Ok(p)
    }

    /// The paired devices alerts may go to, with their preferences.
    pub fn alert_devices(&self) -> Vec<AlertDevice> {
        self.devices()
            .unwrap_or_default()
            .into_iter()
            .filter(|d| d.revoked_at.is_none())
            .map(|d| AlertDevice {
                prefs: self.push_prefs(&d.id),
                device: d,
            })
            .collect()
    }

    /// The session details an alert carries; masked where they are text.
    pub fn alert_session(&self, sid: &str) -> Option<AlertSession> {
        let s: &Session = self.sessions.get(sid)?;
        Some(AlertSession {
            agent: s.rec.agent,
            label: s.rec.label.as_deref().map(|l| self.redactor.text(l)),
            dir: self.masked_dir(&s.rec.cwd),
            rc: s.rec.rc && s.rec.status == denrei_proto::SessionStatus::Active,
            rc_epoch: s.rec.rc_epoch,
            turn_gen: s.rec.turn_gen,
            running: matches!(s.rec.turn, TurnState::Running | TurnState::AwaitingApproval),
        })
    }

    /// The turn generation of each session, as events sent from now on start from.
    pub fn turn_gens(&self) -> Vec<(String, i64)> {
        self.sessions
            .iter()
            .map(|(id, s)| (id.clone(), s.rec.turn_gen))
            .collect()
    }

    /// Approval alerts sent and not yet withdrawn: `(device, session, n)`.
    pub fn alerts_shown(&self) -> Vec<(String, String, i64)> {
        self.store.alerts_shown().unwrap_or_else(|e| {
            tracing::warn!(error = %e, "reading the approval alerts shown failed");
            Vec::new()
        })
    }

    /// Withdrawals sent saying a device decided (`Store::alerts_withdrawn`).
    pub fn alerts_withdrawn(&self) -> Vec<(String, String, i64)> {
        self.store.alerts_withdrawn().unwrap_or_else(|e| {
            tracing::warn!(error = %e, "reading the withdrawals sent failed");
            Vec::new()
        })
    }

    /// Keeps that the withdrawal of `n` sent to a device said a device decided it, so a
    /// correction still follows after a restart.
    pub fn set_alert_withdrawn(&mut self, device: &str, sid: &str, n: i64) {
        if let Err(e) = self.store.set_alert_withdrawn(device, sid, n) {
            tracing::warn!(error = %e, "keeping a withdrawal sent failed");
        }
    }

    /// Keeps (`Some`) or forgets the approval alert shown on a device, for its withdrawal.
    /// False if that couldn't be stored.
    pub fn set_alert_shown(&mut self, device: &str, sid: &str, n: Option<i64>) -> bool {
        match self.store.set_alert_shown(device, sid, n) {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!(error = %e, "keeping an approval alert shown failed");
                false
            }
        }
    }

    /// The `approval.requested` event of each approval open on devices, from the log.
    pub fn open_approval_events(&self) -> Vec<denrei_proto::Event> {
        self.sessions
            .iter()
            .filter_map(|(sid, s)| {
                let n = s.open_approval()?.n?;
                self.store.approval_request(sid, n).ok().flatten()
            })
            .collect()
    }

    /// The events made while recovering from a restart, once.
    pub fn take_recovered_events(&mut self) -> Vec<denrei_proto::Event> {
        std::mem::take(&mut self.recovered)
    }

    /// The `approval.resolved` event of approval `n`, from the event log.
    pub fn approval_resolution(&self, sid: &str, n: i64) -> Option<denrei_proto::Event> {
        self.store.approval_resolution(sid, n).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "reading the event log failed");
            None
        })
    }

    /// The seq of the session's latest connection change.
    pub fn last_connection_seq(&self, sid: &str) -> Option<i64> {
        self.sessions.get(sid).map(|s| s.conn_seq)
    }

    /// Whether approval `n` of the session is still open and answerable from devices.
    pub fn approval_open(&self, sid: &str, n: i64) -> bool {
        self.sessions
            .get(sid)
            .is_some_and(|s| s.approvals.iter().any(|a| a.n == Some(n) && a.device_open))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_past_time_in_the_foreground_counts_from_the_event() {
        let mut e = Engine::new(
            crate::config::Config::default(),
            crate::store::Store::open_in_memory().unwrap(),
        )
        .unwrap();
        let f = e.channels.foreground.entry("phone".into()).or_default();
        f.past.push_back((1_000, 10_000));
        // Shown: 3 s or more in the foreground after the event.
        assert_eq!(e.device_saw("phone", 2_000, 20_000), Seen::Yes);
        assert_eq!(e.device_saw("phone", 0, 20_000), Seen::Yes);
        // Left less than 3 s after it, or before it.
        assert_eq!(e.device_saw("phone", 8_000, 20_000), Seen::No);
        assert_eq!(e.device_saw("phone", 11_000, 20_000), Seen::No);
    }
}
