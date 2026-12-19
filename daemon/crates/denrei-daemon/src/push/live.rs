//! Live Activities (docs/spec/08-notifications.md#live-activities): what each one shows,
//! and sending it as `liveactivity` pushes.
//!
//! A task follows the engine's events. For each session it keeps a few [`Facts`] (when the
//! turn started, when the approval came, the tool running), from the events or, when it
//! starts following a session, from the event log. Whenever something changes, or a timer
//! is due, it works out what each activity should show ([`desired`]) from the session as
//! the engine has it, compares that with what it pushed last, and pushes what [`plan`]
//! says. Sends run on their own tasks; one per activity at a time.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration;

use denrei_proto::ids::{b64, decode_id};
use denrei_proto::push::Signed;
use denrei_proto::sealed::{self, Kind};
use denrei_proto::{Agent, Event, EventBody, TurnState};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::broadcast::error::{RecvError, TryRecvError};

use super::{PUSH_EXPIRES_IN, PushService, Recipient, SendFailure};
use crate::engine::{Engine, LIVE_LIFETIME, LiveSession, MAX_LIVE_PER_DEVICE, PushPrefs};
use crate::store::{DeviceRec, FactRow, LiveRec, LiveStartRec};
use crate::util::truncate_chars;

/// Changes other than of the state go at most this often per activity.
const UPDATE_EVERY: u64 = 15;
/// An activity in `running` or `needs_you` gets its content again after this long.
const KEEPALIVE: u64 = 40 * 60;
/// The content goes stale this long after the push.
const STALE_AFTER: u64 = 3600;
/// An activity `idle` this long, with nothing pending, ends.
const IDLE_END: u64 = 30 * 60;
const HOUR: u64 = 3600;
/// Priority-10 updates per activity an hour.
const URGENT_PER_HOUR: usize = 6;
/// Push-to-starts per device an hour (one per session).
const STARTS_PER_HOUR: usize = 4;
/// Longest label, directory and tool name shown.
const MAX_TEXT: usize = 40;
/// The activity type's name.
pub(crate) const ATTRIBUTES_TYPE: &str = "DenreiActivityAttributes";
/// Events read back from the log for a session's facts: the newest of those that matter.
const FACTS_FROM_LOG: usize = 2000;
/// Tries of a push the gateway couldn't be reached for.
const UNREACHABLE_TRIES: u8 = 5;
/// How far ahead of the clock an activity's push timestamps may run.
const MAX_AHEAD: u64 = 10;
/// How often what has passed is forgotten.
const PRUNE_EVERY: u64 = 60;
/// Tools kept as running per session (a turn rarely runs more at once).
const MAX_TOOLS: usize = 32;
/// Tries of a push-to-start the gateway held back or couldn't be reached for.
const START_TRIES: u8 = 3;

/// What a session's events say about the times a Live Activity shows. Unix seconds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Facts {
    /// The last event folded in.
    seq: i64,
    turn_gen: Option<i64>,
    turn_started: u64,
    idle: bool,
    idle_since: u64,
    approval_at: u64,
    resolved_at: u64,
    connected_at: u64,
    /// The tools started and not finished, the latest last: id and name.
    tools: Vec<(Option<String>, String)>,
}

impl Facts {
    /// The name of the tool running that started last.
    pub(crate) fn tool(&self) -> Option<&str> {
        self.tools.last().map(|(_, name)| name.as_str())
    }

    /// Takes in an event of the session, once.
    pub(crate) fn fold(&mut self, ev: &Event) {
        let fact = match &ev.body {
            EventBody::TurnUpdated {
                state, generation, ..
            } => Fact::Turn(*state, *generation),
            EventBody::ApprovalRequested { .. } => Fact::ApprovalRequested,
            EventBody::ApprovalResolved { .. } => Fact::ApprovalResolved,
            EventBody::SessionConnected { .. } => Fact::Connected,
            EventBody::ToolStarted {
                tool_use_id, name, ..
            } => Fact::ToolStarted(tool_use_id.clone(), name.clone()),
            EventBody::ToolFinished { tool_use_id, .. } => Fact::ToolFinished(tool_use_id.clone()),
            _ => Fact::Other,
        };
        self.take(ev.seq, ev.at, fact);
    }

    /// Takes in an event as the log's compact read has it, once.
    fn fold_row(&mut self, r: &FactRow) {
        let fact = match r.kind.as_str() {
            "turn.updated" => {
                let state = r
                    .state
                    .clone()
                    .and_then(|s| serde_json::from_value::<TurnState>(Value::String(s)).ok());
                match (state, r.generation) {
                    (Some(state), Some(generation)) => Fact::Turn(state, generation),
                    _ => Fact::Other,
                }
            }
            "approval.requested" => Fact::ApprovalRequested,
            "approval.resolved" => Fact::ApprovalResolved,
            "session.connected" => Fact::Connected,
            "tool.started" => match &r.name {
                Some(name) => Fact::ToolStarted(r.tool_use_id.clone(), name.clone()),
                None => Fact::Other,
            },
            "tool.finished" => Fact::ToolFinished(r.tool_use_id.clone()),
            _ => Fact::Other,
        };
        self.take(r.seq, r.at, fact);
    }

