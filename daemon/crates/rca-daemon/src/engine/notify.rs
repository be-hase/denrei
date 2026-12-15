//! What the engine keeps for notifications (docs/spec/08-notifications.md): each device's
//! preferences, which channels are open in the foreground, and the session details an alert
//! is made from.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Engine, Session, TurnState};
use crate::store::DeviceRec;
use rca_proto::Agent;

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
    pub live_activity: String,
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
                Some(d @ ("minimal" | "standard")) => p.live_activity = d.to_owned(),
                _ => return Err("prefs.live_activity: minimal or standard".into()),
            }
        }
        Ok(p)
    }
}

/// How long the end of a device's time in the foreground is kept.
const FOREGROUND_KEPT_MS: i64 = 10 * 60 * 1000;

/// An open channel: whose it is, and whether the app shows it in the foreground.
#[derive(Debug, Clone)]
pub(super) struct Channel {
    device: Option<String>,
    foreground: bool,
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

#[derive(Default)]
pub(super) struct Channels {
    next: u64,
    open: HashMap<u64, Channel>,
    /// Per device: when it last stopped having a channel in the foreground (ms).
    foreground_ended: HashMap<String, i64>,
}

impl Engine {
    /// A channel opened, for a paired device or (`None`) a local client. Returns its id.
    pub fn channel_opened(&mut self, device: Option<&str>) -> u64 {
        self.channels.next += 1;
        let id = self.channels.next;
        self.channels.open.insert(
            id,
            Channel {
                device: device.map(str::to_owned),
                foreground: true,
            },
        );
        id
    }

    pub fn channel_closed(&mut self, id: u64) {
        let device = self.channels.open.get(&id).and_then(|c| c.device.clone());
        let was = device
            .as_deref()
            .is_some_and(|d| self.device_in_foreground(d));
        self.channels.open.remove(&id);
        self.note_foreground_end(device, was);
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
        self.note_foreground_end(device, was);
    }

    fn note_foreground_end(&mut self, device: Option<String>, was: bool) {
        if let Some(d) = device
            && was
            && !self.device_in_foreground(&d)
        {
            let now = crate::util::now_ms();
            // Only events not yet read by the alert task are checked against it.
            self.channels
                .foreground_ended
                .retain(|_, end| now - *end < FOREGROUND_KEPT_MS);
            self.channels.foreground_ended.insert(d, now);
        }
    }

    /// Whether the device has had a channel in the foreground at any time since `at` (ms):
    /// it was shown what happened then on the channel, so no alert repeats it.
    pub fn device_seen_since(&self, device: &str, at: i64) -> bool {
        self.device_in_foreground(device)
            || self
                .channels
                .foreground_ended
                .get(device)
                .is_some_and(|end| *end >= at)
    }

    /// Open channels, of devices and local clients.
    pub(super) fn channel_count(&self) -> usize {
        self.channels.open.len()
    }

    /// Whether a channel of `device` is open in the foreground.
    pub fn device_in_foreground(&self, device: &str) -> bool {
        self.channels
            .open
            .values()
            .any(|c| c.foreground && c.device.as_deref() == Some(device))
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
        let dir = std::path::Path::new(&s.rec.cwd)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        Some(AlertSession {
            agent: s.rec.agent,
            label: s.rec.label.as_deref().map(|l| self.redactor.text(l)),
            dir: self.redactor.text(&dir),
            rc: s.rec.rc && s.rec.status == rca_proto::SessionStatus::Active,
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

    /// Keeps (`Some`) or forgets the approval alert shown on a device, for its withdrawal.
    pub fn set_alert_shown(&mut self, device: &str, sid: &str, n: Option<i64>) {
        if let Err(e) = self.store.set_alert_shown(device, sid, n) {
            tracing::warn!(error = %e, "keeping an approval alert shown failed");
        }
    }

    /// The `approval.resolved` event of approval `n`, from the event log.
    pub fn approval_resolution(&self, sid: &str, n: i64) -> Option<rca_proto::Event> {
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
