//! Side chats (docs/spec/02-agent-adapters.md#side-chats): the questions devices ask beside a
//! session's conversation (`side.ask`, and `/btw` by itself), and what `side.updated` says of
//! them. `crate::side` has them answered. The event log is the history: it is read back as
//! the daemon starts.

use denrei_proto::{Agent, MAX_SIDE_QUESTION, SidePartial, SideState, Text};

use super::*;
use crate::launch::slash;
use crate::side::{Action, Ask, Chat, Exchange, trim};

/// How many side questions of a session are answered at once.
const MAX_ASKING: usize = 2;
/// The longest id of a side chat (a UUID the device makes).
const MAX_SIDE_ID: usize = 64;

/// A question on its way.
struct Asking {
    sid: String,
    /// Its side chat (`None`: `/btw`).
    side: Option<String>,
    question: String,
    /// Claude Code: the run of the daemon's process that is asked.
    run: Option<u64>,
}

pub struct SideChats {
    /// The answered questions of each side chat, by session and side chat, oldest first.
    answered: HashMap<(String, String), Vec<Exchange>>,
    /// The questions on their way, by `command_id`.
    asking: HashMap<String, Asking>,
    /// The side chats something may be kept for at the runner, each with its session.
    open: HashMap<Chat, String>,
    /// The last event of each session's conversation, side chats left out (`Ask::moved`).
    moved: HashMap<String, i64>,
    /// What the runner is to do once the state behind it is stored.
    actions: Vec<Action>,
    tx: Option<mpsc::UnboundedSender<Action>>,
    partials: broadcast::Sender<SidePartial>,
}

impl Default for SideChats {
    fn default() -> Self {
        Self {
            answered: HashMap::new(),
            asking: HashMap::new(),
            open: HashMap::new(),
            moved: HashMap::new(),
            actions: Vec::new(),
            tx: None,
            partials: broadcast::channel(64).0,
        }
    }
}

impl SideChats {
    /// Session `sid` logged `body` as event `seq`.
    pub(super) fn logged(&mut self, sid: &str, seq: i64, body: &EventBody) {
        if matches!(
            body,
            EventBody::MessageUser { .. }
                | EventBody::MessageAssistant { .. }
                | EventBody::ToolStarted { .. }
                | EventBody::ToolFinished { .. }
                | EventBody::TurnUpdated { .. }
        ) {
            self.moved.insert(sid.to_owned(), seq);
        }
    }

    /// Whether run `run` of a process is asked something: it stays until that is over. A side
    /// chat of a Codex session has a fork of its own, and keeps no thread from being let go of.
    pub(super) fn asks_run(&self, run: u64) -> bool {
        self.asking.values().any(|a| a.run == Some(run))
    }

    /// Whether session `sid` has a side chat something is asked in, or may be kept for.
    pub(super) fn is_open(&self, sid: &str) -> bool {
        self.open.values().any(|s| s == sid)
    }

    /// Nothing more is done (`commit`).
    pub(super) fn drop_actions(&mut self) {
        self.actions.clear();
    }

    /// Session `sid` is forgotten.
    pub(super) fn purged(&mut self, sid: &str) {
        self.answered.retain(|(s, _), _| s != sid);
        self.moved.remove(sid);
    }

    /// Takes in the logged question `asked` of side chat `side`, answered with `answer`.
    fn keep(&mut self, sid: &str, side: &str, question: String, answer: String) {
        let key = (sid.to_owned(), side.to_owned());
        let list = self.answered.entry(key).or_default();
        list.push(Exchange { question, answer });
        trim(list);
    }
}

/// Which side chat question `command_id` of session `sid` is of.
fn chat_of(sid: &str, side: Option<&str>, command_id: &str) -> Chat {
    match side {
        Some(side) => Chat::Side {
            sid: sid.to_owned(),
            side: side.to_owned(),
        },
        None => Chat::Once(command_id.to_owned()),
    }
}

/// How many questions `before` gives.
const SIDE_HISTORY: usize = 20;