    /// Event `seq`, at `at_ms` (Unix milliseconds).
    fn take(&mut self, seq: i64, at_ms: i64, fact: Fact) {
        if seq <= self.seq {
            return;
        }
        self.seq = seq;
        let at = (at_ms.max(0) as u64) / 1000;
        match fact {
            Fact::Turn(state, generation) => {
                if state == TurnState::Idle {
                    if !self.idle {
                        self.idle = true;
                        self.idle_since = at;
                    }
                    self.tools.clear();
                } else {
                    if self.turn_gen != Some(generation) {
                        self.turn_gen = Some(generation);
                        self.turn_started = at;
                        self.tools.clear();
                    } else {
                        // Assumed when it was first seen running (`sync`): the event says.
                        self.turn_started = self.turn_started.min(at);
                    }
                    self.idle = false;
                }
            }
            Fact::ApprovalRequested => self.approval_at = at,
            Fact::ApprovalResolved => self.resolved_at = at,
            Fact::Connected => self.connected_at = at,
            Fact::ToolStarted(id, name) => {
                if self.tools.len() >= MAX_TOOLS {
                    self.tools.remove(0);
                }
                self.tools.push((id, name));
            }
            // The tool with that id; without one, the latest.
            Fact::ToolFinished(id) => {
                let at = match &id {
                    Some(_) => self.tools.iter().rposition(|(t, _)| *t == id),
                    None => self.tools.len().checked_sub(1),
                };
                if let Some(i) = at {
                    self.tools.remove(i);
                }
            }
            Fact::Other => {}
        }
    }

    /// Fills in what the events didn't say (they were read too late, or are gone from the
    /// log) from the session as the engine has it, as of `now`.
    pub(crate) fn sync(&mut self, s: &LiveSession, now: u64) {
        if s.turn == TurnState::Idle {
            // Not idle by the events, or idle after an earlier turn than the session's (a
            // turn ran since whose events haven't come yet): newly idle.
            let newer = self.turn_gen.is_some_and(|g| g != s.turn_gen);
            if !self.idle || newer {
                self.idle = true;
                self.idle_since = now;
                self.tools.clear();
            }
            if newer {
                self.turn_gen = Some(s.turn_gen);
            }
        } else if self.turn_gen != Some(s.turn_gen) || self.idle {
            if self.turn_gen != Some(s.turn_gen) {
                self.turn_gen = Some(s.turn_gen);
                self.turn_started = now;
                self.tools.clear();
            }
            self.idle = false;
        }
        if s.approval.is_some() && self.approval_at == 0 {
            self.approval_at = now;
        }
    }
}

/// What an event says for [`Facts`].
enum Fact {
    Turn(TurnState, i64),
    ApprovalRequested,
    ApprovalResolved,
    Connected,
    /// Its id, if any, and name.
    ToolStarted(Option<String>, String),
    ToolFinished(Option<String>),
    Other,
}

/// A Live Activity's state (docs/spec/08-notifications.md#lifecycle).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LiveState {
    Running,
    NeedsYou,
    Idle,
    Ended,
}

/// The content state of `DenreiActivityAttributes` (docs/spec/08-notifications.md#content).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Content {
    pub v: u8,
    pub agent: Agent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub state: LiveState,
    pub since: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<u64>,
    #[serde(rename = "gen", default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
}

impl Content {
    /// The content an `end` carries: the state `ended` since `now`, without the turn and
    /// without what only `standard` shows (the level may have changed since).
    fn ended(&self, now: u64) -> Self {
        Self {
            state: LiveState::Ended,
            since: now,
            started: None,
            generation: None,
            dir: None,
            tool: None,
            ..self.clone()
        }
    }
}

/// What an activity should show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Desired {
    Show(Content),
    /// It ends. With the content it had, if known.
    End,
}

fn short(text: &str) -> Option<String> {
    let t = text.trim();
    (!t.is_empty()).then(|| truncate_chars(t, MAX_TEXT))
}

/// What an activity of a device whose detail level is `level` shows for the session `s`
/// (`None`: gone). `tool` is the masked name of the tool running.
pub(crate) fn desired(
    s: Option<&LiveSession>,
    facts: &Facts,
    tool: Option<String>,
    level: &str,
    now: u64,
) -> Desired {
    let Some(s) = s.filter(|s| s.rc) else {
        return Desired::End;
    };
    if level == "off" {
        return Desired::End;
    }
    let running = s.turn != TurnState::Idle;
    let (state, since) = if s.approval.is_some() {
        (LiveState::NeedsYou, facts.approval_at)
    } else if running {
        (
            LiveState::Running,
            facts.turn_started.max(facts.resolved_at),
        )
    } else {
        let since = if facts.idle {
            facts.idle_since
        } else {
            facts.connected_at
        };
        (LiveState::Idle, since)
    };
    let since = since.min(now);
    if state == LiveState::Idle && now >= since + IDLE_END && !s.approvals_pending && s.queued == 0
    {
        return Desired::End;
    }
    let standard = level == "standard";
    Desired::Show(Content {
        v: 1,
        agent: s.agent,
        label: s.label.as_deref().and_then(short),
        state,
        since,
        started: running.then_some(facts.turn_started.min(now)),
        generation: running.then_some(s.turn_gen),
        dir: if standard { short(&s.dir) } else { None },
        tool: if standard && state == LiveState::Running {
            tool.as_deref().and_then(short)
        } else {
            None
        },
    })
}

/// What was pushed to an activity last, kept with it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Sent {
    pub content: Content,
    pub at: u64,
    /// When priority-10 updates went, in the last hour.
    #[serde(default)]
    pub urgent: VecDeque<u64>,
    /// The address it went to; another one hasn't got it yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sig: Option<String>,
}

/// A push to an activity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Push {
    Update { content: Content, priority: u8 },
    End { content: Content },
}

impl Push {
    /// Whether two pushes do the same: the same content, or both an end (whose time
    /// differs).
    fn same(&self, other: &Push) -> bool {
        match (self, other) {
            (Push::End { .. }, Push::End { .. }) => true,
            (Push::Update { content: a, .. }, Push::Update { content: b, .. }) => a == b,
            _ => false,
        }
    }
}

/// What to do for an activity now: a push, or nothing until a time (if any).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    Push(Push),
    Wait(Option<u64>),
}

/// When an activity showing `content` has to be looked at again, whatever happens.
fn timer(content: &Content, sent_at: u64) -> Option<u64> {
    match content.state {
        LiveState::Running | LiveState::NeedsYou => Some(sent_at + KEEPALIVE),
        LiveState::Idle => Some(content.since + IDLE_END),
        LiveState::Ended => None,
    }
}

