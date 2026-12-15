//! Alerts (docs/spec/08-notifications.md): which session events notify which devices, what
//! the sealed content says, and sending it as `alert` pushes within the rate limits.
//!
//! A task follows the engine's events. [`Planner`] turns them into alerts queued per device
//! and per collapse id, and [`run`] sends each when it is due, after checking again, with
//! the engine locked, that it is still wanted and still true.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use rca_proto::{Agent, ApprovalResolution, Event, EventBody, Origin, PromptState, TurnState};
use serde_json::{Value, json};
use sha2::Digest;
use tokio::sync::broadcast::error::RecvError;

use super::{AlertShape, PushService, SendFailure, random_id};
use crate::engine::{AlertSession, Engine, PushPrefs, TurnPref};
use crate::store::DeviceRec;
use crate::util::truncate_chars;

/// At most one alert per session and collapse id this often, to each device.
const COALESCE: u64 = 10;
/// At most this many alerts per device per hour.
const HOURLY: usize = 60;
const HOUR: u64 = 3600;
/// Longest `body`, in characters.
const MAX_BODY: usize = 200;
/// Message text in a shortened `event`, in characters.
const SHORT_TEXT: usize = 300;
/// Expiry of an alert push, from when it is sent.
const ALERT_EXPIRES_IN: u64 = 480;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum AlertKind {
    Approval,
    /// An approval that was alerted was resolved: the withdrawal.
    Resolved,
    Question,
    Turn,
    Connection,
    Problem,
}

impl AlertKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Approval => "approval",
            Self::Resolved => "approval.resolved",
            Self::Question => "question",
            Self::Turn => "turn",
            Self::Connection => "connection",
            Self::Problem => "problem",
        }
    }

    /// The collapse id's prefix: alerts sharing it replace each other.
    fn collapse(self) -> &'static str {
        match self {
            Self::Approval | Self::Resolved => "appr",
            Self::Question | Self::Turn => "turn",
            Self::Connection => "conn",
            Self::Problem => "warn",
        }
    }

    /// Interruption level and priority, outside quiet hours.
    fn shape(self) -> (&'static str, u8) {
        match self {
            Self::Approval => ("time-sensitive", 10),
            Self::Question | Self::Problem => ("active", 10),
            Self::Turn | Self::Connection => ("active", 5),
            Self::Resolved => ("passive", 5),
        }
    }
}

/// An event that may alert.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Trigger {
    pub kind: AlertKind,
    /// The event, as the event log has it.
    pub event: Event,
    /// The session's turn generation when it happened (question and turn alerts).
    pub turn_gen: i64,
    /// A turn alert: the turn was started from a device.
    pub device_turn: bool,
}

impl Trigger {
    fn sid(&self) -> &str {
        &self.event.s
    }

    /// The approval number of an approval or its withdrawal.
    fn n(&self) -> Option<i64> {
        match &self.event.body {
            EventBody::ApprovalRequested { n, .. } | EventBody::ApprovalResolved { n, .. } => {
                Some(*n)
            }
            _ => None,
        }
    }

    /// Whether the device's preferences want this alert. Withdrawals always go to a device
    /// that was shown the approval.
    fn wanted(&self, prefs: &PushPrefs) -> bool {
        match self.kind {
            AlertKind::Approval => prefs.approval,
            AlertKind::Resolved => true,
            AlertKind::Question => prefs.question,
            AlertKind::Turn => match prefs.turn {
                TurnPref::Off => false,
                TurnPref::Device => self.device_turn,
                TurnPref::All => true,
            },
            AlertKind::Connection => prefs.connection,
            AlertKind::Problem => prefs.problem,
        }
    }
}

/// Per session: the turn being followed, to tell a question from a finished turn.
#[derive(Debug, Default)]
struct TurnWatch {
    /// The final reply of the current turn, and whether it asked a question.
    final_reply: Option<(Event, bool)>,
    /// A question or turn alert was made since the turn started.
    alerted: bool,
}

/// The queue of one session and collapse id, to one device.
#[derive(Debug, Default)]
struct Slot {
    pending: Option<Trigger>,
    due: u64,
    last_sent: Option<u64>,
    /// The approval the device was last sent, until its withdrawal is sent.
    shown: Option<i64>,
}