/// Of a session's `side.updated` events, those up to `after` that belong to its last
/// `SIDE_HISTORY` questions asked by then, in order. What is still to come of one of them comes
/// after `after`.
pub(super) fn before(events: Vec<Event>, after: i64) -> Vec<Event> {
    let mut asked: Vec<String> = Vec::new();
    let mut kept: Vec<Event> = Vec::new();
    for ev in events.into_iter().filter(|ev| ev.seq <= after) {
        let EventBody::SideUpdated {
            side,
            command_id,
            state,
            ..
        } = &ev.body
        else {
            continue;
        };
        match state {
            SideState::Cleared => {
                let over = |k: &Event| matches!(&k.body, EventBody::SideUpdated { side: s, .. } if s == side);
                kept.retain(|k| !over(k));
                continue;
            }
            SideState::Asking => asked.push(command_id.clone()),
            // One whose question the log no longer has says nothing.
            _ if !asked.contains(command_id) => continue,
            _ => {}
        }
        kept.push(ev);
    }
    let id = |ev: &Event| match &ev.body {
        EventBody::SideUpdated { command_id, .. } => command_id.clone(),
        _ => String::new(),
    };
    asked.retain(|a| kept.iter().any(|k| id(k) == *a));
    let last = &asked[asked.len().saturating_sub(SIDE_HISTORY)..];
    kept.retain(|k| last.contains(&id(k)));
    kept
}

/// The event of question `command_id` in state `state`.
fn updated(side: &str, command_id: &str, state: SideState) -> EventBody {
    EventBody::SideUpdated {
        side: side.to_owned(),
        command_id: command_id.to_owned(),
        state,
        question: None,
        answer: None,
        reason: None,
        detail: None,
    }
}

fn failed(side: &str, command_id: &str, why: Text) -> EventBody {
    let (reason, detail) = why.into_parts();
    EventBody::SideUpdated {
        side: side.to_owned(),
        command_id: command_id.to_owned(),
        state: SideState::Failed,
        question: None,
        answer: None,
        reason: Some(reason),
        detail,
    }
}

impl Engine {
    /// Hands the engine the queue of what answers side questions (`crate::side::run`).
    pub fn set_side_runner(&mut self, tx: mpsc::UnboundedSender<Action>) {
        self.side.tx = Some(tx);
        self.send_side_actions();
    }

    pub(super) fn send_side_actions(&mut self) {
        let Some(tx) = &self.side.tx else {
            return;
        };
        for a in self.side.actions.drain(..) {
            let _ = tx.send(a);
        }
    }

    /// The daemon stops: the runner's queue closes, and with it what it has asked.
    pub fn stop_side_runner(&mut self) {
        self.side.tx = None;
    }

    /// Whether question `command_id` still waits for its answer.
    pub fn side_asked(&self, command_id: &str) -> bool {
        self.side.asking.contains_key(command_id)
    }

    /// The runner's actions so far (tests).
    #[cfg(test)]
    pub fn take_side_actions(&mut self) -> Vec<Action> {
        std::mem::take(&mut self.side.actions)
    }

    /// What the launch of session `sid` keeps of what its Codex thread started (tests).
    #[cfg(test)]
    pub fn launch_work(&self, sid: &str) -> Vec<crate::store::CodexWork> {
        self.owned_launch(sid)
            .map(|l| l.rec.codex_work.clone())
            .unwrap_or_default()
    }

    /// What is written of answers before they are complete.
    pub fn subscribe_side(&self) -> broadcast::Receiver<SidePartial> {
        self.side.partials.subscribe()
    }

