//! Alerts (docs/spec/08-notifications.md): which session events notify which devices, what
//! the sealed content says, and sending it as `alert` pushes within the rate limits.
//!
//! A task follows the engine's events. [`Planner`] turns them into alerts queued per device
//! and per collapse id, and [`run`] sends each when it is due, after checking again, with
//! the engine locked, that it is still wanted and still true.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use denrei_proto::{Agent, ApprovalResolution, Event, EventBody, Origin, PromptState, TurnState};
use serde_json::{Value, json};
use sha2::Digest;
use tokio::sync::broadcast::error::{RecvError, TryRecvError};

use super::{AlertShape, PushService, SendFailure, random_id};
use crate::engine::{AlertSession, Engine, PushPrefs, Seen, TurnPref};
use crate::store::DeviceRec;
use crate::util::truncate_chars;

/// At most one alert per session and collapse id this often, to each device.
const COALESCE: u64 = 10;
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
    /// The turn generation the event belongs to (question and turn alerts).
    pub turn_gen: i64,
    /// A turn alert: the turn was started from a device.
    pub device_turn: bool,
    /// A question made by `agent.idle_prompt` after a turn alert of the same turn: whether
    /// that turn was started from a device. Devices that wanted the turn alert don't get it.
    pub after_turn: Option<bool>,
    /// Sends that didn't reach the gateway so far.
    pub attempts: u8,
}

impl Trigger {
    fn new(kind: AlertKind, event: Event, turn_gen: i64) -> Self {
        Self {
            kind,
            event,
            turn_gen,
            device_turn: false,
            after_turn: None,
            attempts: 0,
        }
    }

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
        let turn = |device_turn: bool| match prefs.turn {
            TurnPref::Off => false,
            TurnPref::Device => device_turn,
            TurnPref::All => true,
        };
        match self.kind {
            AlertKind::Approval => prefs.approval,
            AlertKind::Resolved => true,
            AlertKind::Question => prefs.question && !self.after_turn.is_some_and(turn),
            AlertKind::Turn => turn(self.device_turn),
            AlertKind::Connection => prefs.connection,
            AlertKind::Problem => prefs.problem,
        }
    }
}

/// Per session: the turn being followed, to tell a question from a finished turn.
#[derive(Debug, Default)]
struct TurnWatch {
    /// The generation of the turn the events now read belong to; `None` when not known
    /// (events were missed) until the next turn update.
    gen_: Option<i64>,
    /// The final reply of the current turn, and whether it asked a question.
    final_reply: Option<(Event, bool)>,
    /// A question alert was made since the turn started.
    asked: bool,
    /// A turn alert was made since the turn started: whether the turn was started from a
    /// device.
    finished: Option<bool>,
}

/// The queue of one session and collapse id, to one device.
#[derive(Debug, Default)]
struct Slot {
    pending: Option<Trigger>,
    due: u64,
    last_sent: Option<u64>,
    /// The approval the device was last sent, until its withdrawal is sent.
    shown: Option<i64>,
    /// The withdrawal of `shown`, while a newer approval waits in its place: it goes
    /// instead if that approval is resolved before it leaves.
    displaced: Option<Trigger>,
    /// The approval whose withdrawal, saying a device decided it, was sent last (while
    /// nothing newer was): a correction (the decision never reached the agent) replaces it.
    withdrawn: Option<i64>,
    /// An alert of this slot is being sent: the next waits for its outcome, so they reach
    /// the device in order.
    in_flight: bool,
    /// The approval being sent, if that is one: its withdrawal follows it.
    flying: Option<i64>,
    /// An approval alert that may have been delivered, to send again once the withdrawal
    /// it displaced (which replaces it on the device) has left (`maybe_sent`).
    resend: Option<Trigger>,
}

#[derive(Debug, Default)]
struct DeviceQueue {
    slots: HashMap<(String, &'static str), Slot>,
    /// When alerts were sent in the last hour.
    sent: VecDeque<u64>,
    /// The gateway holds pushes to the device until then (`Retry-After`).
    held_until: u64,
}

impl DeviceQueue {
    fn due(&self, slot: &Slot) -> u64 {
        slot.due.max(self.held_until)
    }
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
    /// The session's turn generation as of the next event read: known for sessions that
    /// exist when following starts. Others start unknown, until their first turn update.
    pub fn track(&mut self, sid: &str, turn_gen: i64) {
        self.watch.entry(sid.to_owned()).or_default().gen_ = Some(turn_gen);
    }