/// The content of an `end` for an activity nothing was pushed to yet.
fn bare_end(agent: Agent, now: u64) -> Content {
    Content {
        v: 1,
        agent,
        label: None,
        state: LiveState::Ended,
        since: now,
        started: None,
        generation: None,
        dir: None,
        tool: None,
    }
}

/// What an activity whose last push was `last` does about `desired` at `now`. `agent` is
/// the session's, for an `end` of an activity nothing was pushed to. `fresh`: its address
/// is new, and hasn't got anything yet (`last` went to an earlier one).
pub(crate) fn plan(
    desired: &Desired,
    last: Option<&Sent>,
    agent: Agent,
    now: u64,
    fresh: bool,
) -> Step {
    let content = match desired {
        Desired::End => {
            let content = last.map_or_else(|| bare_end(agent, now), |l| l.content.ended(now));
            return Step::Push(Push::End { content });
        }
        Desired::Show(c) => c,
    };
    let urgent_left = last.map_or(URGENT_PER_HOUR, |l| {
        URGENT_PER_HOUR.saturating_sub(l.urgent.iter().filter(|t| **t + HOUR > now).count())
    });
    let priority = |state_changed: bool| {
        if state_changed && content.state == LiveState::NeedsYou && urgent_left > 0 {
            10
        } else {
            5
        }
    };
    let Some(last) = last else {
        return Step::Push(Push::Update {
            content: content.clone(),
            priority: priority(true),
        });
    };
    if fresh {
        return Step::Push(Push::Update {
            content: content.clone(),
            priority: priority(last.content.state != content.state),
        });
    }
    if last.content == *content {
        return match timer(content, last.at) {
            Some(at) if content.state != LiveState::Idle && now >= at => Step::Push(Push::Update {
                content: content.clone(),
                priority: 5,
            }),
            // An idle activity past its end that stays (something is pending) waits for the
            // events that change that.
            Some(at) if at <= now => Step::Wait(None),
            t => Step::Wait(t),
        };
    }
    if last.content.state != content.state {
        return Step::Push(Push::Update {
            content: content.clone(),
            priority: priority(true),
        });
    }
    // Less detail (the level went down) goes at once too.
    let less = (last.content.dir.is_some() && content.dir.is_none())
        || (last.content.tool.is_some() && content.tool.is_none() && content.dir.is_none());
    let due = if less { now } else { last.at + UPDATE_EVERY };
    if now >= due {
        Step::Push(Push::Update {
            content: content.clone(),
            priority: 5,
        })
    } else {
        Step::Wait(Some(due))
    }
}

fn relevance(state: LiveState) -> u8 {
    match state {
        LiveState::NeedsYou => 100,
        LiveState::Running => 75,
        LiveState::Idle | LiveState::Ended => 25,
    }
}

/// The `liveactivity` payload of a push (docs/spec/04-transport.md#requests).
pub(crate) fn payload(push: &Push, now: u64) -> Value {
    match push {
        Push::Update { content, priority } => json!({
            "event": "update",
            "timestamp": now,
            "content-state": content,
            "priority": priority,
            "stale": now + STALE_AFTER,
            "relevance": relevance(content.state),
        }),
        Push::End { content } => json!({
            "event": "end",
            "timestamp": now,
            "content-state": content,
            "priority": 5,
            "dismiss": now,
        }),
    }
}

fn agent_name(a: Agent) -> &'static str {
    match a {
        Agent::Claude => "Claude",
        Agent::Codex => "Codex",
    }
}

/// The payload of a push-to-start: `content` (in `needs_you`) with the attributes.
/// The push-to-start alert's body, for a session with a name (`%@`) and without.
const START_NAMED: &str = "%@ needs you";
const START_UNNAMED: &str = "A session needs you";

pub(crate) fn start_payload(content: &Content, host_id: &str, reference: &str, now: u64) -> Value {
    // A key of the iOS app's catalog, so that iOS shows it in the app's language; each key is
    // its English text.
    let body = match &content.label {
        Some(label) => json!({"loc-key": START_NAMED, "loc-args": [label]}),
        None => json!({"loc-key": START_UNNAMED}),
    };
    json!({
        "event": "start",
        "timestamp": now,
        "content-state": content,
        "priority": 10,
        "stale": now + STALE_AFTER,
        "relevance": 100,
        "attributes-type": ATTRIBUTES_TYPE,
        "attributes": {"host": host_id, "ref": reference},
        "alert": {"title": agent_name(content.agent), "body": body},
        "input-push-token": true,
    })
}

/// Whether a device may get a push-to-start for `sid` at `now` (docs/spec/08-notifications.md#lifecycle),
/// given the activities and starts kept. Preferences and the foreground are checked by the
/// caller.
pub(crate) fn may_start(
    device_id: &str,
    sid: &str,
    activities: &[LiveRec],
    starts: &[LiveStartRec],
    now: u64,
) -> bool {
    // Its activities, those waiting for a new token included.
    let tracked = activities.iter().any(|a| {
        a.device_id == device_id
            && a.session_id == sid
            && !a.ended
            && !a.replaced
            && a.created_at + LIVE_LIFETIME > now
    });
    let recent: Vec<&LiveStartRec> = starts
        .iter()
        .filter(|s| s.device_id == device_id && s.created_at + HOUR > now)
        .collect();
    !tracked
        && !recent.iter().any(|s| s.session_id == sid)
        && recent.len() < STARTS_PER_HOUR
        && has_room(device_id, activities, starts, None, now)
}

