//! A side chat of a Codex session (docs/spec/02-agent-adapters.md#side-chats): an ephemeral
//! fork of its thread on the user's app-server, over a connection of its own. Codex keeps no
//! file of it and lists it nowhere. Its turns may read files and change nothing, and ask for
//! no approval.
//!
//! A fork doesn't see what the thread does after it. So once the conversation has gone on,
//! the next question gets a new fork, with the earlier questions before it.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use denrei_proto::Text;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::{Ask, earlier, lock};
use crate::control::SharedEngine;
use crate::owned::codex::{Conn, Connector};

/// How long the fork is kept after an answer, for the next question.
const KEEP: Duration = Duration::from_secs(10 * 60);
/// How long connecting to the app-server has, its start included.
const CONNECT_WAIT: Duration = Duration::from_secs(30);
/// How long a request has for its answer.
#[cfg(not(test))]
const CALL_WAIT: Duration = Duration::from_secs(30);
#[cfg(test)]
const CALL_WAIT: Duration = Duration::from_millis(500);
/// How long an interrupted turn has to end.
const INTERRUPT_WAIT: Duration = Duration::from_secs(5);
/// The time between two parts of an answer shown.
const PARTIAL_EVERY: Duration = Duration::from_millis(300);

/// What Codex is told before the first question.
const PREAMBLE: &str = "This is a side chat beside the main conversation, which doesn't see it. \
     Answer briefly from the conversation. You may read files; change nothing. A turn shown as \
     interrupted may still be running in the main conversation.\n\n";

/// What a side chat's task hears.
pub enum Say {
    Ask(Box<Ask>),
    /// Give question `command_id` up.
    Cancel {
        command_id: String,
    },
}

/// Answers the questions of one side chat, one at a time, until nothing more comes for a
/// while, or nothing can.
pub async fn chat(
    engine: SharedEngine,
    connector: Arc<dyn Connector>,
    mut rx: mpsc::UnboundedReceiver<Say>,
) {
    let mut fork: Option<Fork> = None;
    while let Ok(Some(say)) = tokio::time::timeout(KEEP, rx.recv()).await {
        // A cancel here is of a question that was answered meanwhile.
        let Say::Ask(ask) = say else { continue };
        let r = answer(&engine, &*connector, &mut fork, &mut rx, &ask).await;
        if let Err(Stop::Failed(why)) = &r {
            tracing::warn!(sid = %ask.sid, %why, "Codex didn't answer a side question");
        }
        match r {
            Ok(text) => lock(&engine).side_done(&ask.command_id, Ok(text)),
            Err(Stop::Failed(why)) => lock(&engine).side_done(&ask.command_id, Err(why)),
            Err(Stop::GivenUp) => {}
        }
        if ask.once {
            break;
        }
    }
    if let Some(f) = fork {
        f.close().await;
    }
}

/// Why a question has no answer.
enum Stop {
    /// Nobody waits for it any more.
    GivenUp,
    Failed(Text),
}

impl From<Text> for Stop {
    fn from(why: Text) -> Self {
        Stop::Failed(why)
    }
}

/// Whether question `id` was given up, or its side chat is over.
fn given_up(rx: &mut mpsc::UnboundedReceiver<Say>, id: &str) -> bool {
    use mpsc::error::TryRecvError;
    match rx.try_recv() {
        Ok(Say::Cancel { command_id }) => command_id == id,
        Err(TryRecvError::Disconnected) => true,
        // No other question comes before this one is over.
        Ok(Say::Ask(_)) | Err(TryRecvError::Empty) => false,
    }
}

