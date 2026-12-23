//! A side chat of a Codex session (docs/spec/02-agent-adapters.md#side-chats): an ephemeral
//! fork of its thread on the user's app-server, over a connection of its own. Codex keeps no
//! file of it and lists it nowhere. Its turns may read files and change nothing, and ask for
//! no approval.
//!
//! A fork doesn't see what the thread does after it. So once the conversation has gone on,
//! the next question gets a new fork, with the earlier questions before it.

use std::collections::{HashMap, HashSet, VecDeque};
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
/// How long what a fork runs has to end, on one connection.
#[cfg(not(test))]
const END_WAIT: Duration = Duration::from_secs(10);
#[cfg(test)]
const END_WAIT: Duration = Duration::from_secs(1);
/// Between two looks at what still runs.
const LOOK_EVERY: Duration = Duration::from_millis(100);
/// The time between two parts of an answer shown.
const PARTIAL_EVERY: Duration = Duration::from_millis(300);

/// What Codex is told before the first question.
const PREAMBLE: &str = "This is a side chat beside the main conversation, which doesn't see it. \
     Answer briefly from the conversation. You may read files; change nothing, start no \
     subagent, and leave no command running. A turn shown as interrupted may still be running in \
     the main conversation.\n\n";

/// What a side chat's task hears.
pub enum Say {
    Ask(Box<Ask>),
    /// Give question `command_id` up.
    Cancel {
        command_id: String,
    },
}