#[derive(Debug, Default)]
struct DeviceQueue {
    slots: HashMap<(String, &'static str), Slot>,
    /// When alerts were sent in the last hour.
    sent: VecDeque<u64>,
}

/// Which events alert, and when each device's alerts are due. Pure: times are passed in.
#[derive(Debug, Default)]
pub(crate) struct Planner {
    watch: HashMap<String, TurnWatch>,
    devices: HashMap<String, DeviceQueue>,
}

/// Whether a final reply asks a question.
pub(crate) fn asks(text: &str) -> bool {
    let t = text.trim_end();
    t.ends_with('?') || t.ends_with('？')
}

impl Planner {
    /// The alert an event makes, if any (before preferences). `rc` is whether the session
    /// is rc on; approvals, questions and finished turns alert only then.
    pub fn observe(&mut self, ev: &Event, rc: bool, turn_gen: i64) -> Option<Trigger> {
        let trigger = |kind, device_turn| {
            Some(Trigger {
                kind,
                event: ev.clone(),
                turn_gen,
                device_turn,
            })
        };
        let watch = self.watch.entry(ev.s.clone()).or_default();
        match &ev.body {
            EventBody::ApprovalRequested { .. } if rc => trigger(AlertKind::Approval, false),
            EventBody::ApprovalResolved { .. } => trigger(AlertKind::Resolved, false),
            EventBody::TurnUpdated {
                state: TurnState::Running,
                ..
            } => {
                *watch = TurnWatch::default();
                None
            }
            EventBody::MessageAssistant {
                is_final: true,
                markdown,
            } => {
                let question = asks(markdown);
                watch.final_reply = Some((ev.clone(), question));
                if question && rc {
                    watch.alerted = true;
                    return trigger(AlertKind::Question, false);
                }
                None
            }
            EventBody::TurnUpdated {
                state: TurnState::Idle,
                origin,
                ..
            } => {
                let reply = watch.final_reply.take();
                match reply {
                    Some((reply, false)) if rc && !watch.alerted => {
                        watch.alerted = true;
                        Some(Trigger {
                            kind: AlertKind::Turn,
                            event: reply,
                            turn_gen,
                            device_turn: *origin == Origin::Device,
                        })
                    }
                    _ => None,
                }
            }
            EventBody::Notice { code, .. } if code == "agent.idle_prompt" => {
                // Waiting for input after a question or finished turn already alerted
                // says nothing new.
                if rc && !watch.alerted {
                    watch.alerted = true;
                    return trigger(AlertKind::Question, false);
                }
                None
            }
            EventBody::Notice { code, .. } if code == "session.unsafe_mode" => {
                trigger(AlertKind::Problem, false)
            }
            EventBody::PromptState {
                state: PromptState::Unknown,
                ..
            } => trigger(AlertKind::Problem, false),
            EventBody::SessionConnected { .. } | EventBody::SessionDisconnected { .. } => {
                trigger(AlertKind::Connection, false)
            }
            _ => None,
        }
    }

    /// Queues an alert to a device whose preferences want it. A withdrawal goes only to
    /// devices shown the approval, and cancels the approval if it hasn't left yet.
    pub fn enqueue(&mut self, device: &str, t: &Trigger, now: u64) {
        let key = (t.sid().to_owned(), t.kind.collapse());
        let q = self.devices.entry(device.to_owned()).or_default();
        if t.kind == AlertKind::Resolved {
            let Some(slot) = q.slots.get_mut(&key) else {
                return;
            };
            let n = t.n();
            match slot.pending.as_ref().map(|p| (p.kind, p.n())) {
                // Resolved before its alert left: neither is sent.
                Some((AlertKind::Approval, m)) if m == n => {
                    slot.pending = None;
                    return;
                }
                // A newer approval replaces the notification anyway.
                Some((AlertKind::Approval, m)) if m > n => return,
                _ => {}
            }
            if slot.shown != n {
                return;
            }
        }
        let slot = q.slots.entry(key).or_default();
        slot.due = slot.last_sent.map_or(now, |at| (at + COALESCE).max(now));
        slot.pending = Some(t.clone());
    }

    /// When the next alert is due.
    pub fn next_due(&self) -> Option<u64> {
        self.devices
            .values()
            .flat_map(|q| q.slots.values())
            .filter(|s| s.pending.is_some())
            .map(|s| s.due)
            .min()
    }