    /// `side.ask`, `side.cancel` and `side.clear`.
    pub(super) fn side_command(&mut self, cmd: &Command) -> CommandResult {
        let id = cmd.command_id.as_str();
        let err = |code: &str, why: Text| CommandResult::err(id, code, why);
        let (sid, side) = match &cmd.op {
            CommandOp::SideAsk { s, side, .. }
            | CommandOp::SideCancel { s, side, .. }
            | CommandOp::SideClear { s, side } => (s.as_str(), side.as_str()),
            _ => return err("bad_request", Text::plain("not a side chat's command")),
        };
        if !self.sessions.contains_key(sid) {
            return err("no_session", Text::unknown_session());
        }
        let valid = |c: char| c.is_ascii_alphanumeric() || c == '-';
        if side.is_empty() || side.len() > MAX_SIDE_ID || !side.chars().all(valid) {
            return err("bad_request", Text::plain("not a side chat's id"));
        }
        // The question of this side chat on its way, if there is one.
        let asking = self
            .side
            .asking
            .iter()
            .find(|(_, a)| a.sid == sid && a.side.as_deref() == Some(side))
            .map(|(id, _)| id.clone());
        match &cmd.op {
            CommandOp::SideAsk { text, .. } => {
                let text = text.trim();
                if text.is_empty() || text.chars().count() > MAX_SIDE_QUESTION {
                    return err("bad_request", Text::side_length());
                }
                if let Err(mut r) = self.check_live(sid, cmd.sent_at) {
                    r.command_id = id.to_owned();
                    return r;
                }
                if self.owned_launch(sid).is_some_and(|l| l.rec.stop_pending) {
                    return err("busy", Text::session_ending());
                }
                let of_session = self.side.asking.values();
                let count = of_session.filter(|a| a.sid == sid && a.side.is_some());
                if asking.is_some() || count.count() >= MAX_ASKING {
                    return err("busy", Text::side_busy());
                }
                let question = self.redactor.text(text);
                let mut event = updated(side, id, SideState::Asking);
                if let EventBody::SideUpdated { question: q, .. } = &mut event {
                    *q = Some(question);
                }
                self.emit(sid, event);
                self.side_ask(id, sid, Some(side), text);
                CommandResult::ok(id, Some(Text::side_asking()))
            }
            // The one it names, and no later one.
            CommandOp::SideCancel { asked, .. } => match asking.filter(|id| id == asked) {
                Some(of) => {
                    self.side.asking.remove(&of);
                    self.side.actions.push(Action::Cancel {
                        command_id: of.clone(),
                        chat: chat_of(sid, Some(side), &of),
                    });
                    self.emit(sid, updated(side, &of, SideState::Cancelled));
                    CommandResult::ok(id, Some(Text::cancelled()))
                }
                None => CommandResult::ok(id, Some(Text::nothing_running())),
            },
            _ => {
                if let Some(of) = asking {
                    self.side.asking.remove(&of);
                    self.side.actions.push(Action::Cancel {
                        chat: chat_of(sid, Some(side), &of),
                        command_id: of,
                    });
                }
                self.side
                    .answered
                    .remove(&(sid.to_owned(), side.to_owned()));
                let chat = chat_of(sid, Some(side), id);
                self.side.open.remove(&chat);
                self.side.actions.push(Action::Over { chat });
                self.emit(sid, updated(side, id, SideState::Cleared));
                CommandResult::ok(id, None)
            }
        }
    }

    /// Has question `text` of session `sid` answered, in side chat `side` or by itself
    /// (`/btw`): `side_done` has the answer.
    pub(super) fn side_ask(&mut self, command_id: &str, sid: &str, side: Option<&str>, text: &str) {
        let Some(s) = self.sessions.get(sid) else {
            return;
        };
        let agent = s.rec.agent;
        let cwd = s.rec.cwd.clone();
        // The daemon's process answers, started for it if it was let go of. One open at the
        // Mac, or being handed there, is left alone: a fork answers.
        let run = (agent == Agent::Claude)
            .then(|| {
                self.owned_queued(sid);
                let l = self.owned_launch(sid)?;
                (l.held == Held::Daemon).then_some(l.run)
            })
            .flatten();
        let history = side
            .and_then(|side| self.side.answered.get(&(sid.to_owned(), side.to_owned())))
            .cloned()
            .unwrap_or_default();
        self.side.asking.insert(
            command_id.to_owned(),
            Asking {
                sid: sid.to_owned(),
                side: side.map(str::to_owned),
                question: text.to_owned(),
                run,
            },
        );
        let chat = chat_of(sid, side, command_id);
        self.side.open.insert(chat.clone(), sid.to_owned());
        self.side.actions.push(Action::Ask(Ask {
            command_id: command_id.to_owned(),
            sid: sid.to_owned(),
            chat,
            agent,
            conversation: sid.split_once(':').map_or("", |(_, c)| c).to_owned(),
            cwd,
            dir: self.owned_dir(sid),
            question: text.to_owned(),
            history,
            run,
            moved: self.side.moved.get(sid).copied().unwrap_or(0),
        }));
    }

    /// Question `command_id` was answered, or wasn't. One given up meanwhile is past.
    pub fn side_done(&mut self, command_id: &str, r: Result<String, Text>) {
        self.side_over(command_id, r);
        self.commit();
    }

