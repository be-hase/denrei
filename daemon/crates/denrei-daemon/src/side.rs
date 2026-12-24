//! Side chats (docs/spec/02-agent-adapters.md#side-chats): questions a device asks beside a
//! session's conversation. They are answered from it, also while a turn runs, and it never
//! sees them. `/btw` is one such question, asked by itself.
//!
//! Claude Code's process answers them (`side_question` over its stream-json, `Questions`);
//! without a process to ask, or with one that doesn't know the request, a `claude -p` on a
//! fork that is never written does. Codex answers on an ephemeral fork of the thread (`codex`).

pub mod codex;
mod server;

pub use server::Server;

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use denrei_proto::{Agent, Text};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::task::AbortHandle;
use tokio::time::Instant;

use crate::control::SharedEngine;
use crate::launch::{Bins, DirMark, slash};
use crate::owned::codex::Connector;

/// How long a side question has, the start of what answers it included.
#[cfg(not(test))]
const LIMIT: Duration = slash::ASK_TIMEOUT;
/// The tests run many at once: a slow machine isn't what they are about.
#[cfg(test)]
const LIMIT: Duration = Duration::from_secs(20);

/// How long an accepted question may be on its way at most: more than any way of answering it
/// takes, those tried one after the other included.
#[cfg(not(test))]
const EXPIRY: Duration = Duration::from_secs(8 * 60);
#[cfg(test)]
const EXPIRY: Duration = Duration::from_secs(40);

/// How long the side chats have to end as the daemon stops.
const STOP_WAIT: Duration = Duration::from_secs(2);

/// How many earlier questions of its side chat go with one, and how many bytes of them.
const HISTORY: usize = 20;
const HISTORY_BYTES: usize = 64 * 1024;

/// A question of a side chat, and its answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exchange {
    pub question: String,
    pub answer: String,
}

/// Leaves out the oldest of `history` until it is within its limits.
pub fn trim(history: &mut Vec<Exchange>) {
    let mut bytes = 0;
    let kept = history
        .iter()
        .rev()
        .take(HISTORY)
        .take_while(|x| {
            bytes += x.question.len() + x.answer.len();
            bytes <= HISTORY_BYTES
        })
        .count();
    history.drain(..history.len() - kept);
}

/// Which side chat a question is of. A device makes a side chat's id, so it names one only
/// within its session.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Chat {
    Side {
        sid: String,
        side: String,
    },
    /// `/btw`, by its `command_id`: nothing follows it.
    Once(String),
}

/// A side question to answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Ask {
    pub command_id: String,
    pub sid: String,
    pub chat: Chat,
    pub agent: Agent,
    /// The agent's id of the conversation, and the directory it runs in.
    pub conversation: String,
    pub cwd: String,
    /// What that directory is, if it is known: a fork runs in no other.
    pub dir: Option<DirMark>,
    pub question: String,
    /// The earlier questions of the side chat that were answered, oldest first.
    pub history: Vec<Exchange>,
    /// Claude Code: the run of the daemon's process to ask, if there is one.
    pub run: Option<u64>,
    /// How far the conversation had come: another number than an earlier question's, and
    /// what was read of the conversation for that one is out of date.
    pub moved: i64,
}

/// What the engine has the runner do.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Ask(Ask),
    /// Gives question `command_id` of side chat `chat` up: nothing is reported of it.
    Cancel {
        command_id: String,
        chat: Chat,
    },
    /// Nothing more is asked in side chat `chat` for now: what is kept for it goes.
    Over {
        chat: Chat,
    },
}

fn lock(e: &SharedEngine) -> std::sync::MutexGuard<'_, crate::engine::Engine> {
    e.lock().unwrap_or_else(|e| e.into_inner())
}