    /// The alert an event makes, if any (before preferences). `rc` is whether the session
    /// is rc on; approvals, questions and finished turns alert only then.
    pub fn observe(&mut self, ev: &Event, rc: bool) -> Option<Trigger> {
        let watch = self.watch.entry(ev.s.clone()).or_default();
        let trigger = |kind, gen_| Some(Trigger::new(kind, ev.clone(), gen_));
        match &ev.body {
            EventBody::ApprovalRequested { .. } if rc => trigger(AlertKind::Approval, 0),
            EventBody::ApprovalResolved { .. } => trigger(AlertKind::Resolved, 0),
            EventBody::TurnUpdated {
                state,
                generation,
                origin,
            } => {
                if watch.gen_ != Some(*generation) {
                    *watch = TurnWatch {
                        gen_: Some(*generation),
                        ..TurnWatch::default()
                    };
                }
                if *state != TurnState::Idle {
                    return None;
                }
                match watch.final_reply.take() {
                    Some((reply, false)) if rc && !watch.asked && watch.finished.is_none() => {
                        let device_turn = *origin == Origin::Device;
                        watch.finished = Some(device_turn);
                        Some(Trigger {
                            device_turn,
                            ..Trigger::new(AlertKind::Turn, reply, *generation)
                        })
                    }
                    _ => None,
                }
            }
            EventBody::MessageAssistant {
                is_final: true,
                markdown,
            } => {
                let gen_ = watch.gen_?;
                let question = asks(markdown);
                watch.final_reply = Some((ev.clone(), question));
                if question && rc && !watch.asked {
                    watch.asked = true;
                    return trigger(AlertKind::Question, gen_);
                }
                None
            }
            EventBody::Notice { code, .. } if code == "agent.idle_prompt" => {
                // Waiting for input after a question already alerted says nothing new; after
                // a turn alert, nothing new to the devices that wanted that.
                let gen_ = watch.gen_?;
                if rc && !watch.asked {
                    watch.asked = true;
                    return Some(Trigger {
                        after_turn: watch.finished,
                        ..Trigger::new(AlertKind::Question, ev.clone(), gen_)
                    });
                }
                None
            }
            EventBody::Notice { code, .. } if code == "session.unsafe_mode" => {
                trigger(AlertKind::Problem, 0)
            }
            EventBody::PromptState {
                state: PromptState::Unknown,
                ..
            } => trigger(AlertKind::Problem, 0),
            EventBody::SessionConnected { .. } | EventBody::SessionDisconnected { .. } => {
                trigger(AlertKind::Connection, 0)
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
            // Resolved: not sent again.
            slot.resend.take_if(|r| r.n() == n);
            match slot.pending.as_ref().map(|p| (p.kind, p.n())) {
                // Resolved before its alert left: neither is sent. The withdrawal it
                // displaced, of the one shown before, goes instead.
                Some((AlertKind::Approval, m)) if m == n => {
                    if slot.shown == n {
                        // A copy (queued again after falling behind) of one already shown:
                        // the withdrawal goes in its place.
                        slot.pending = Some(t.clone());
                    } else {
                        slot.pending = slot.displaced.take();
                    }
                    return;
                }
                // A newer approval replaces the notification, if it leaves.
                Some((AlertKind::Approval, m)) if m > n => {
                    // Its withdrawal, or a correction of the one sent.
                    if slot.shown == n || (slot.shown.is_none() && slot.withdrawn == n) {
                        slot.displaced = Some(t.clone());
                    }
                    return;
                }
                _ => {}
            }
            // Not shown on the device, unless as its last withdrawal (corrected now), or
            // being sent now.
            if slot.shown != n
                && !(slot.shown.is_none() && slot.withdrawn == n)
                && !(slot.in_flight && slot.flying.is_some() && slot.flying == n)
            {
                return;
            }
        }
        let slot = q.slots.entry(key).or_default();
        if t.kind == AlertKind::Approval {
            // A newer approval takes its place.
            slot.resend = None;
        }
        if t.kind == AlertKind::Approval
            && let Some(p) = slot.pending.take_if(|p| p.kind == AlertKind::Resolved)
        {
            slot.displaced = Some(p);
        }
        slot.due = slot.last_sent.map_or(now, |at| (at + COALESCE).max(now));
        slot.pending = Some(t.clone());
    }

    /// When the next alert is due.
    pub fn next_due(&self) -> Option<u64> {
        self.devices
            .values()
            .flat_map(|q| {
                q.slots
                    .values()
                    .filter(|s| s.pending.is_some() && !s.in_flight)
                    .map(|s| q.due(s))
            })
            .min()
    }

    /// Takes the alerts due by `now`, oldest first.
    pub fn take_due(&mut self, now: u64) -> Vec<(String, Trigger)> {
        let mut out = Vec::new();
        for (device, q) in &mut self.devices {
            let held_until = q.held_until;
            for slot in q.slots.values_mut() {
                let due = slot.due.max(held_until);
                if due <= now
                    && !slot.in_flight
                    && let Some(t) = slot.pending.take()
                {
                    slot.in_flight = true;
                    slot.flying = (t.kind == AlertKind::Approval).then(|| t.n()).flatten();
                    out.push((due, device.clone(), t));
                }
            }
        }
        out.sort_by_key(|(due, _, t)| (*due, t.event.seq));
        out.into_iter().map(|(_, d, t)| (d, t)).collect()
    }

    /// Whether the device had its hourly share (`limit`) of alerts.
    pub fn over_limit(&mut self, device: &str, now: u64, limit: usize) -> bool {
        let q = self.devices.entry(device.to_owned()).or_default();
        while q.sent.front().is_some_and(|at| at + HOUR <= now) {
            q.sent.pop_front();
        }
        q.sent.len() >= limit
    }

    /// The alert left. Returns the approval the device now shows for the session, when
    /// that changed: `Some(None)` after a withdrawal.
    pub fn sent(&mut self, device: &str, t: &Trigger, now: u64) -> Option<Option<i64>> {
        let q = self.devices.entry(device.to_owned()).or_default();
        q.sent.push_back(now);
        let slot = q
            .slots
            .entry((t.sid().to_owned(), t.kind.collapse()))
            .or_default();
        slot.in_flight = false;
        slot.flying = None;
        slot.last_sent = Some(now);
        match t.kind {
            AlertKind::Approval => {
                // It replaced the earlier notification, whose withdrawal is no longer needed;
                // its own (it was resolved while being sent) still is.
                slot.displaced.take_if(|d| d.n() != t.n());
                slot.shown = t.n();
                slot.withdrawn = None;
                Some(slot.shown)
            }
            AlertKind::Resolved => {
                slot.displaced = None;
                slot.shown = None;
                slot.withdrawn = matches!(
                    t.event.body,
                    EventBody::ApprovalResolved {
                        decision: ApprovalResolution::Allow
                            | ApprovalResolution::AllowSession
                            | ApprovalResolution::Deny,
                        ..
                    }
                )
                .then(|| t.n())
                .flatten();
                // The approval the withdrawal replaced on the device, if it may still be
                // open (`maybe_sent`).
                if let Some(r) = slot.resend.take()
                    && slot.pending.is_none()
                {
                    slot.due = now + COALESCE;
                    slot.pending = Some(r);
                }
                Some(None)
            }
            _ => None,
        }
    }

    /// An approval alert the gateway may or may not have delivered (it failed, or didn't
    /// answer): it counts as shown, so its withdrawal follows. A withdrawal it displaced
    /// is still sent, as the earlier approval may still be shown; the approval alert is
    /// then sent again, since the withdrawal replaces it on the device.
    pub fn maybe_sent(&mut self, device: &str, t: &Trigger, now: u64) -> Option<i64> {
        let displaced = self
            .devices
            .get_mut(device)
            .and_then(|q| q.slots.get_mut(&(t.sid().to_owned(), t.kind.collapse())))
            .and_then(|slot| slot.displaced.take());
        let shown = self.sent(device, t, now).flatten();
        if let Some(w) = displaced {
            let slot = self
                .devices
                .get_mut(device)
                .and_then(|q| q.slots.get_mut(&(t.sid().to_owned(), t.kind.collapse())))
                .expect("just sent");
            if slot.pending.is_none() {
                slot.due = now;
                slot.pending = Some(w);
                slot.resend = Some(t.clone());
            } else {
                // Something newer waits: if it doesn't leave, the withdrawal goes instead.
                slot.displaced = Some(w);
            }
        }
        shown
    }

    /// The withdrawal saying a device decided `n` was sent before (kept across restarts):
    /// a correction may replace it.
    pub fn withdrawn(&mut self, device: &str, sid: &str, n: i64) {
        let q = self.devices.entry(device.to_owned()).or_default();
        let slot = q
            .slots
            .entry((sid.to_owned(), AlertKind::Approval.collapse()))
            .or_default();
        if slot.shown.is_none() {
            slot.withdrawn = Some(n);
        }
    }

    /// The approval whose withdrawal, saying a device decided it, was sent last.
    pub fn withdrawn_in(&self, device: &str, sid: &str) -> Option<i64> {
        self.devices
            .get(device)?
            .slots
            .get(&(sid.to_owned(), AlertKind::Approval.collapse()))?
            .withdrawn
    }

    /// The approval alert a device was sent before (kept across restarts), for its
    /// withdrawal.
    pub fn shown(&mut self, device: &str, sid: &str, n: i64) {
        let q = self.devices.entry(device.to_owned()).or_default();
        q.slots
            .entry((sid.to_owned(), AlertKind::Approval.collapse()))
            .or_default()
            .shown = Some(n);
    }

    /// Approvals shown on devices, and not withdrawn: `(device, session, n)`.
    pub fn shown_approvals(&self) -> Vec<(String, String, i64)> {
        let mut out = Vec::new();
        for (device, q) in &self.devices {
            for ((sid, _), slot) in &q.slots {
                if let Some(n) = slot.shown {
                    out.push((device.clone(), sid.clone(), n));
                }
            }
        }
        out
    }

    /// The gateway holds pushes to the device until `until`: its alerts wait, and this one
    /// goes then unless a newer one for the same collapse id came meanwhile.
    pub fn hold(&mut self, device: &str, t: Trigger, until: u64) {
        let q = self.devices.entry(device.to_owned()).or_default();
        q.held_until = q.held_until.max(until);
        let slot = q
            .slots
            .entry((t.sid().to_owned(), t.kind.collapse()))
            .or_default();
        slot.in_flight = false;
        slot.flying = None;
        if resolved_unsent(slot, &t) {
            return;
        }
        if slot.pending.is_none() {
            slot.pending = Some(t);
        }
    }

    /// The approval of the session the device shows, as far as known.
    pub fn shown_in(&self, device: &str, sid: &str) -> Option<i64> {
        self.devices
            .get(device)
            .and_then(|q| {
                q.slots
                    .get(&(sid.to_owned(), AlertKind::Approval.collapse()))
            })
            .and_then(|slot| slot.shown)
    }

    /// The alert goes again at `at`, unless a newer one for the same collapse id came.
    pub fn retry(&mut self, device: &str, t: Trigger, at: u64) {
        let q = self.devices.entry(device.to_owned()).or_default();
        let slot = q
            .slots
            .entry((t.sid().to_owned(), t.kind.collapse()))
            .or_default();
        slot.in_flight = false;
        slot.flying = None;
        if resolved_unsent(slot, &t) {
            return;
        }
        if slot.pending.is_none() {
            slot.pending = Some(t);
            slot.due = slot.due.max(at);
        }
    }

    /// The alert was dropped: a withdrawal that an approval displaced goes instead.
    pub fn not_sent(&mut self, device: &str, t: &Trigger, now: u64) {
        let slot = self
            .devices
            .get_mut(device)
            .and_then(|q| q.slots.get_mut(&(t.sid().to_owned(), t.kind.collapse())));
        if let Some(slot) = slot {
            slot.in_flight = false;
            slot.flying = None;
            resolved_unsent(slot, t);
        }
        if t.kind != AlertKind::Approval {
            return;
        }
        if let Some(slot) = self
            .devices
            .get_mut(device)
            .and_then(|q| q.slots.get_mut(&(t.sid().to_owned(), t.kind.collapse())))
            && slot.pending.is_none()
            && let Some(w) = slot.displaced.take()
        {
            slot.due = slot.due.max(now);
            slot.pending = Some(w);
        }
    }

    /// Drops what is kept for devices no longer paired.
    pub fn retain_devices(&mut self, keep: impl Fn(&str) -> bool) {
        self.devices.retain(|d, _| keep(d));
    }

    /// Drops what is kept for sessions that were removed.
    pub fn retain_sessions(&mut self, keep: impl Fn(&str) -> bool) {
        self.watch.retain(|s, _| keep(s));
        for q in self.devices.values_mut() {
            q.slots.retain(|(s, _), _| keep(s));
        }
    }
}

/// `<s>` of the collapse ids and the thread id: SHA-256 over the host id (its text form)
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
    // A diff that only stands for one not shown doesn't show what Allow would change.
    // Nor do session rules masking changed.
    let mut complete = matches!(
        t.event.body,
        EventBody::ApprovalRequested {
            displayable: true,
            diff_partial: false,
            session_rules_partial: false,
            ..
        }
    );
    if let Some(o) = event.as_object_mut() {
        // Whatever an approval loses, Allow is no longer offered on the notification: what
        // it would allow isn't all shown.
        if step >= 1 && o.remove("diff").is_some() {
            o.remove("diff_detail");
            complete = false;
        }
        if step >= 2 && t.kind == AlertKind::Approval {
            o.insert("input".into(), json!({}));
            o.remove("command");
            o.remove("session_rules");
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
    // Kept whatever is shortened, so the app can order and de-duplicate approvals.
    if matches!(t.kind, AlertKind::Approval | AlertKind::Resolved)
        && let Some(n) = t.n()
    {
        v["n"] = json!(n);
        v["seq"] = json!(t.event.seq);
    }
    if step < MAX_STEP {
        v["event"] = event;
    }
    if t.kind == AlertKind::Approval {
        v["complete"] = json!(complete && step < MAX_STEP);
    }
    v
}

/// The last shortening: the event is dropped.
pub(crate) const MAX_STEP: u8 = 4;

/// Whether the alert is still true: an approval still open on devices, a question or
/// finished turn of the session's current turn while rc is on, a connection change not
/// undone since.
fn still_true(e: &Engine, t: &Trigger) -> bool {
    let session = e.alert_session(t.sid());
    match t.kind {
        AlertKind::Approval => t.n().is_some_and(|n| e.approval_open(t.sid(), n)),
        AlertKind::Question | AlertKind::Turn => {
            session.is_some_and(|s| s.rc && s.turn_gen == t.turn_gen)
        }
        // Not undone since, even if done again.
        AlertKind::Connection => e.last_connection_seq(t.sid()) == Some(t.event.seq),
        // A problem stays true; some come with rc turning off (unsafe mode).
        AlertKind::Problem | AlertKind::Resolved => true,
    }
}

/// Whether the alert may go to the device now: wanted, still true, and not shown to the
/// device on a channel in the foreground (`Engine::device_saw`); `Err` with the time (ms)
/// that is known at. A withdrawal goes even to a device in the foreground: it corrects a
/// notification already shown.
fn may_send(e: &Engine, device: &str, prefs: &PushPrefs, t: &Trigger) -> Result<bool, i64> {
    if !t.wanted(prefs) || !still_true(e, t) {
        return Ok(false);
    }
    if t.kind == AlertKind::Resolved {
        return Ok(true);
    }
    match e.device_saw(device, t.event.at, crate::util::now_ms()) {
        Seen::Yes => Ok(false),
        Seen::No => Ok(true),
        Seen::NotYet(at) => Err(at),
    }
}

/// Seconds (as the planner counts) at or after `at_ms`.
fn secs_after(at_ms: i64) -> u64 {
    (at_ms.max(0) as u64).div_ceil(1000)
}

enum Outcome {
    Sent,
    Held(u64),
    /// Whether the device saw it in the app is known then: it is checked again.
    Wait(u64),
    /// Not sent: the device has no address for now.
    Unsent,
    /// Not sent: the gateway couldn't be reached. Tried again a few times while current.
    Unreachable,
    /// The request failed without an answer: the gateway may have sent it.
    Unknown,
    Dropped,
}

/// A withdrawal that couldn't be sent is tried again after this long.
const RETRY_AFTER: u64 = 60;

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
            match may_send(&e, &device.id, &prefs, t) {
                Ok(true) => {}
                Ok(false) => return Outcome::Dropped,
                Err(at) => return Outcome::Wait(secs_after(at)),
            }
            let Some(session) = e.alert_session(t.sid()) else {
                return Outcome::Dropped;
            };
            match self.recipient_in(&e, device) {
                Ok(to) => (to, session, prefs),
                // No address for now: a new one may come.
                Err(_) => return Outcome::Unsent,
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
        if expires <= now {
            // The approval stops waiting for devices before the push could arrive.
            return Outcome::Dropped;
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
        // Sealed as it was prepared: still wanted, to the same device, and quiet hours
        // neither started nor ended meanwhile.
        // When the final check couldn't tell yet whether the app showed it (ms), or 0.
        let wait = std::sync::atomic::AtomicI64::new(0);
        let still = |e: &Engine| {
            let prefs = e.push_prefs(&device.id);
            let may = match may_send(e, &device.id, &prefs, t) {
                Ok(may) => may,
                Err(at) => {
                    wait.store(at, std::sync::atomic::Ordering::Relaxed);
                    false
                }
            };
            self.same_enrollment(e, device)
                && may
                && (t.kind == AlertKind::Resolved
                    || prefs.quiet.is_some_and(|q| q.contains(self.now())) == quiet)
        };
        match self.post_if(&to, prepared, still).await {
            Ok(()) => Outcome::Sent,
            Err(SendFailure::RateLimited(after)) => Outcome::Held(self.now() + after),
            Err(SendFailure::NotPaired) => match wait.load(std::sync::atomic::Ordering::Relaxed) {
                0 => Outcome::Dropped,
                at => Outcome::Wait(secs_after(at)),
            },
            Err(e) => {
                tracing::info!(device = device.name, kind = t.kind.as_str(), error = ?e, "an alert wasn't sent");
                match e {
                    // A new address may come (after a 410 too), or the gateway recover.
                    SendFailure::NoRoute | SendFailure::Gone | SendFailure::Refused(_) => {
                        Outcome::Unsent
                    }
                    SendFailure::Unreachable(_) => Outcome::Unreachable,
                    SendFailure::Failed(_) => Outcome::Unknown,
                    _ => Outcome::Dropped,
                }
            }
        }
    }
}

/// How often what is kept for sessions that were purged is dropped.
const PRUNE_EVERY: u64 = HOUR;

/// Follows the engine's events and sends the alerts they make, until the engine stops.
/// Sends run on their own tasks, so slow gateway requests never hold up reading events.
pub(crate) async fn run(push: PushService) {
    let mut planner = Planner::default();
    let mut cursors = Cursors::default();
    let (mut events, limit, recovered) = {
        let mut e = push.engine();
        for (sid, gen_) in e.turn_gens() {
            planner.track(&sid, gen_);
        }
        for sid in e.session_ids() {
            cursors.0.insert(sid.clone(), e.last_seq(&sid));
        }
        for (device, sid, n) in e.alerts_shown() {
            planner.shown(&device, &sid, n);
        }
        // A decision that never reached the agent (the daemon stopped first) was reported
        // decided: its correction replaces that withdrawal.
        let now = push.now();
        for (device, sid, n) in e.alerts_withdrawn() {
            match e.approval_resolution(&sid, n) {
                Some(ev)
                    if matches!(
                        ev.body,
                        EventBody::ApprovalResolved {
                            decision: ApprovalResolution::Expired,
                            ..
                        }
                    ) =>
                {
                    planner.withdrawn(&device, &sid, n);
                    planner.enqueue(&device, &Trigger::new(AlertKind::Resolved, ev, 0), now);
                }
                _ => {
                    e.set_alert_shown(&device, &sid, None);
                }
            }
        }
        let recovered = e.take_recovered_events();
        (
            e.subscribe(),
            e.config().push.alerts_per_hour as usize,
            recovered,
        )
    };
    // Approvals resolved while the daemon was down, or before following started.
    withdraw_resolved(&push, &mut planner);
    // Approvals opened before following started.
    let open = push.engine().open_approval_events();
    for ev in &open {
        observe(&push, &mut planner, ev);
    }
    // Instructions found at a restart whose delivery is unknown.
    for ev in recovered.iter().filter(|ev| {
        matches!(
            ev.body,
            EventBody::PromptState {
                state: PromptState::Unknown,
                ..
            }
        )
    }) {
        observe(&push, &mut planner, ev);
    }
    let (done_tx, mut done) = tokio::sync::mpsc::unbounded_channel::<Sent>();
    let mut pruned = push.now();
    loop {
        let next = planner
            .next_due()
            .map_or(pruned + PRUNE_EVERY, |due| due.min(pruned + PRUNE_EVERY));
        let wait = Duration::from_secs(next.saturating_sub(push.now()));
        let first = tokio::select! {
            r = events.recv() => Some(r),
            Some(sent) = done.recv() => {
                settle(&push, &mut planner, sent);
                None
            }
            () = tokio::time::sleep(wait) => None,
        };
        // Every event already waiting is read before anything due is sent, so a newer alert
        // replaces an older one first.
        let mut next_event = first;
        while let Some(r) = next_event {
            match r {
                Ok(ev) => {
                    // A session purged and made again starts its log over.
                    if cursors.behind(&ev) && push.engine().last_seq(&ev.s) < cursors.at(&ev.s) {
                        cursors.0.remove(&ev.s);
                    }
                    if cursors.take(&ev) {
                        observe(&push, &mut planner, &ev);
                    }
                }
                Err(RecvError::Lagged(n)) => {
                    tracing::warn!(
                        missed = n,
                        "alerts missed events; reading them from the log"
                    );
                    catch_up(&push, &mut planner, &mut cursors);
                    withdraw_resolved(&push, &mut planner);
                }
                Err(RecvError::Closed) => return,
            }
            next_event = match events.try_recv() {
                Ok(ev) => Some(Ok(ev)),
                Err(TryRecvError::Lagged(n)) => Some(Err(RecvError::Lagged(n))),
                Err(TryRecvError::Closed) => Some(Err(RecvError::Closed)),
                Err(TryRecvError::Empty) => None,
            };
        }
        while let Ok(sent) = done.try_recv() {
            settle(&push, &mut planner, sent);
        }
        let now = push.now();
        if now >= pruned + PRUNE_EVERY {
            pruned = now;
            let e = push.engine();
            planner.retain_sessions(|sid| e.alert_session(sid).is_some());
            cursors.0.retain(|sid, _| e.alert_session(sid).is_some());
        }
        for (device_id, t) in planner.take_due(now) {
            let Some(device) = push.engine().active_device(&device_id) else {
                planner.not_sent(&device_id, &t, now);
                continue;
            };
            // A withdrawal (at most one per approval sent) is owed even past the limit.
            if t.kind != AlertKind::Resolved && planner.over_limit(&device_id, now, limit) {
                tracing::warn!(
                    device = device.name,
                    kind = t.kind.as_str(),
                    "dropped an alert: the device had {limit} this hour"
                );
                // A withdrawal this approval displaced is sent after all.
                planner.not_sent(&device_id, &t, now);
                continue;
            }
            // Kept before the push leaves, so a restart while it is under way still
            // withdraws it; put back if it doesn't leave.
            // An approval whose withdrawal couldn't be kept isn't sent.
            if t.kind == AlertKind::Approval
                && !push.engine().set_alert_shown(&device_id, t.sid(), t.n())
            {
                planner.not_sent(&device_id, &t, now);
                continue;
            }
            let (push, done_tx) = (push.clone(), done_tx.clone());
            tokio::spawn(async move {
                let outcome = push.send_alert(&device, &t).await;
                let _ = done_tx.send(Sent {
                    device_id,
                    t,
                    outcome,
                });
            });
        }
    }
}

/// An approval alert that didn't leave, resolved while it was being sent: neither goes,
/// and the withdrawal it had displaced, of the one shown before, goes instead.
fn resolved_unsent(slot: &mut Slot, t: &Trigger) -> bool {
    if t.kind != AlertKind::Approval || slot.shown == t.n() {
        return false;
    }
    let own = |w: &Trigger| w.kind == AlertKind::Resolved && w.n() == t.n();
    if slot.pending.as_ref().is_some_and(own) {
        slot.pending = slot.displaced.take();
        return true;
    }
    if slot.displaced.as_ref().is_some_and(own) {
        slot.displaced = None;
        return true;
    }
    false
}

/// An alert's send, finished.
struct Sent {
    device_id: String,
    t: Trigger,
    outcome: Outcome,
}

/// Retries of an alert the gateway couldn't be reached for, and the wait before each.
const UNREACHABLE_TRIES: u8 = 5;

fn unreachable_wait(attempts: u8) -> u64 {
    (5u64 << attempts.min(6)).min(RETRY_AFTER)
}

/// Applies the outcome of a send.
fn settle(push: &PushService, planner: &mut Planner, sent: Sent) {
    let Sent {
        device_id,
        mut t,
        outcome,
    } = sent;
    let now = push.now();
    match outcome {
        Outcome::Sent => {
            if let Some(shown) = planner.sent(&device_id, &t, now) {
                match planner.withdrawn_in(&device_id, t.sid()) {
                    // Kept until a correction can't follow any more.
                    Some(n) if shown.is_none() => {
                        push.engine().set_alert_withdrawn(&device_id, t.sid(), n);
                    }
                    _ => {
                        push.engine().set_alert_shown(&device_id, t.sid(), shown);
                    }
                }
            }
            return;
        }
        Outcome::Held(until) => planner.hold(&device_id, t.clone(), until),
        Outcome::Wait(until) => planner.retry(&device_id, t.clone(), until),
        // A withdrawal is still owed to the device: it is tried again.
        Outcome::Unsent | Outcome::Unknown | Outcome::Unreachable
            if t.kind == AlertKind::Resolved =>
        {
            planner.retry(&device_id, t.clone(), now + RETRY_AFTER);
        }
        // It didn't leave: tried again shortly, while it is still current (checked as it
        // is sent).
        Outcome::Unreachable if t.attempts < UNREACHABLE_TRIES => {
            let at = now + unreachable_wait(t.attempts);
            t.attempts += 1;
            planner.retry(&device_id, t.clone(), at);
        }
        // The approval may have reached the device: it is withdrawn when resolved,
        // and a withdrawal it displaced still goes.
        Outcome::Unknown if t.kind == AlertKind::Approval => {
            planner.maybe_sent(&device_id, &t, now);
            return;
        }
        Outcome::Unsent | Outcome::Unknown | Outcome::Unreachable | Outcome::Dropped => {
            planner.not_sent(&device_id, &t, now);
        }
    }
    if t.kind == AlertKind::Approval {
        let shown = planner.shown_in(&device_id, t.sid());
        push.engine().set_alert_shown(&device_id, t.sid(), shown);
    }
}

/// The last event of each session the alerts were made from, so events missed while
/// following (the broadcast fell behind) are read from the log, and none twice.
#[derive(Default)]
struct Cursors(HashMap<String, i64>);

impl Cursors {
    fn at(&self, sid: &str) -> i64 {
        self.0.get(sid).copied().unwrap_or(0)
    }

    /// Whether `ev` is at or before the session's cursor.
    fn behind(&self, ev: &Event) -> bool {
        !ev.s.is_empty() && ev.seq <= self.at(&ev.s)
    }

    /// Whether `ev` is new: moves the session's cursor past it.
    fn take(&mut self, ev: &Event) -> bool {
        if ev.s.is_empty() {
            return true;
        }
        let at = self.0.entry(ev.s.clone()).or_insert(0);
        if ev.seq <= *at {
            return false;
        }
        *at = ev.seq;
        true
    }
}

/// Reads what each session logged since its cursor and makes its alerts, in order. An
/// alert whose content is no longer true is dropped as it is sent.
fn catch_up(push: &PushService, planner: &mut Planner, cursors: &mut Cursors) {
    let sids = push.engine().session_ids();
    for sid in sids {
        loop {
            let after = cursors.0.get(&sid).copied().unwrap_or(0);
            let page = push.engine().events_page(&sid, after);
            if page.is_empty() {
                break;
            }
            for ev in &page {
                if cursors.take(ev) {
                    observe(push, planner, ev);
                }
            }
            if page.last().is_some_and(|ev| ev.seq <= after) {
                break;
            }
        }
    }
}

/// Queues the withdrawal of each approval shown on a device that is no longer open, from
/// its `approval.resolved` event.
fn withdraw_resolved(push: &PushService, planner: &mut Planner) {
    let now = push.now();
    for (device, sid, n) in planner.shown_approvals() {
        let resolution = {
            let e = push.engine();
            if e.approval_open(&sid, n) {
                continue;
            }
            e.approval_resolution(&sid, n)
        };
        // Without one yet (a decision still being checked), the resolution's event
        // withdraws it when it comes.
        if let Some(ev) = resolution {
            planner.enqueue(&device, &Trigger::new(AlertKind::Resolved, ev, 0), now);
        }
    }
}

/// Queues the alert an event makes to each device that wants it. Whether the device saw it
/// in the app is judged as it is sent.
fn observe(push: &PushService, planner: &mut Planner, ev: &Event) {
    if ev.s.is_empty() {
        return;
    }
    // Most events make no alert: only those that do read the devices and their
    // preferences from the database.
    let Some(session) = push.engine().alert_session(&ev.s) else {
        planner.retain_sessions(|sid| sid != ev.s);
        return;
    };
    let Some(t) = planner.observe(ev, session.rc) else {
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