async fn answer(
    engine: &SharedEngine,
    connector: &dyn Connector,
    fork: &mut Option<Fork>,
    rx: &mut mpsc::UnboundedReceiver<Say>,
    ask: &Ask,
) -> Result<String, Stop> {
    let by = Instant::now() + super::LIMIT;
    if crate::launch::resolve_dir(&ask.cwd).as_deref() != Ok(ask.cwd.as_str()) {
        return Err(Text::session_moved().into());
    }
    // One whose connection was lost, or that is behind the conversation.
    if fork
        .as_ref()
        .is_some_and(|f| f.moved != ask.moved || f.tx.is_closed())
        && let Some(f) = fork.take()
    {
        f.close().await;
    }
    let fresh = fork.is_none();
    let f = match fork {
        Some(f) => f,
        None => fork.insert(Fork::open(connector, ask).await?),
    };
    if given_up(rx, &ask.command_id) {
        return Err(Stop::GivenUp);
    }
    let text = if fresh {
        format!("{PREAMBLE}{}{}", earlier(&ask.history), ask.question)
    } else {
        ask.question.clone()
    };
    let started = f
        .call(
            "turn/start",
            json!({
                "threadId": f.thread,
                "input": [{"type": "text", "text": text, "text_elements": []}],
                "cwd": ask.cwd,
                "approvalPolicy": "never",
                "sandboxPolicy": {"type": "readOnly", "networkAccess": false},
            }),
        )
        .await;
    let turn = match started.map(|r| {
        r.pointer("/turn/id")
            .and_then(Value::as_str)
            .map(str::to_owned)
    }) {
        Ok(Some(t)) => t,
        r => {
            // Whether it runs isn't known: the fork goes, and its turn with it.
            let why = r.err().unwrap_or_else(Text::it_failed);
            if let Some(f) = fork.take() {
                f.close().await;
            }
            return Err(why.into());
        }
    };
    let r = f.follow(engine, rx, ask, &turn, by).await;
    if r.is_err() && !f.over(&turn).await {
        // Nothing more is asked of a fork whose turn may still run.
        if let Some(f) = fork.take() {
            f.close().await;
        }
    }
    r
}

/// An ephemeral fork of a session's thread, on a connection of its own.
struct Fork {
    tx: mpsc::UnboundedSender<String>,
    rx: mpsc::UnboundedReceiver<String>,
    last_id: u64,
    /// Codex's id of it (empty until it is made).
    thread: String,
    /// `Ask::moved` as it was made.
    moved: i64,
    /// What came while an answer was waited for.
    held: VecDeque<Value>,
    /// The turn that ended last.
    ended: Option<String>,
}

impl Fork {
    async fn open(connector: &dyn Connector, ask: &Ask) -> Result<Fork, Text> {
        let began = Instant::now();
        let Conn { tx, rx } =
            tokio::time::timeout(CONNECT_WAIT, connector.connect(ask.cwd.clone()))
                .await
                .map_err(|_| Text::codex_no_answer())??;
        let mut f = Fork {
            tx,
            rx,
            last_id: 0,
            thread: String::new(),
            moved: ask.moved,
            held: VecDeque::new(),
            ended: None,
        };
        f.call(
            "initialize",
            json!({
                "clientInfo": crate::launch::codex::client(),
                "capabilities": {"experimentalApi": true},
            }),
        )
        .await?;
        f.send(json!({"jsonrpc": "2.0", "method": "initialized"}));
        let forked = |predict: bool| {
            let mut p = json!({"threadId": ask.conversation, "ephemeral": true,
                "excludeTurns": true});
            if predict {
                // Keeps the start of the prompt as the thread has it, so nearly all of it
                // comes from the cache. Only a thread that Codex has loaded takes it.
                p["experimentalPredictionMode"] = json!(true);
            }
            p
        };
        let mut r = f.call("thread/fork", forked(true)).await;
        if r.is_err() {
            r = f.call("thread/fork", forked(false)).await;
        }
        if r.as_ref()
            .is_err_and(|e| e.english().contains("no rollout found"))
        {
            // Nothing was said in the conversation yet.
            r = f
                .call(
                    "thread/start",
                    json!({"cwd": ask.cwd, "ephemeral": true, "approvalPolicy": "never",
                        "sandbox": "read-only"}),
                )
                .await;
        }
        let r = r?;
        let Some(id) = r.pointer("/thread/id").and_then(Value::as_str) else {
            return Err(Text::it_failed());
        };
        // Never the session's own thread, nor one that is kept.
        if id == ask.conversation || r.pointer("/thread/ephemeral") != Some(&json!(true)) {
            return Err(Text::it_failed());
        }
        f.thread = id.to_owned();
        let ms = began.elapsed().as_millis() as u64;
        tracing::info!(sid = %ask.sid, ms, "forked the thread for a side chat");
        Ok(f)
    }