/// Whether a device has room for another activity: its activities, and those started for
/// it whose tokens haven't come (but `except`'s), fewer than 16.
fn has_room(
    device_id: &str,
    activities: &[LiveRec],
    starts: &[LiveStartRec],
    except: Option<&str>,
    now: u64,
) -> bool {
    let live = activities
        .iter()
        .filter(|a| a.device_id == device_id && !a.ended && a.created_at + LIVE_LIFETIME > now)
        .count();
    let waiting = starts
        .iter()
        .filter(|s| {
            s.device_id == device_id
                && s.activity.is_none()
                && s.created_at + HOUR > now
                && Some(s.ref_id.as_str()) != except
        })
        .count();
    live + waiting < MAX_LIVE_PER_DEVICE
}

/// Whether an activity of `device_id` showing `sid` is still to end, for a reason other
/// than being replaced: the session is gone or rc off, the device turned Live Activities
/// off, or, for an end made because the session had been idle long enough after turn
/// `idle_gen`, it is still idle after that turn with nothing pending (a turn that ran since
/// makes it newly idle).
fn end_due(e: &Engine, device_id: &str, sid: &str, idle_gen: Option<i64>) -> bool {
    match e.live_session(sid) {
        None => true,
        Some(s) => {
            !s.rc
                || e.push_prefs(device_id).live_activity == "off"
                || (idle_gen == Some(s.turn_gen)
                    && s.turn == TurnState::Idle
                    && !s.approvals_pending
                    && s.queued == 0)
        }
    }
}

/// Key of an activity: device, activity id.
type Key = (String, String);

/// What the task keeps per activity, for one address of it.
#[derive(Debug)]
struct Runtime {
    /// The address its pushes go to.
    sig: String,
    last: Option<Sent>,
    /// `last` went to another address: this one gets the content at once.
    fresh: bool,
    /// No push before this time: `Retry-After`.
    hold_until: u64,
    /// A push the gateway couldn't be reached for: tries so far, and when to try again.
    retry: Option<(Push, u8, u64)>,
    /// A push that won't go: the gateway refused it, or couldn't be reached often enough.
    /// Tried again only once the content changes.
    given_up: Option<Push>,
}

impl Runtime {
    fn new(rec: &LiveRec, sig: String) -> Self {
        let last: Option<Sent> = rec
            .sent
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok());
        Self {
            fresh: last
                .as_ref()
                .is_some_and(|l| l.sig.as_deref() != Some(&sig)),
            sig,
            last,
            hold_until: 0,
            retry: None,
            given_up: None,
        }
    }
}

impl Runtime {
    /// Takes in what went to an earlier address of the activity, as the task has it.
    fn carry(&mut self, old: Sent) {
        let mut urgent: Vec<u64> = old.urgent.iter().copied().collect();
        let newer = match &self.last {
            Some(last) => {
                urgent.extend(last.urgent.iter().copied());
                old.at > last.at
            }
            None => true,
        };
        urgent.sort_unstable();
        urgent.dedup();
        if newer {
            self.last = Some(old);
        }
        if let Some(last) = &mut self.last {
            last.urgent = urgent.into();
            self.fresh = last.sig.as_deref() != Some(&self.sig);
        }
    }
}

/// A send, finished.
struct Done {
    key: Key,
    sig: String,
    push: Push,
    at: u64,
    result: Result<(), SendFailure>,
}

/// A push-to-start, finished.
struct Started {
    device_id: String,
    ref_id: String,
    /// The approval it was for, and the tries so far.
    sid: String,
    n: i64,
    tries: u8,
    result: Result<(), SendFailure>,
}

enum Finished {
    Push(Done),
    Start(Started),
    /// The `end` of a revoked device's activity, finished.
    Withdrawn(Key, Result<(), SendFailure>),
}

#[derive(Default)]
struct Live {
    rows: Vec<LiveRec>,
    runtime: HashMap<Key, Runtime>,
    facts: HashMap<String, Facts>,
    /// Something changed since the last step.
    dirty: bool,
    /// When the next step is due anyway.
    next_due: Option<u64>,
    pruned: u64,
    /// Push-to-starts to try again: device, session, approval, tries so far, when.
    start_again: Vec<(String, String, i64, u8, u64)>,
    /// Activities with a push on its way, to whichever of their addresses: each has one at
    /// a time, so that what follows a change leaves after what was on its way.
    busy: HashSet<Key>,
    /// The `timestamp` of each activity's latest push; the next one's is later, so that
    /// ActivityKit takes pushes in the order they were made.
    stamps: HashMap<Key, u64>,
    /// The activities of revoked devices, each to get one `end` once nothing else is on its
    /// way to it.
    withdrawals: Vec<LiveRec>,
}

fn key(rec: &LiveRec) -> Key {
    (rec.device_id.clone(), rec.activity.clone())
}