    /// Takes the alerts due by `now`, oldest first.
    pub fn take_due(&mut self, now: u64) -> Vec<(String, Trigger)> {
        let mut out = Vec::new();
        for (device, q) in &mut self.devices {
            for slot in q.slots.values_mut() {
                if slot.due <= now
                    && let Some(t) = slot.pending.take()
                {
                    out.push((slot.due, device.clone(), t));
                }
            }
        }
        out.sort_by_key(|(due, _, t)| (*due, t.event.seq));
        out.into_iter().map(|(_, d, t)| (d, t)).collect()
    }

    /// Whether the device had its hourly share of alerts.
    pub fn over_limit(&mut self, device: &str, now: u64) -> bool {
        let q = self.devices.entry(device.to_owned()).or_default();
        while q.sent.front().is_some_and(|at| at + HOUR <= now) {
            q.sent.pop_front();
        }
        q.sent.len() >= HOURLY
    }

    /// The alert left.
    pub fn sent(&mut self, device: &str, t: &Trigger, now: u64) {
        let q = self.devices.entry(device.to_owned()).or_default();
        q.sent.push_back(now);
        let slot = q
            .slots
            .entry((t.sid().to_owned(), t.kind.collapse()))
            .or_default();
        slot.last_sent = Some(now);
        match t.kind {
            AlertKind::Approval => slot.shown = t.n(),
            AlertKind::Resolved => slot.shown = None,
            _ => {}
        }
    }

    /// The gateway holds pushes to the device until `until`: the alert waits, unless a
    /// newer one for the same collapse id came meanwhile.
    pub fn hold(&mut self, device: &str, t: Trigger, until: u64) {
        let q = self.devices.entry(device.to_owned()).or_default();
        let slot = q
            .slots
            .entry((t.sid().to_owned(), t.kind.collapse()))
            .or_default();
        if slot.pending.is_none() {
            slot.pending = Some(t);
        }
        slot.due = slot.due.max(until);
    }

    /// Drops what is kept for devices no longer paired.
    pub fn retain_devices(&mut self, keep: impl Fn(&str) -> bool) {
        self.devices.retain(|d, _| keep(d));
    }