    fn send(&self, m: Value) {
        let _ = self.tx.send(m.to_string());
    }

    fn request(&mut self, method: &str, params: Value) -> u64 {
        self.last_id += 1;
        self.send(
            json!({"jsonrpc": "2.0", "id": self.last_id, "method": method, "params": params}),
        );
        self.last_id
    }

    /// Asks `method`, and keeps what comes before the answer (`held`).
    async fn call(&mut self, method: &str, params: Value) -> Result<Value, Text> {
        let id = self.request(method, params);
        let by = Instant::now() + CALL_WAIT;
        loop {
            let m = match tokio::time::timeout_at(by, self.rx.recv()).await {
                Ok(Some(m)) => m,
                Ok(None) => return Err(Text::codex_connection_lost()),
                Err(_) => return Err(Text::codex_no_answer()),
            };
            let Ok(v) = serde_json::from_str::<Value>(&m) else {
                continue;
            };
            if v.get("method").is_some() || v.get("id").and_then(Value::as_u64) != Some(id) {
                self.held.push_back(v);
                continue;
            }
            return match v.get("error") {
                Some(e) => {
                    let why = e.get("message").and_then(Value::as_str);
                    Err(why.map_or_else(Text::it_failed, |w| {
                        Text::plain(crate::util::truncate_chars(w, 300))
                    }))
                }
                None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
            };
        }
    }

    /// The next message (`None`: the connection is lost).
    async fn next(&mut self) -> Option<Value> {
        if let Some(v) = self.held.pop_front() {
            return Some(v);
        }
        loop {
            if let Ok(v) = serde_json::from_str(&self.rx.recv().await?) {
                return Some(v);
            }
        }
    }