async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Answers side questions until the engine is gone. `processes`: to the driver of the Claude
/// Code processes (`owned::run`).
pub async fn run(
    engine: SharedEngine,
    mut rx: mpsc::UnboundedReceiver<Action>,
    bins: Bins,
    processes: mpsc::UnboundedSender<ToProcess>,
    connector: Arc<dyn Connector>,
) {
    let mut claude: HashMap<String, AbortHandle> = HashMap::new();
    let mut threads: HashMap<Chat, mpsc::UnboundedSender<codex::Say>> = HashMap::new();
    // Each task's end says what it was given and didn't take (`codex::chat`).
    let mut tasks = tokio::task::JoinSet::<Vec<Ask>>::new();
    let mut again: VecDeque<Action> = VecDeque::new();
    // Until when each question may be on its way, whatever becomes of who answers it.
    let mut expiries: VecDeque<(Instant, String)> = VecDeque::new();
    loop {
        let a = match again.pop_front() {
            Some(a) => Some(a),
            None => tokio::select! {
                a = rx.recv() => a,
                Some(left) = tasks.join_next(), if !tasks.is_empty() => {
                    again.extend(left.unwrap_or_default().into_iter().map(Action::Ask));
                    continue;
                }
                () = sleep_until(expiries.front().map(|(at, _)| *at)), if !expiries.is_empty() => {
                    if let Some((_, id)) = expiries.pop_front() {
                        lock(&engine).side_expired(&id);
                    }
                    continue;
                }
            },
        };
        claude.retain(|_, t| !t.is_finished());
        threads.retain(|_, t| !t.is_closed());
        match a {
            Some(Action::Ask(ask)) => {
                if !expiries.iter().any(|(_, id)| *id == ask.command_id) {
                    expiries.push_back((Instant::now() + EXPIRY, ask.command_id.clone()));
                }
                if ask.agent == Agent::Claude {
                    let id = ask.command_id.clone();
                    let (engine, bins, processes) =
                        (engine.clone(), bins.clone(), processes.clone());
                    let task = tasks.spawn(async move {
                        let r = ask_claude(&engine, &bins, &processes, &ask).await;
                        lock(&engine).side_done(&ask.command_id, r);
                        Vec::new()
                    });
                    claude.insert(id, task);
                    continue;
                }
                let chat = ask.chat.clone();
                let mut say = codex::Say::Ask(Box::new(ask));
                if let Some(tx) = threads.get(&chat) {
                    match tx.send(say) {
                        Ok(()) => continue,
                        // It ended just now, having been idle: another takes its place.
                        Err(e) => say = e.0,
                    }
                }
                let (tx, rx) = mpsc::unbounded_channel();
                tasks.spawn(codex::chat(engine.clone(), connector.clone(), rx));
                let _ = tx.send(say);
                threads.insert(chat, tx);
            }
            Some(Action::Cancel { command_id, chat }) => {
                // Its process is told as the task goes (`ToProcess::given_up`).
                if let Some(t) = claude.remove(&command_id) {
                    t.abort();
                }
                again.retain(|a| !matches!(a, Action::Ask(a) if a.command_id == command_id));
                if let Some(tx) = threads.get(&chat) {
                    let _ = tx.send(codex::Say::Cancel { command_id });
                }
            }
            Some(Action::Over { chat }) => {
                threads.remove(&chat);
            }
            // The daemon stops.
            None => break,
        }
    }
    // What runs for a side chat ends with it, at Codex too, which goes on without the daemon.
    for (_, t) in claude {
        t.abort();
    }
    drop(threads);
    let _ = tokio::time::timeout(STOP_WAIT, async {
        while tasks.join_next().await.is_some() {}
    })
    .await;
}

async fn ask_claude(
    engine: &SharedEngine,
    bins: &Bins,
    processes: &mpsc::UnboundedSender<ToProcess>,
    ask: &Ask,
) -> Result<String, Text> {
    if let Some(run) = ask.run {
        let (answer, answered) = oneshot::channel();
        let (_guard, given_up) = oneshot::channel();
        let sent = processes.send(ToProcess {
            run,
            question: ask.question.clone(),
            history: ask.history.clone(),
            answer,
            given_up,
        });
        if sent.is_ok() {
            match tokio::time::timeout(LIMIT, answered).await {
                Ok(Ok(Some(r))) => return r,
                Err(_) => return Err(Text::command_slow()),
                // The process doesn't know the request, or went before it answered: with its
                // session, when nobody waits for the answer any more.
                Ok(Ok(None) | Err(_)) => {
                    if !lock(engine).side_asked(&ask.command_id) {
                        return Err(Text::session_rc_off());
                    }
                    tracing::info!(sid = %ask.sid, "no process answers the side question; asking a fork");
                }
            }
        }
    }
    let Some(bin) = bins.get(Agent::Claude) else {
        return Err(Text::command_not_found("claude"));
    };
    let question = format!("{}{}", earlier(&ask.history), ask.question);
    slash::claude_ask(
        &bin,
        &ask.conversation,
        &ask.cwd,
        ask.dir.as_ref(),
        &question,
    )
    .await
}

/// The earlier questions of a side chat, for what answers the next one without having
/// answered those.
pub fn earlier(history: &[Exchange]) -> String {
    if history.is_empty() {
        return String::new();
    }
    let mut out = "What was asked beside the conversation before:\n\n".to_owned();
    for x in history {
        out.push_str(&format!("Q: {}\nA: {}\n\n", x.question, x.answer));
    }
    out.push_str("The question now:\n\n");
    out
}