/// Follows the engine's events and keeps each Live Activity current, until the engine
/// stops.
pub(crate) async fn run(push: PushService) {
    let (mut events, mut changes) = {
        let e = push.engine();
        (e.subscribe(), e.watch_live())
    };
    let mut live = Live::default();
    live.reload(&push);
    let (done_tx, mut done) = tokio::sync::mpsc::unbounded_channel::<Finished>();
    loop {
        let now = push.now();
        let next = live
            .next_due
            .unwrap_or(u64::MAX)
            .min(live.pruned + PRUNE_EVERY);
        let wait =
            Duration::from_secs(next.saturating_sub(now).max(if live.dirty { 0 } else { 1 }));
        let first = tokio::select! {
            r = events.recv() => Some(r),
            r = changes.changed() => {
                if r.is_err() {
                    return;
                }
                live.reload(&push);
                None
            }
            Some(f) = done.recv() => {
                live.finished(&push, f);
                None
            }
            () = tokio::time::sleep(wait) => None,
        };
        let mut next_event = first;
        while let Some(r) = next_event {
            match r {
                Ok(ev) => live.event(&push, &ev, &done_tx),
                Err(RecvError::Lagged(n)) => {
                    tracing::warn!(missed = n, "Live Activities missed events; reading the log");
                    live.facts.clear();
                    live.dirty = true;
                    // Approvals that opened meanwhile may want a push-to-start.
                    let open = push.engine().live_open_approvals();
                    for (sid, n) in open {
                        live.remote_start(&push, &sid, n, None, 0, &done_tx);
                    }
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
        while let Ok(f) = done.try_recv() {
            live.finished(&push, f);
        }
        live.step(&push, &done_tx);
    }
}

impl Live {
    /// Reads the activities kept again, and ends those of revoked devices.
    fn reload(&mut self, push: &PushService) {
        let (rows, withdrawals) = {
            let mut e = push.engine();
            (e.live_activities(), e.take_live_withdrawals())
        };
        let mut keep = HashSet::new();
        for rec in &rows {
            let Some(address) = &rec.address else {
                continue;
            };
            let k = key(rec);
            keep.insert(k.clone());
            match self.runtime.get(&k) {
                Some(r) if r.sig == address.sig => {}
                // A new address: its content goes at once. What went to the address before
                // may not be kept yet (its result came before the new address): it counts.
                _ => {
                    let mut rt = Runtime::new(rec, address.sig.clone());
                    if let Some(old) = self.runtime.remove(&k).and_then(|r| r.last) {
                        rt.carry(old);
                    }
                    self.runtime.insert(k, rt);
                }
            }
        }
        self.runtime.retain(|k, _| keep.contains(k));
        self.rows = rows;
        self.dirty = true;
        self.withdrawals.extend(withdrawals);
    }

    /// The `timestamp` of a push to `k` made at `now`, whose last one went at `last`: later
    /// than every earlier one.
    fn stamp(&self, k: &Key, last: Option<u64>, now: u64) -> u64 {
        let prev = self.stamps.get(k).copied().or(last).unwrap_or(0);
        now.max(prev + 1)
    }

    /// Sends the `end` of each revoked device's activity that has nothing on its way.
    fn withdraw(
        &mut self,
        push: &PushService,
        done: &tokio::sync::mpsc::UnboundedSender<Finished>,
    ) {
        let now = push.now();
        for rec in std::mem::take(&mut self.withdrawals) {
            let k = key(&rec);
            // One at a time, after what is on its way (another end of it included).
            if self.busy.contains(&k) || self.stamps.get(&k).is_some_and(|t| *t >= now + MAX_AHEAD)
            {
                self.withdrawals.push(rec);
                continue;
            }
            let Some(address) = rec.address.clone() else {
                continue;
            };
            if rec.expires <= now || rec.created_at + LIVE_LIFETIME <= now {
                continue;
            }
            // Ended meanwhile (by an end that was on its way): nothing more.
            if push
                .engine()
                .live_activity(&rec.device_id, &rec.activity)
                .is_none_or(|r| r.ended)
            {
                continue;
            }
            let last = rec
                .sent
                .as_deref()
                .and_then(|s| serde_json::from_str::<Sent>(s).ok());
            let at = self.stamp(&k, last.as_ref().map(|l| l.at), now);
            self.stamps.insert(k.clone(), at);
            let agent = push
                .engine()
                .live_session(&rec.session_id)
                .map_or(Agent::Claude, |s| s.agent);
            let content = last.map_or_else(|| bare_end(agent, at), |l| l.content.ended(at));
            let to = Recipient {
                id: rec.device_id.clone(),
                name: rec.device_id.clone(),
                box_key: Vec::new(),
                address,
                slot: format!("{}{}", crate::engine::LIVE_SLOT, rec.activity),
                paired: false,
            };
            self.busy.insert(k.clone());
            let push = push.clone();
            let done = done.clone();
            tokio::spawn(async move {
                let p = Push::End { content };
                let result =
                    match push.prepare_liveactivity(&to, &payload(&p, at), at + PUSH_EXPIRES_IN) {
                        Ok(prepared) => push.post(&to, prepared).await,
                        Err(e) => Err(e),
                    };
                tracing::info!(
                    ok = result.is_ok(),
                    "ended a Live Activity of a revoked device"
                );
                let _ = done.send(Finished::Withdrawn(k, result));
            });
        }
        if !self.withdrawals.is_empty() {
            self.due(now + 1);
        }
    }

    /// A session event: its facts, and the activities that show it.
    fn event(
        &mut self,
        push: &PushService,
        ev: &Event,
        done: &tokio::sync::mpsc::UnboundedSender<Finished>,
    ) {
        if ev.s.is_empty() {
            return;
        }
        if let Some(f) = self.facts.get_mut(&ev.s) {
            f.fold(ev);
        }
        let relevant = matches!(
            ev.body,
            EventBody::TurnUpdated { .. }
                | EventBody::ApprovalRequested { .. }
                | EventBody::ApprovalResolved { .. }
                | EventBody::ToolStarted { .. }
                | EventBody::ToolFinished { .. }
                | EventBody::SessionUpdated { .. }
                | EventBody::SessionConnected { .. }
                | EventBody::SessionDisconnected { .. }
                | EventBody::PromptState { .. }
        );
        if relevant && self.rows.iter().any(|r| r.session_id == ev.s) {
            self.dirty = true;
        }
        if let EventBody::ApprovalRequested { n, .. } = &ev.body {
            self.remote_start(push, &ev.s, *n, None, 0, done);
        }
    }

    /// The session's facts, read from the log the first time.
    fn facts(&mut self, push: &PushService, sid: &str) -> &mut Facts {
        if !self.facts.contains_key(sid) {
            let mut f = Facts::default();
            let (rows, last) = {
                let e = push.engine();
                (e.live_facts(sid, FACTS_FROM_LOG), e.last_seq(sid))
            };
            for r in rows.iter().rev() {
                f.fold_row(r);
            }
            // The events between are of no account here; those that follow come as events.
            f.seq = f.seq.max(last);
            self.facts.insert(sid.to_owned(), f);
        }
        self.facts.get_mut(sid).expect("just inserted")
    }

    /// Works out what each activity shows, and sends what is due.
    fn step(&mut self, push: &PushService, done: &tokio::sync::mpsc::UnboundedSender<Finished>) {
        let now = push.now();
        if now >= self.pruned + PRUNE_EVERY {
            self.pruned = now;
            push.engine().prune_live(now);
            let sids: HashSet<String> = self.rows.iter().map(|r| r.session_id.clone()).collect();
            self.facts.retain(|s, _| sids.contains(s));
            self.stamps.retain(|_, at| *at + HOUR > now);
            self.reload(push);
        }
        if !self.dirty && self.next_due.is_none_or(|due| now < due) {
            return;
        }
        self.dirty = false;
        self.next_due = None;
        self.withdraw(push, done);
        let (due_starts, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.start_again)
            .into_iter()
            .partition(|(_, _, _, _, at)| *at <= now);
        self.start_again = later;
        if let Some(at) = self.start_again.iter().map(|(.., at)| *at).min() {
            self.due(at);
        }
        for (device, sid, n, tries, _) in due_starts {
            self.remote_start(push, &sid, n, Some(&device), tries, done);
        }
        let mut prefs: HashMap<String, PushPrefs> = HashMap::new();
        let rows = self.rows.clone();
        for rec in rows {
            let Some(address) = rec.address.clone() else {
                continue;
            };
            // An address that ended (iOS won't take it), or an activity iOS has ended.
            if rec.ended || rec.expires <= now || rec.created_at + LIVE_LIFETIME <= now {
                continue;
            }
            let k = key(&rec);
            let Some(rt) = self.runtime.get(&k) else {
                continue;
            };
            if self.busy.contains(&k) || rt.sig != address.sig {
                continue;
            }
            if rt.hold_until > now {
                let at = rt.hold_until;
                self.due(at);
                continue;
            }
            let (session, level, device) = {
                let e = push.engine();
                let session = e.live_session(&rec.session_id);
                let level = prefs
                    .entry(rec.device_id.clone())
                    .or_insert_with(|| e.push_prefs(&rec.device_id))
                    .live_activity
                    .clone();
                let device = e
                    .active_device(&rec.device_id)
                    .filter(|d| push.same_enrollment(&e, d));
                (session, level, device)
            };
            let Some(device) = device else {
                continue;
            };
            let desired = if rec.replaced {
                Desired::End
            } else {
                let facts = self.facts(push, &rec.session_id);
                if let Some(s) = &session {
                    facts.sync(s, now);
                }
                let facts = facts.clone();
                let tool = facts.tool().map(|name| push.engine().mask(name));
                desired(session.as_ref(), &facts, tool, &level, now)
            };
            let agent = session.as_ref().map_or(Agent::Claude, |s| s.agent);
            // An end for having been idle long enough holds only while no turn has run since.
            let idle_gen = session
                .as_ref()
                .filter(|s| s.rc && !rec.replaced && level != "off")
                .map(|s| s.turn_gen);
            // Made as of its timestamp, which is later than the last push's.
            let last_at = self.runtime[&k].last.as_ref().map(|l| l.at);
            let at = self.stamp(&k, last_at, now);
            if at > now + MAX_AHEAD {
                self.due(at - MAX_AHEAD);
                continue;
            }
            let rt = self.runtime.get_mut(&k).expect("checked");
            let step = plan(&desired, rt.last.as_ref(), agent, at, rt.fresh);
            let p = match step {
                Step::Wait(at) => {
                    // What it shows is what went last: a push held back is obsolete.
                    rt.given_up = None;
                    rt.retry = None;
                    if let Some(at) = at {
                        self.due(at);
                    }
                    continue;
                }
                Step::Push(p) => p,
            };
            if rt.given_up.as_ref().is_some_and(|g| g.same(&p)) {
                continue;
            }
            match &rt.retry {
                // The same push as the one that failed waits for its retry; anything else
                // goes now.
                Some((r, _, at)) if r.same(&p) && *at > now => {
                    let at = *at;
                    self.due(at);
                    continue;
                }
                Some((r, _, _)) if r.same(&p) => {}
                _ => rt.retry = None,
            }
            // Something else goes now: what was given up before is obsolete.
            rt.given_up = None;
            self.stamps.insert(k.clone(), at);
            self.busy.insert(k.clone());
            let push = push.clone();
            let done = done.clone();
            let sig = address.sig.clone();
            tokio::spawn(async move {
                let result = push
                    .send_live(&device, &k.1, &address, &p, at, &level, idle_gen)
                    .await;
                let _ = done.send(Finished::Push(Done {
                    key: k,
                    sig,
                    push: p,
                    at,
                    result,
                }));
            });
        }
    }

    fn due(&mut self, at: u64) {
        self.next_due = Some(self.next_due.map_or(at, |d| d.min(at)));
    }

    fn finished(&mut self, push: &PushService, f: Finished) {
        match f {
            Finished::Push(d) => self.pushed(push, d),
            Finished::Withdrawn(k, result) => {
                self.busy.remove(&k);
                self.dirty = true;
                // An end that went leaves an end marker; one that didn't isn't tried again.
                if result.is_ok() {
                    self.forget(push, &k);
                }
            }
            Finished::Start(s) => {
                // Sent, or maybe sent: its reference stays, so the session gets no other.
                if matches!(s.result, Ok(()) | Err(SendFailure::Failed(_))) {
                    return;
                }
                let again = match &s.result {
                    Err(SendFailure::RateLimited(after)) => Some(*after),
                    Err(SendFailure::Unreachable(_) | SendFailure::NoRoute) => Some(10),
                    // Something changed as it left (its address, say): looked at again.
                    Err(SendFailure::NotPaired) => Some(1),
                    _ => None,
                };
                tracing::info!(error = ?s.result.err(), "a Live Activity start wasn't sent");
                push.engine().drop_live_start(&s.device_id, &s.ref_id);
                // Tried again while the approval stays open, with everything checked again.
                let queued = self
                    .start_again
                    .iter()
                    .any(|(d, sid, n, ..)| *d == s.device_id && *sid == s.sid && *n == s.n);
                if let Some(after) = again
                    && s.tries + 1 < START_TRIES
                    && !queued
                {
                    let at = push.now() + after.max(1);
                    self.start_again
                        .push((s.device_id, s.sid, s.n, s.tries + 1, at));
                    self.due(at);
                }
            }
        }
    }

    /// Applies the outcome of a push.
    fn pushed(&mut self, push: &PushService, d: Done) {
        self.busy.remove(&d.key);
        self.dirty = true;
        let now = push.now();
        let is_end = matches!(d.push, Push::End { .. });
        // An end the gateway took ends the activity, whichever address it has now.
        if is_end && d.result.is_ok() {
            self.forget(push, &d.key);
            return;
        }
        let Some(rt) = self.runtime.get_mut(&d.key) else {
            return;
        };
        // An update that went (a 5xx may have come after APNs took it).
        let went = !is_end && matches!(d.result, Ok(()) | Err(SendFailure::Failed(_)));
        // Sent to an address that has been replaced since: the new one has its own state,
        // but the hourly budget of priority-10 updates is the activity's.
        if rt.sig != d.sig {
            if went && let Push::Update { content, priority } = &d.push {
                match rt.last.as_mut() {
                    Some(last) if *priority == 10 => last.urgent.push_back(d.at),
                    Some(_) => {}
                    None => {
                        rt.last = Some(Sent {
                            content: content.clone(),
                            at: d.at,
                            urgent: if *priority == 10 {
                                VecDeque::from([d.at])
                            } else {
                                VecDeque::new()
                            },
                            sig: Some(d.sig.clone()),
                        });
                        rt.fresh = true;
                    }
                }
                let text = serde_json::to_string(&rt.last).unwrap_or_default();
                push.engine()
                    .set_live_sent(&d.key.0, &d.key.1, &rt.sig, &text);
            }
            return;
        }
        if went {
            rt.retry = None;
            rt.given_up = None;
            if let Push::Update { content, priority } = &d.push {
                let mut urgent = rt.last.take().map(|l| l.urgent).unwrap_or_default();
                urgent.retain(|t| *t + HOUR > d.at);
                if *priority == 10 {
                    urgent.push_back(d.at);
                }
                rt.last = Some(Sent {
                    content: content.clone(),
                    at: d.at,
                    urgent,
                    sig: Some(d.sig.clone()),
                });
                rt.fresh = false;
            }
            let text = serde_json::to_string(&rt.last).unwrap_or_default();
            push.engine()
                .set_live_sent(&d.key.0, &d.key.1, &d.sig, &text);
            return;
        }
        match d.result {
            Ok(()) => {}
            Err(SendFailure::Gone) => {
                tracing::info!("the gateway dropped a Live Activity's address");
                push.engine().live_address_gone(&d.key.0, &d.key.1, &d.sig);
                self.runtime.remove(&d.key);
                if let Some(row) = self
                    .rows
                    .iter_mut()
                    .find(|r| r.device_id == d.key.0 && r.activity == d.key.1)
                {
                    row.address = None;
                }
            }
            Err(SendFailure::RateLimited(after)) => rt.hold_until = now + after,
            // It changed meanwhile (ended, replaced, another address or level, paired anew):
            // looked at again shortly, from what is kept then.
            Err(SendFailure::NotPaired) => rt.hold_until = now + 1,
            // An end is tried again until the gateway takes it (or the activity is past its
            // address or its 8 hours); an update, a few times.
            Err(SendFailure::Unreachable(_) | SendFailure::NoRoute | SendFailure::Failed(_)) => {
                let tries = match &rt.retry {
                    Some((r, n, _)) if r.same(&d.push) => n.saturating_add(1),
                    _ => 1,
                };
                if !is_end && tries > UNREACHABLE_TRIES {
                    tracing::info!("gave up a Live Activity push: the gateway can't be reached");
                    rt.retry = None;
                    rt.given_up = Some(d.push);
                } else {
                    let at = now + (5u64 << (tries.min(5) - 1)).min(60);
                    rt.retry = Some((d.push, tries, at));
                }
            }
            Err(e @ (SendFailure::Refused(_) | SendFailure::TooLarge)) => {
                tracing::warn!(error = ?e, "a Live Activity push was refused");
                rt.retry = None;
                rt.given_up = Some(d.push);
            }
        }
    }

    /// An activity whose `end` went: kept only as ended.
    fn forget(&mut self, push: &PushService, k: &Key) {
        push.engine().forget_live_activity(&k.0, &k.1);
        self.runtime.remove(k);
        self.rows
            .retain(|r| !(r.device_id == k.0 && r.activity == k.1));
    }

    /// A push-to-start for each device that wants one (or for `only`), when approval `n`
    /// of `sid` opens (docs/spec/08-notifications.md#lifecycle). `tries`: of an earlier one
    /// held back.
    fn remote_start(
        &mut self,
        push: &PushService,
        sid: &str,
        n: i64,
        only: Option<&str>,
        tries: u8,
        done: &tokio::sync::mpsc::UnboundedSender<Finished>,
    ) {
        let now = push.now();
        let Some(host_id) = push.0.keys.as_ref().map(|k| k.id_text()) else {
            return;
        };
        let (session, devices, activities, starts) = {
            let e = push.engine();
            let Some(s) = e
                .live_session(sid)
                .filter(|s| s.rc && s.approval == Some(n))
            else {
                return;
            };
            (s, e.alert_devices(), e.live_activities(), e.live_starts())
        };
        let mut starts = starts;
        for d in devices {
            if only.is_some_and(|o| o != d.device.id) {
                continue;
            }
            let prefs = &d.prefs;
            if !prefs.live_activity_start
                || prefs.live_activity == "off"
                || prefs.quiet.is_some_and(|q| q.contains(now))
                || !may_start(&d.device.id, sid, &activities, &starts, now)
            {
                continue;
            }
            let to = {
                let e = push.engine();
                if e.device_in_foreground(&d.device.id) || !push.same_enrollment(&e, &d.device) {
                    continue;
                }
                match e.device_address(&d.device.id, "ios-start", now) {
                    Some(address) => Recipient {
                        id: d.device.id.clone(),
                        name: d.device.name.clone(),
                        box_key: d.device.box_key.clone(),
                        address,
                        slot: "ios-start".into(),
                        paired: true,
                    },
                    None => continue,
                }
            };
            let facts = {
                let f = self.facts(push, sid);
                f.sync(&session, now);
                f.clone()
            };
            let Desired::Show(content) =
                desired(Some(&session), &facts, None, &prefs.live_activity, now)
            else {
                continue;
            };
            let mut id = [0u8; 16];
            OsRng.fill_bytes(&mut id);
            let ref_id = b64(&id);
            let Some(reference) = seal_reference(push, &d.device, &ref_id, sid, now) else {
                continue;
            };
            let rec = LiveStartRec {
                device_id: d.device.id.clone(),
                ref_id: ref_id.clone(),
                session_id: sid.to_owned(),
                created_at: now,
                activity: None,
            };
            if !push.engine().put_live_start(&rec) {
                continue;
            }
            starts.push(rec);
            let payload = start_payload(&content, &host_id, &reference, now);
            let push = push.clone();
            let done = done.clone();
            let device = d.device.clone();
            let sid = sid.to_owned();
            let level = prefs.live_activity.clone();
            tokio::spawn(async move {
                // Everything that decided it still holds as it leaves.
                let still = |e: &Engine| {
                    let now = push.now();
                    let prefs = e.push_prefs(&device.id);
                    push.same_enrollment(e, &device)
                        && !e.device_in_foreground(&device.id)
                        && prefs.live_activity_start
                        && prefs.live_activity == level
                        && !prefs.quiet.is_some_and(|q| q.contains(now))
                        && has_room(
                            &device.id,
                            &e.live_activities_of(&device.id),
                            &e.live_starts(),
                            Some(&ref_id),
                            now,
                        )
                        && e.live_session(&sid)
                            .is_some_and(|s| s.rc && s.approval == Some(n))
                        && e.device_address(&device.id, "ios-start", now)
                            .is_some_and(|a| a.sig == to.address.sig)
                        && !e.live_activities_of(&device.id).iter().any(|a| {
                            a.session_id == sid
                                && !a.ended
                                && !a.replaced
                                && a.created_at + LIVE_LIFETIME > now
                        })
                };
                let result = match push.prepare_liveactivity(&to, &payload, now + PUSH_EXPIRES_IN) {
                    Ok(prepared) => push.post_if(&to, prepared, still).await,
                    Err(e) => Err(e),
                };
                if result.is_ok() {
                    tracing::info!(device = device.name, "started a Live Activity");
                }
                let _ = done.send(Finished::Start(Started {
                    device_id: device.id,
                    ref_id,
                    sid,
                    n,
                    tries,
                    result,
                }));
            });
        }
    }
}

/// The sealed reference of a push-to-start: `{"t": "liveactivity.start", "id", "s", "at"}`,
/// from the host to the device, base64url.
fn seal_reference(
    push: &PushService,
    device: &DeviceRec,
    ref_id: &str,
    sid: &str,
    now: u64,
) -> Option<String> {
    let keys = push.0.keys.clone()?;
    let device_id = decode_id(&device.id).ok()?;
    let plaintext = json!({"t": "liveactivity.start", "id": ref_id, "s": sid, "at": now});
    let sealed = sealed::seal(
        Kind::Push,
        &keys.id,
        &device_id,
        &keys.sign,
        &device.box_key,
        plaintext.to_string().as_bytes(),
        &mut OsRng,
    )
    .ok()?;
    Some(b64(&sealed))
}

impl PushService {
    /// Sends one push to an activity of `device`, if it still holds as the push leaves:
    /// the device paired as it was, the activity kept with that address and, for an update,
    /// neither replaced nor of a device whose detail level is no longer `level`; for an
    /// end, still due ([`end_due`], with `idle_gen`). `now` is its `timestamp`.
    #[allow(clippy::too_many_arguments)]
    async fn send_live(
        &self,
        device: &DeviceRec,
        activity: &str,
        address: &Signed,
        p: &Push,
        now: u64,
        level: &str,
        idle_gen: Option<i64>,
    ) -> Result<(), SendFailure> {
        let to = Recipient {
            id: device.id.clone(),
            name: device.name.clone(),
            box_key: device.box_key.clone(),
            address: address.clone(),
            slot: format!("{}{activity}", crate::engine::LIVE_SLOT),
            paired: false,
        };
        let prepared = self.prepare_liveactivity(&to, &payload(p, now), now + PUSH_EXPIRES_IN)?;
        self.post_if(&to, prepared, |e: &Engine| {
            let now = self.now();
            self.same_enrollment(e, device)
                && e.live_activity(&device.id, activity).is_some_and(|r| {
                    let usable = !r.ended
                        && r.address.as_ref().is_some_and(|a| a.sig == address.sig)
                        && r.expires > now
                        && r.created_at + LIVE_LIFETIME > now;
                    usable
                        && match p {
                            Push::Update { .. } => {
                                !r.replaced
                                    && e.push_prefs(&device.id).live_activity == level
                                    && e.live_session(&r.session_id).is_some_and(|s| s.rc)
                            }
                            Push::End { .. } => {
                                r.replaced || end_due(e, &device.id, &r.session_id, idle_gen)
                            }
                        }
                })
        })
        .await
    }
}

#[cfg(test)]
mod tests;