    /// The answer turn `turn` gives, shown as it comes.
    async fn follow(
        &mut self,
        engine: &SharedEngine,
        rx: &mut mpsc::UnboundedReceiver<Say>,
        ask: &Ask,
        turn: &str,
        by: Instant,
    ) -> Result<String, Stop> {
        // The message being written, and the last one written.
        let (mut writing, mut item, mut said) = (String::new(), String::new(), None::<String>);
        let mut show_at: Option<Instant> = None;
        let mut shown_at = Instant::now() - PARTIAL_EVERY;
        // The tokens Codex says it took, for the log.
        let mut used = [0u64; 3];
        loop {
            let m = tokio::select! {
                m = self.next() => m.ok_or_else(Text::codex_connection_lost)?,
                s = rx.recv() => match s {
                    Some(Say::Cancel { command_id }) if command_id == ask.command_id => {
                        return Err(Stop::GivenUp);
                    }
                    None => return Err(Stop::GivenUp),
                    Some(_) => continue,
                },
                () = tokio::time::sleep_until(show_at.unwrap_or(by)), if show_at.is_some() => {
                    lock(engine).side_partial(&ask.command_id, &writing);
                    (shown_at, show_at) = (Instant::now(), None);
                    continue;
                }
                () = tokio::time::sleep_until(by) => return Err(Text::command_slow().into()),
            };
            let Some((method, p)) = self.heard(&m, turn) else {
                continue;
            };
            let s = |k: &str| p.pointer(k).and_then(Value::as_str);
            match method {
                "item/agentMessage/delta" => {
                    let id = s("/itemId").unwrap_or_default();
                    if id != item {
                        item = id.to_owned();
                        writing.clear();
                    }
                    writing.push_str(s("/delta").unwrap_or_default());
                    show_at.get_or_insert(shown_at + PARTIAL_EVERY);
                }
                "item/completed" if s("/item/type") == Some("agentMessage") => {
                    said = s("/item/text").map(str::to_owned);
                }
                "thread/tokenUsage/updated" => {
                    for (n, k) in
                        used.iter_mut()
                            .zip(["inputTokens", "cachedInputTokens", "outputTokens"])
                    {
                        let last = p.pointer("/tokenUsage/last").and_then(|u| u.get(k));
                        *n += last.and_then(Value::as_u64).unwrap_or(0);
                    }
                }
                "turn/completed" => {
                    let [input, cached, output] = used;
                    tracing::info!(sid = %ask.sid, input, cached, output, "a side question's turn ended");
                    self.ended = Some(turn.to_owned());
                    if s("/turn/status") == Some("completed") {
                        return said
                            .filter(|t| !t.trim().is_empty())
                            .ok_or_else(|| Text::nothing_said().into());
                    }
                    let why = s("/turn/error/message").map_or_else(Text::it_failed, |w| {
                        Text::plain(crate::util::truncate_chars(w, 300))
                    });
                    return Err(why.into());
                }
                "thread/closed" => return Err(Text::codex_connection_lost().into()),
                _ => {}
            }
        }
    }

    /// What message `m` says of turn `turn` of the fork. A request of Codex's is refused:
    /// nothing of a side chat asks anyone. A turn of the fork's that nobody asked for is
    /// interrupted.
    fn heard<'a>(&mut self, m: &'a Value, turn: &str) -> Option<(&'a str, &'a Value)> {
        let method = m.get("method")?.as_str()?;
        let p = m.get("params").unwrap_or(&Value::Null);
        if p.get("threadId").and_then(Value::as_str) != Some(self.thread.as_str()) {
            return None;
        }
        if let Some(id) = m.get("id") {
            self.send(json!({"jsonrpc": "2.0", "id": id,
                "error": {"code": -32000, "message": "a side chat asks for nothing"}}));
            return None;
        }
        let of = p
            .get("turnId")
            .or_else(|| p.pointer("/turn/id"))
            .and_then(Value::as_str);
        if of.is_some_and(|t| t != turn) {
            if method == "turn/started" {
                let thread = self.thread.clone();
                self.request("turn/interrupt", json!({"threadId": thread, "turnId": of}));
            }
            return None;
        }
        Some((method, p))
    }

    /// Ends turn `turn` if it still runs: whether it is over.
    async fn over(&mut self, turn: &str) -> bool {
        if self.ended.as_deref() == Some(turn) {
            return true;
        }
        let thread = self.thread.clone();
        let params = json!({"threadId": thread, "turnId": turn});
        if self.call("turn/interrupt", params).await.is_err() {
            return false;
        }
        let ended = async {
            while let Some(m) = self.next().await {
                if let Some(("turn/completed", _)) = self.heard(&m, turn) {
                    return true;
                }
            }
            false
        };
        let over = tokio::time::timeout(INTERRUPT_WAIT, ended)
            .await
            .unwrap_or(false);
        // A command it started stays without it.
        self.request(
            "thread/backgroundTerminals/clean",
            json!({"threadId": thread}),
        );
        over
    }

    /// Lets the fork go: Codex forgets it a while after its last client has.
    async fn close(mut self) {
        if !self.thread.is_empty() {
            let thread = self.thread.clone();
            let _ = tokio::time::timeout(
                Duration::from_secs(2),
                self.call("thread/unsubscribe", json!({"threadId": thread})),
            )
            .await;
        }
    }
}