/// A side question for a Claude Code process of the daemon's.
pub struct ToProcess {
    /// Which run of a process.
    pub run: u64,
    pub question: String,
    pub history: Vec<Exchange>,
    /// The answer, or why there is none. `None`: Claude Code doesn't know the request.
    /// Dropped: the process is gone, or there was none.
    pub answer: oneshot::Sender<Option<Result<String, Text>>>,
    /// Resolves once nobody waits for the answer any more.
    pub given_up: oneshot::Receiver<()>,
}

/// A side question a process is given.
pub struct Asked {
    /// Names it (`Questions::given_up`).
    n: u64,
    answer: oneshot::Sender<Option<Result<String, Text>>>,
}

/// The side questions of one Claude Code process, for its driver (`owned`).
#[derive(Default)]
pub struct Questions {
    last: u64,
    /// Those to ask once the process has answered `initialize`.
    waiting: Vec<(Asked, Value)>,
    /// Those asked, by the id of the control request.
    asked: HashMap<String, Asked>,
}

impl Questions {
    /// Takes `q`: its number, and what resolves once it is given up.
    pub fn take(&mut self, q: ToProcess) -> (u64, oneshot::Receiver<()>) {
        self.last += 1;
        let mut request = json!({"subtype": "side_question", "question": q.question});
        if !q.history.is_empty() {
            request["history"] = q
                .history
                .iter()
                .map(|x| json!({"question": x.question, "response": x.answer}))
                .collect();
        }
        let asked = Asked {
            n: self.last,
            answer: q.answer,
        };
        self.waiting.push((asked, request));
        (self.last, q.given_up)
    }

    /// The control requests to send now, each then noted with `sent`.
    pub fn due(&mut self) -> Vec<(Asked, Value)> {
        std::mem::take(&mut self.waiting)
    }

    /// `asked` went as control request `id`.
    pub fn sent(&mut self, id: String, asked: Asked) {
        self.asked.insert(id, asked);
    }

    /// Nobody waits for question `n` any more: whether it was still to be answered, and the
    /// id of its request to take back, if it was sent.
    pub fn given_up(&mut self, n: u64) -> (bool, Option<String>) {
        let had = self.waiting.len();
        self.waiting.retain(|(a, _)| a.n != n);
        let id = self
            .asked
            .iter()
            .find(|(_, a)| a.n == n)
            .map(|(id, _)| id.clone());
        if let Some(id) = &id {
            self.asked.remove(id);
        }
        (id.is_some() || self.waiting.len() < had, id)
    }

    /// Whether control response `r` to request `id` answers a side question: it is passed on.
    pub fn answered(&mut self, id: &str, r: &Value) -> bool {
        let Some(a) = self.asked.remove(id) else {
            return false;
        };
        let _ = a.answer.send(answer_of(r));
        true
    }

    pub fn is_empty(&self) -> bool {
        self.waiting.is_empty() && self.asked.is_empty()
    }

    /// The process goes: whoever waits for an answer of it asks elsewhere. The ids of the
    /// requests to take back, so that it doesn't stay to answer them.
    pub fn clear(&mut self) -> Vec<String> {
        self.waiting.clear();
        self.asked.drain().map(|(id, _)| id).collect()
    }
}

/// What control response `r` to `side_question` says (`None`: Claude Code doesn't know the
/// request).
fn answer_of(r: &Value) -> Option<Result<String, Text>> {
    let s = |p: &str| r.pointer(p).and_then(Value::as_str);
    if s("/subtype") == Some("error") {
        let why = s("/error").unwrap_or_default();
        let unknown = s("/error_code") == Some("unsupported_request")
            || why.starts_with("Unsupported control request")
            || why.contains("is not supported in this context");
        let why = if why.is_empty() {
            Text::it_failed()
        } else {
            Text::plain(crate::util::truncate_chars(why, 300))
        };
        return (!unknown).then_some(Err(why));
    }
    let text = s("/response/response").unwrap_or_default();
    // Claude Code's own words in place of the model's: there was no answer.
    let made_up = r.pointer("/response/synthetic").and_then(Value::as_bool) == Some(true);
    Some(if text.trim().is_empty() {
        Err(Text::nothing_said())
    } else if made_up {
        Err(Text::plain(crate::util::truncate_chars(text.trim(), 300)))
    } else {
        Ok(text.to_owned())
    })
}

#[cfg(test)]
mod tests;