    fn side_over(&mut self, command_id: &str, r: Result<String, Text>) {
        let Some(a) = self.side.asking.remove(command_id) else {
            return;
        };
        let Some(side) = a.side else {
            let r = r.map(slash::Output::markdown);
            self.side.open.remove(&Chat::Once(command_id.to_owned()));
            self.emit_command_output(&a.sid, command_id, "btw", &a.question, r);
            return;
        };
        let event = match r {
            Ok(text) => {
                let answer = self.clip(text.trim(), slash::MAX_OUTPUT_TEXT);
                let question = self.redactor.text(&a.question);
                self.side.keep(&a.sid, &side, question, answer.clone());
                let mut event = updated(&side, command_id, SideState::Answered);
                if let EventBody::SideUpdated { answer: a, .. } = &mut event {
                    *a = Some(answer);
                }
                event
            }
            Err(why) => failed(&side, command_id, self.masked_text(&why)),
        };
        self.emit(&a.sid, event);
    }

    /// The answer to question `command_id` so far: devices that are connected are shown it.
    pub fn side_partial(&mut self, command_id: &str, text: &str) {
        let Some(Asking {
            sid,
            side: Some(side),
            ..
        }) = self.side.asking.get(command_id)
        else {
            return;
        };
        let Some(text) = self.redactor.partial(text) else {
            return;
        };
        let text = crate::util::truncate_chars(&text, slash::MAX_OUTPUT_TEXT);
        if text.trim().is_empty() {
            return;
        }
        let _ = self.side.partials.send(SidePartial {
            s: sid.clone(),
            side: side.clone(),
            command_id: command_id.to_owned(),
            text,
        });
    }

    /// Whether a side question of session `sid` waits for its answer.
    pub(super) fn side_asking_in(&self, sid: &str) -> bool {
        self.side.asking.values().any(|a| a.sid == sid)
    }

    /// Session `sid` ends, or is being ended, as `why` says: nothing answers what it was asked,
    /// and what was started to answer it ends.
    pub(super) fn side_session_over(&mut self, sid: &str, why: Text) {
        let asking: Vec<String> = self
            .side
            .asking
            .iter()
            .filter(|(_, a)| a.sid == sid)
            .map(|(id, _)| id.clone())
            .collect();
        for id in asking {
            let chat = chat_of(sid, self.side.asking[&id].side.as_deref(), &id);
            self.side.actions.push(Action::Cancel {
                command_id: id.clone(),
                chat,
            });
            self.side_over(&id, Err(why.clone()));
        }
        let over = self.side.open.extract_if(|_, s| s == sid);
        let over = over.map(|(chat, _)| Action::Over { chat });
        self.side.actions.extend(over.collect::<Vec<_>>());
    }

    /// Question `command_id` has been on its way for longer than any answer takes: whatever
    /// became of who was to answer it, it is over.
    pub fn side_expired(&mut self, command_id: &str) {
        let Some(a) = self.side.asking.get(command_id) else {
            return;
        };
        tracing::warn!(sid = a.sid, command_id, "a side question went unanswered");
        let chat = chat_of(&a.sid, a.side.as_deref(), command_id);
        self.side.actions.push(Action::Cancel {
            command_id: command_id.to_owned(),
            chat,
        });
        self.side_done(command_id, Err(Text::command_slow()));
    }

    /// Reads session `sid`'s side chats back from the log. A question that was on its way as
    /// the daemon stopped has failed.
    pub(super) fn recover_side(&mut self, sid: &str) -> anyhow::Result<()> {
        // The questions with no end yet, in order: `command_id`, side chat and question.
        let mut open: Vec<(String, String, String)> = Vec::new();
        for ev in self.store.events_of_kind(sid, "side.updated")? {
            let EventBody::SideUpdated {
                side,
                command_id,
                state,
                question,
                answer,
                ..
            } = ev.body
            else {
                continue;
            };
            if state == SideState::Asking {
                open.push((command_id, side, question.unwrap_or_default()));
                continue;
            }
            let of = open.iter().position(|(id, _, _)| *id == command_id);
            let of = of.map(|i| open.remove(i));
            match (state, of, answer) {
                (SideState::Answered, Some((_, side, question)), Some(answer)) => {
                    self.side.keep(sid, &side, question, answer);
                }
                (SideState::Cleared, _, _) => {
                    open.retain(|(_, s, _)| *s != side);
                    self.side.answered.remove(&(sid.to_owned(), side));
                }
                _ => {}
            }
        }
        for (id, side, _) in open {
            self.emit(sid, failed(&side, &id, Text::daemon_restarted()));
        }
        Ok(())
    }
}