    /// Drops what is kept for a session that was removed.
    pub fn forget_session(&mut self, sid: &str) {
        self.watch.remove(sid);
        for q in self.devices.values_mut() {
            q.slots.retain(|(s, _), _| s != sid);
        }
    }
}

/// `<s>` of the collapse ids and the thread id: SHA-256 over the host id (base64url text)
/// and the session id, first 16 bytes, base32 (lowercase, no padding).
pub(crate) fn session_tag(host_id: &str, sid: &str) -> String {
    let mut h = sha2::Sha256::new();
    h.update(host_id.as_bytes());
    h.update(sid.as_bytes());
    base32(&h.finalize()[..16])
}

fn base32(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut out = String::new();
    let (mut acc, mut bits) = (0u32, 0u32);
    for b in bytes {
        acc = (acc << 8) | u32::from(*b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[((acc >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((acc << (5 - bits)) & 31) as usize] as char);
    }
    out
}

fn agent_name(a: Agent) -> &'static str {
    match a {
        Agent::Claude => "Claude",
        Agent::Codex => "Codex",
    }
}

/// One line: whitespace runs become a single space.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Title and body of an alert.
fn compose(t: &Trigger, s: &AlertSession) -> (String, String) {
    let name = if !s.dir.is_empty() {
        s.dir.clone()
    } else {
        s.label.clone().unwrap_or_else(|| "a session".into())
    };
    let who = format!("{} · {name}", agent_name(s.agent));
    let (title, body) = match (&t.kind, &t.event.body) {
        (AlertKind::Approval, EventBody::ApprovalRequested { tool, summary, .. }) => {
            let body = if summary.is_empty() || summary.starts_with(tool.as_str()) {
                if summary.is_empty() {
                    tool.clone()
                } else {
                    summary.clone()
                }
            } else {
                format!("{tool}: {summary}")
            };
            (format!("{who} needs approval"), body)
        }
        (AlertKind::Resolved, EventBody::ApprovalResolved { decision, by, .. }) => {
            let from = |verb: &str| match by {
                Some(d) => format!("{verb} from {d}"),
                None => verb.to_owned(),
            };
            let body = match decision {
                ApprovalResolution::Allow | ApprovalResolution::AllowSession => from("Allowed"),
                ApprovalResolution::Deny => from("Denied"),
                ApprovalResolution::Pc => "Answered at the Mac".into(),
                ApprovalResolution::HandedBack => "Answer it at the Mac".into(),
                ApprovalResolution::Expired => "No longer waiting".into(),
            };
            (who, body)
        }
        (AlertKind::Question, EventBody::MessageAssistant { markdown, .. }) => {
            (format!("{who} asks"), markdown.clone())
        }
        (AlertKind::Question, EventBody::Notice { text, .. }) => {
            (format!("{who} is waiting for you"), text.clone())
        }
        (AlertKind::Turn, EventBody::MessageAssistant { markdown, .. }) => {
            (format!("{who} finished"), markdown.clone())
        }
        (AlertKind::Connection, EventBody::SessionConnected { .. }) => (
            format!("{who} connected"),
            s.label
                .clone()
                .unwrap_or_else(|| "Remote control is on".into()),
        ),
        (AlertKind::Connection, EventBody::SessionDisconnected { reason, .. }) => {
            (format!("{who} disconnected"), reason.clone())
        }
        (AlertKind::Problem, EventBody::PromptState { reason, .. }) => (
            format!("{who}: a message may not have arrived"),
            reason
                .clone()
                .unwrap_or_else(|| "Check the session at the Mac".into()),
        ),
        (AlertKind::Problem, EventBody::Notice { text, .. }) => (who, text.clone()),
        _ => (who, String::new()),
    };
    (title, truncate_chars(&one_line(&body), MAX_BODY))
}

/// The sealed content of an alert (docs/spec/08-notifications.md#alert-content), shortened
/// by `step` (0 is whole; see [`MAX_STEP`]).
pub(crate) fn content(t: &Trigger, s: &AlertSession, level: &str, step: u8) -> Value {
    let (title, body) = compose(t, s);
    let mut event = serde_json::to_value(&t.event).unwrap_or(Value::Null);
    let mut complete = matches!(
        t.event.body,
        EventBody::ApprovalRequested {
            displayable: true,
            ..
        }
    );
    if let Some(o) = event.as_object_mut() {
        if step >= 1 {
            o.remove("diff");
        }
        if step >= 2 && t.kind == AlertKind::Approval {
            o.insert("input".into(), json!({}));
            o.remove("command");
            complete = false;
        }
        if step >= 3 {
            for k in ["markdown", "text", "summary"] {
                if let Some(Value::String(text)) = o.get_mut(k) {
                    *text = truncate_chars(text, SHORT_TEXT);
                }
            }
        }
    }
    let mut v = json!({
        "t": "alert",
        "id": random_id(),
        "kind": t.kind.as_str(),
        "s": t.sid(),
        "agent": s.agent.as_str(),
        "dir": s.dir,
        "level": level,
        "title": title,
        "body": body,
        "epoch": s.rc_epoch,
        "gen": s.turn_gen,
        "running": s.running,
    });
    if let Some(label) = &s.label {
        v["label"] = json!(label);
    }
    if step < MAX_STEP {
        v["event"] = event;
    }
    if t.kind == AlertKind::Approval {
        v["complete"] = json!(complete && step < 2);
    }
    v
}

/// The last shortening: the event is dropped.
pub(crate) const MAX_STEP: u8 = 4;

/// Whether the alert is still true: an approval still open on devices, a question or
/// finished turn not replaced by a newer turn.
fn still_true(e: &Engine, t: &Trigger) -> bool {
    match t.kind {
        AlertKind::Approval => t.n().is_some_and(|n| e.approval_open(t.sid(), n)),
        AlertKind::Question | AlertKind::Turn => e
            .alert_session(t.sid())
            .is_some_and(|s| s.turn_gen == t.turn_gen),
        _ => true,
    }
}

/// Whether the alert may go to the device now: wanted, the device not looking at the app,
/// and still true. A withdrawal goes even to a device in the foreground: it corrects a
/// notification already shown.
fn may_send(e: &Engine, device: &str, prefs: &PushPrefs, t: &Trigger) -> bool {
    t.wanted(prefs)
        && (t.kind == AlertKind::Resolved || !e.device_in_foreground(device))
        && still_true(e, t)
}

enum Outcome {
    Sent,
    Held(u64),
    Dropped,
}

impl PushService {
    /// Sends one alert to a device, if it may still go.
    async fn send_alert(&self, device: &DeviceRec, t: &Trigger) -> Outcome {
        let now = self.now();
        let Some(host) = self.0.keys.as_ref().map(|k| k.id_text()) else {
            return Outcome::Dropped;
        };
        let (to, session, prefs) = {
            let e = self.engine();
            let prefs = e.push_prefs(&device.id);
            if !may_send(&e, &device.id, &prefs, t) {
                return Outcome::Dropped;
            }
            let Some(session) = e.alert_session(t.sid()) else {
                return Outcome::Dropped;
            };
            match self.recipient_in(&e, device) {
                Ok(to) => (to, session, prefs),
                Err(_) => return Outcome::Dropped,
            }
        };
        let quiet = prefs.quiet.is_some_and(|q| q.contains(now));
        let (level, priority) = match t.kind.shape() {
            (_, p) if quiet => ("passive", p),
            shape => shape,
        };
        let tag = session_tag(&host, t.sid());
        let shape = AlertShape {
            collapse: format!("{}:{tag}", t.kind.collapse()),
            thread: tag,
            level,
            priority,
        };
        let mut expires = now + ALERT_EXPIRES_IN;
        if let EventBody::ApprovalRequested { wait_until, .. } = &t.event.body {
            expires = expires.min((*wait_until / 1000).max(0) as u64);
        }
        let mut prepared = None;
        for step in 0..=MAX_STEP {
            let msg = content(t, &session, level, step);
            match self.prepare_alert(&to, &msg, &shape, expires) {
                Ok(p) => {
                    prepared = Some(p);
                    break;
                }
                Err(SendFailure::TooLarge) => continue,
                Err(e) => {
                    tracing::warn!(device = device.name, error = ?e, "cannot prepare an alert");
                    return Outcome::Dropped;
                }
            }
        }
        let Some(prepared) = prepared else {
            tracing::warn!(device = device.name, "an alert didn't fit a push");
            return Outcome::Dropped;
        };
        let still = |e: &Engine| {
            self.same_enrollment(e, device) && may_send(e, &device.id, &e.push_prefs(&device.id), t)
        };
        match self.post_if(&to, prepared, still).await {
            Ok(()) => Outcome::Sent,
            Err(SendFailure::RateLimited(after)) => Outcome::Held(self.now() + after),
            Err(SendFailure::NotPaired) => Outcome::Dropped,
            Err(e) => {
                tracing::info!(device = device.name, kind = t.kind.as_str(), error = ?e, "an alert wasn't sent");
                Outcome::Dropped
            }
        }
    }
}

/// Follows the engine's events and sends the alerts they make, until the engine stops.
pub(crate) async fn run(push: PushService) {
    let mut events = push.engine().subscribe();
    let mut planner = Planner::default();
    loop {
        let wait = planner
            .next_due()
            .map(|due| Duration::from_secs(due.saturating_sub(push.now())));
        let ev = tokio::select! {
            r = events.recv() => Some(r),
            () = async {
                match wait {
                    Some(w) => tokio::time::sleep(w).await,
                    None => std::future::pending().await,
                }
            } => None,
        };
        match ev {
            Some(Ok(ev)) => observe(&push, &mut planner, &ev),
            Some(Err(RecvError::Lagged(n))) => {
                tracing::warn!(missed = n, "alerts missed events");
            }
            Some(Err(RecvError::Closed)) => return,
            None => {}
        }
        let now = push.now();
        for (device_id, t) in planner.take_due(now) {
            let Some(device) = push.engine().active_device(&device_id) else {
                continue;
            };
            if planner.over_limit(&device_id, now) {
                tracing::warn!(
                    device = device.name,
                    kind = t.kind.as_str(),
                    "dropped an alert: the device had {HOURLY} this hour"
                );
                continue;
            }
            match push.send_alert(&device, &t).await {
                Outcome::Sent => planner.sent(&device_id, &t, push.now()),
                Outcome::Held(until) => planner.hold(&device_id, t, until),
                Outcome::Dropped => {}
            }
        }
    }
}

/// Queues the alert an event makes to each device that wants it.
fn observe(push: &PushService, planner: &mut Planner, ev: &Event) {
    if ev.s.is_empty() {
        return;
    }
    let session = push.engine().alert_session(&ev.s);
    let Some(session) = session else {
        planner.forget_session(&ev.s);
        return;
    };
    let Some(t) = planner.observe(ev, session.rc, session.turn_gen) else {
        return;
    };
    let devices = push.engine().alert_devices();
    planner.retain_devices(|d| devices.iter().any(|a| a.device.id == d));
    let now = push.now();
    for d in devices {
        if t.wanted(&d.prefs) {
            planner.enqueue(&d.device.id, &t, now);
        }
    }
}

#[cfg(test)]
mod tests;