/// Answers the questions of one side chat, one at a time, until nothing more comes for a
/// while, or nothing can. What it runs at Codex ends with it.
pub async fn chat(
    engine: SharedEngine,
    connector: Arc<dyn Connector>,
    mut rx: mpsc::UnboundedReceiver<Say>,
) {
    let mut fork: Option<Fork> = None;
    let mut cwd = String::new();
    loop {
        let keep = Instant::now() + KEEP;
        let say = loop {
            tokio::select! {
                s = rx.recv() => break s,
                () = tokio::time::sleep_until(keep) => break None,
                () = async { fork.as_mut().expect("there").idle().await }, if fork.is_some() => {
                    // Its connection is lost: what it left is ended over another.
                    if let Some(f) = fork.take() {
                        f.close(&*connector, &cwd).await;
                    }
                }
            }
        };
        // A cancel here is of a question that was answered meanwhile.
        let ask = match say {
            Some(Say::Ask(ask)) => ask,
            Some(Say::Cancel { .. }) => continue,
            None => break,
        };
        cwd.clone_from(&ask.cwd);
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
        // Nothing of a question goes on once it is answered or given up. A fork that can't be
        // told to have stopped isn't asked again.
        if let Some(mut f) = fork.take() {
            match f.end_work().await {
                Ok(()) => fork = Some(f),
                Err(_) => f.close(&*connector, &cwd).await,
            }
        }
    }
    if let Some(f) = fork {
        f.close(&*connector, &cwd).await;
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
        f.close(connector, &ask.cwd).await;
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
    f.quiet = false;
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
    // One that went unanswered may have begun a turn: it is ended with the rest (`chat`).
    let started = started?;
    let Some(turn) = started.pointer("/turn/id").and_then(Value::as_str) else {
        return Err(Text::it_failed().into());
    };
    f.turns.insert(turn.to_owned());
    f.follow(engine, rx, ask, turn, by).await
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
    /// The turns it began, by Codex's ids.
    turns: HashSet<String>,
    /// The subagents its turns started, by their threads. Codex lists them nowhere, since
    /// they are ephemeral as it is.
    kids: HashSet<String>,
    /// The turn that runs in it and in each subagent, by thread.
    running: HashMap<String, String>,
    /// Nothing has begun in it since it was seen to run nothing (`end_work`).
    quiet: bool,
}

/// Whether Codex refused a request because what it was for is over, or was never there.
fn is_over(why: &Text) -> bool {
    [
        "no active turn",
        "thread not loaded",
        "thread not found",
        "no rollout found",
    ]
    .iter()
    .any(|w| why.english().contains(w))
}

impl Fork {
    /// A connection to Codex's app-server, initialized.
    async fn connect(connector: &dyn Connector, cwd: &str) -> Result<Fork, Text> {
        // The directory may be gone, and is only where the commands that connect run.
        let cwd = if std::path::Path::new(cwd).is_dir() {
            cwd
        } else {
            "/"
        };
        let Conn { tx, rx } = tokio::time::timeout(CONNECT_WAIT, connector.connect(cwd.to_owned()))
            .await
            .map_err(|_| Text::codex_no_answer())??;
        let mut f = Fork {
            tx,
            rx,
            last_id: 0,
            thread: String::new(),
            moved: 0,
            held: VecDeque::new(),
            turns: HashSet::new(),
            kids: HashSet::new(),
            running: HashMap::new(),
            quiet: true,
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
        Ok(f)
    }

    async fn open(connector: &dyn Connector, ask: &Ask) -> Result<Fork, Text> {
        let began = Instant::now();
        let mut f = Self::connect(connector, &ask.cwd).await?;
        f.moved = ask.moved;
        let plain = json!({"threadId": ask.conversation, "ephemeral": true, "excludeTurns": true});
        // Keeps the start of the prompt as the thread has it, so nearly all of it comes from
        // the cache. Only a thread that Codex has loaded takes it.
        let mut cached = plain.clone();
        cached["experimentalPredictionMode"] = json!(true);
        // The one setting that may differ then: Codex lets go of the fork as soon as nobody
        // has it open, not after a minute.
        let mut brief = cached.clone();
        brief["config"] = json!({"thread_unload_delay_secs": 1});
        let mut r = f.call("thread/fork", brief).await;
        for next in [cached, plain] {
            // Refused, not unanswered: another way may do.
            if r.as_ref().is_err_and(|why| why.code().is_none()) {
                r = f.call("thread/fork", next).await;
            }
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

    /// The next message off the connection, noted (`None`: the connection is lost).
    async fn receive(&mut self) -> Option<Value> {
        loop {
            if let Ok(v) = serde_json::from_str(&self.rx.recv().await?) {
                self.note(&v);
                return Some(v);
            }
        }
    }

    /// What message `m` says of what the fork and its subagents run. A request of Codex's is
    /// refused: nothing of a side chat asks anyone.
    fn note(&mut self, m: &Value) {
        let Some(method) = m.get("method").and_then(Value::as_str) else {
            return;
        };
        let p = m.get("params").unwrap_or(&Value::Null);
        let s = |k: &str| p.pointer(k).and_then(Value::as_str);
        let Some(thread) = s("/threadId").map(str::to_owned) else {
            return;
        };
        // A subagent's turn says which turn its work came of.
        if method == "turn/started"
            && s("/turn/rootTurnId").is_some_and(|t| self.turns.contains(t))
            && thread != self.thread
        {
            self.kids.insert(thread.clone());
        }
        let own = !self.thread.is_empty() && thread == self.thread;
        if !own && !self.kids.contains(&thread) {
            // Another client's: not looked at, let alone touched.
            return;
        }
        if let Some(id) = m.get("id") {
            self.send(json!({"jsonrpc": "2.0", "id": id,
                "error": {"code": -32000, "message": "a side chat asks for nothing"}}));
            return;
        }
        match (method, s("/turn/id")) {
            ("turn/started", Some(turn)) => {
                if own {
                    self.turns.insert(turn.to_owned());
                }
                self.running.insert(thread, turn.to_owned());
                self.quiet = false;
            }
            ("turn/completed", Some(turn)) => {
                if self.running.get(&thread).is_some_and(|t| t == turn) {
                    self.running.remove(&thread);
                }
            }
            ("item/started" | "item/completed", _) => {
                let started = match s("/item/type") {
                    Some("collabAgentToolCall") if s("/item/tool") == Some("spawnAgent") => p
                        .pointer("/item/receiverThreadIds")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default(),
                    Some("subAgentActivity") if s("/item/kind") == Some("started") => p
                        .pointer("/item/agentThreadId")
                        .cloned()
                        .into_iter()
                        .collect(),
                    _ => return,
                };
                let ids = started.iter().filter_map(Value::as_str);
                self.kids.extend(ids.map(str::to_owned));
            }
            _ => {}
        }
    }

    /// Asks `method`, and keeps what comes before the answer (`held`).
    async fn call(&mut self, method: &str, params: Value) -> Result<Value, Text> {
        let id = self.request(method, params);
        let by = Instant::now() + CALL_WAIT;
        loop {
            let v = match tokio::time::timeout_at(by, self.receive()).await {
                Ok(Some(v)) => v,
                Ok(None) => return Err(Text::codex_connection_lost()),
                Err(_) => return Err(Text::codex_no_answer()),
            };
            if v.get("method").is_some() {
                self.held.push_back(v);
                continue;
            }
            if v.get("id").and_then(Value::as_u64) != Some(id) {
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
        match self.held.pop_front() {
            Some(v) => Some(v),
            None => self.receive().await,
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
                    let kinds = ["inputTokens", "cachedInputTokens", "outputTokens"];
                    for (n, k) in used.iter_mut().zip(kinds) {
                        let last = p.pointer("/tokenUsage/last").and_then(|u| u.get(k));
                        *n += last.and_then(Value::as_u64).unwrap_or(0);
                    }
                }
                "turn/completed" => {
                    let [input, cached, output] = used;
                    tracing::info!(sid = %ask.sid, input, cached, output, "a side question's turn ended");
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

    /// What message `m` says of turn `turn` of the fork. A turn of the fork's that nobody
    /// asked for (a goal's, or the word of a subagent that ended) is interrupted.
    fn heard<'a>(&mut self, m: &'a Value, turn: &str) -> Option<(&'a str, &'a Value)> {
        let method = m.get("method")?.as_str()?;
        let p = m.get("params").unwrap_or(&Value::Null);
        if m.get("id").is_some()
            || p.get("threadId").and_then(Value::as_str) != Some(self.thread.as_str())
        {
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

    /// While nothing is asked: what the fork does by itself is ended. Resolves once the
    /// connection is lost.
    async fn idle(&mut self) {
        while let Some(m) = self.next().await {
            self.heard(&m, "");
        }
    }

    /// Ends all that the fork and its subagents run, until nothing of it is left: turns, and
    /// the commands that outlive them.
    async fn end_work(&mut self) -> Result<(), Text> {
        if self.quiet {
            return Ok(());
        }
        let by = Instant::now() + END_WAIT;
        loop {
            for (thread, turn) in self.running.clone() {
                let params = json!({"threadId": thread, "turnId": turn});
                match self.call("turn/interrupt", params).await {
                    Err(why) if is_over(&why) => {
                        self.running.remove(&thread);
                    }
                    // Another turn runs there by now, say: looked at again.
                    Err(why) if why.code().is_none() => {}
                    r => {
                        r?;
                    }
                }
            }
            let mut left = !self.running.is_empty();
            let mut threads: Vec<String> = self.kids.iter().cloned().collect();
            threads.push(self.thread.clone());
            for thread in threads {
                let of = json!({"threadId": thread});
                let list = match self
                    .call("thread/backgroundTerminals/list", of.clone())
                    .await
                {
                    Err(why) if is_over(&why) => continue,
                    r => r?,
                };
                if list
                    .get("data")
                    .and_then(Value::as_array)
                    .is_some_and(|l| !l.is_empty())
                {
                    left = true;
                    match self.call("thread/backgroundTerminals/clean", of).await {
                        Err(why) if is_over(&why) => {}
                        r => {
                            r?;
                        }
                    }
                }
            }
            // What came meanwhile may be a subagent more, or a turn that is over.
            if !left && self.running.is_empty() {
                self.quiet = true;
                return Ok(());
            }
            if Instant::now() >= by {
                return Err(Text::codex_still_runs());
            }
            if let Ok(Some(m)) = tokio::time::timeout(LOOK_EVERY, self.receive()).await {
                self.held.push_back(m);
            }
        }
    }

    /// Lets the fork go, with all that it runs: Codex forgets it then. Ended over a connection
    /// of its own if the one it has is lost.
    async fn close(mut self, connector: &dyn Connector, cwd: &str) {
        if self.thread.is_empty() {
            return;
        }
        if let Err(why) = self.end_work().await {
            tracing::warn!(thread = self.thread, %why, "a side chat isn't known to have ended; asking on a new connection");
            let again = async {
                let mut f = Self::connect(connector, cwd).await?;
                f.thread = self.thread.clone();
                f.kids = std::mem::take(&mut self.kids);
                f.running = std::mem::take(&mut self.running);
                f.quiet = false;
                f.end_work().await
            };
            if let Err(why) = again.await {
                tracing::error!(thread = self.thread, %why, "something of a side chat may still run");
            }
        }
        let thread = self.thread.clone();
        let _ = tokio::time::timeout(
            Duration::from_secs(2),
            self.call("thread/unsubscribe", json!({"threadId": thread})),
        )
        .await;
    }
}
