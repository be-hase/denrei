//! Codex's built-ins the daemon runs (docs/spec/02-agent-adapters.md#commands-the-daemon-runs):
//! `/review` on a thread of its own, and `/compact` of a launched session's thread on
//! Codex's local app-server, which holds it.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use denrei_proto::Text;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

use super::slash::{ASK_SLOTS, Flow, run_lines};

/// How long `/review` has, the wait for its place included.
pub const REVIEW_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// How long `/compact` has once Codex's local app-server runs.
pub const COMPACT_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// How often a compaction looks whether it is still wanted.
const CANCEL_POLL: Duration = Duration::from_millis(500);

fn client() -> Value {
    json!({"name": "denrei", "version": env!("CARGO_PKG_VERSION")})
}

fn request(id: u64, method: &str, params: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string()
}

/// The error of a JSON-RPC answer, as a reason: its message, or the whole of it.
fn rpc_error(step: &str, e: &Value) -> Text {
    let message = e
        .get("message")
        .and_then(Value::as_str)
        .map_or_else(|| e.to_string(), str::to_owned);
    Text::plain(format!("{step}: {message}"))
}

/// What `review/start` asks for: what changed in the working tree (staged, unstaged and
/// untracked), or the user's own instructions.
pub fn review_target(instructions: &str) -> Value {
    let instructions = instructions.trim();
    if instructions.is_empty() {
        json!({"type": "uncommittedChanges"})
    } else {
        json!({"type": "custom", "instructions": instructions})
    }
}

/// `/review [instructions]` for a session in `cwd`: a review by a `codex app-server` of the
/// daemon's own, with hooks off (the denrei plugin's would take its turn for a session's),
/// on a new thread that isn't written (`ephemeral`), read-only and asking nothing. The
/// session's own thread isn't touched, so it can run while a turn runs. The review's text
/// (Codex's `exitedReviewMode`), as Markdown.
pub async fn review(bin: &Path, cwd: &str, instructions: &str) -> Result<String, Text> {
    if super::resolve_dir(cwd).as_deref() != Ok(cwd) {
        return Err(Text::session_moved());
    }
    let init = request(
        0,
        "initialize",
        json!({"clientInfo": client(), "capabilities": null}),
    );
    let target = review_target(instructions);
    let mut thread: Option<String> = None;
    let mut review: Option<String> = None;
    let mut error: Option<Text> = None;
    let ran = run_lines(
        bin,
        &["app-server", "--disable", "hooks"].map(str::to_owned),
        Path::new(cwd),
        vec![init],
        REVIEW_TIMEOUT,
        Some(&ASK_SLOTS),
        None,
        |v| review_step(&v, cwd, &target, &mut thread, &mut review, &mut error),
    )
    .await
    .map_err(Text::plain)?;
    if let Some(why) = error {
        return Err(why);
    }
    match review {
        Some(text) if !text.trim().is_empty() => Ok(text),
        Some(_) => Err(Text::nothing_said()),
        None => Err(ran.err.map(Text::plain).unwrap_or_else(Text::it_failed)),
    }
}

/// One message of the review's app-server: what to send next, or done.
fn review_step(
    v: &Value,
    cwd: &str,
    target: &Value,
    thread: &mut Option<String>,
    review: &mut Option<String>,
    error: &mut Option<Text>,
) -> Flow {
    // A request of the server's: answered no (with no approvals asked, none is expected).
    if let (Some(id), Some(_)) = (v.get("id"), v.get("method")) {
        return Flow::Send(vec![
            json!({"jsonrpc": "2.0", "id": id,
                "error": {"code": -32601, "message": "denrei answers no requests"}})
            .to_string(),
        ]);
    }
    match v.get("id").and_then(Value::as_u64) {
        Some(n) if v.get("error").is_some() => {
            let step = ["initialize", "thread/start", "review/start"]
                .get(n as usize)
                .copied()
                .unwrap_or("codex");
            *error = Some(rpc_error(step, &v["error"]));
            return Flow::Done;
        }
        Some(0) => {
            return Flow::Send(vec![
                json!({"jsonrpc": "2.0", "method": "initialized"}).to_string(),
                request(
                    1,
                    "thread/start",
                    json!({"cwd": cwd, "ephemeral": true, "sandbox": "read-only",
                        "approvalPolicy": "never"}),
                ),
            ]);
        }
        Some(1) => {
            let Some(id) = v.pointer("/result/thread/id").and_then(Value::as_str) else {
                *error = Some(Text::plain("thread/start: no thread"));
                return Flow::Done;
            };
            *thread = Some(id.to_owned());
            return Flow::Send(vec![request(
                2,
                "review/start",
                json!({"threadId": id, "target": target}),
            )]);
        }
        _ => {}
    }
    let ours = thread.is_some()
        && v.pointer("/params/threadId").and_then(Value::as_str) == thread.as_deref();
    match v.get("method").and_then(Value::as_str) {
        Some("item/completed")
            if ours
                && v.pointer("/params/item/type").and_then(Value::as_str)
                    == Some("exitedReviewMode") =>
        {
            *review = Some(
                v.pointer("/params/item/review")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            );
            Flow::Done
        }
        Some("turn/completed") if ours => {
            if review.is_none() {
                *error = Some(turn_error(v).unwrap_or_else(Text::nothing_said));
            }
            Flow::Done
        }
        _ => Flow::Next,
    }
}

/// Why a turn that `turn/completed` reports didn't finish, if it didn't.
fn turn_error(v: &Value) -> Option<Text> {
    let turn = v.pointer("/params/turn")?;
    if turn.get("status").and_then(Value::as_str) == Some("completed") {
        return None;
    }
    let message = turn
        .pointer("/error/message")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            turn.get("status")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "it failed".to_owned());
    Some(Text::plain(message))
}

/// Whether a thread's `status` says a turn runs in it.
fn thread_active(status: Option<&Value>) -> bool {
    status.and_then(|s| s.get("type")).and_then(Value::as_str) == Some("active")
}

/// What the compaction of a thread does next, after a message of the app-server.
#[derive(Debug, PartialEq)]
pub enum Next {
    Send(Vec<String>),
    Done(Result<(), Text>),
}

/// The JSON-RPC exchange of `/compact` with Codex's local app-server: `initialize`,
/// `thread/resume`, then, once the thread is idle, `thread/compact/start`, done when the
/// compaction's own turn completes.
pub struct Compaction<'a> {
    thread: &'a str,
    /// `thread/resume` found a turn still ending: compacted once the thread is idle.
    waiting: bool,
    /// `thread/compact/start` was sent.
    sent: bool,
    /// The compaction's turn: the first to start once it was sent, or the one its
    /// `contextCompaction` item is of. A turn that ended before (the one the released `Stop`
    /// hook held) completes as none of it.
    turn: Option<String>,
    /// Codex said the context was compacted (`contextCompaction`).
    compacted: bool,
}

impl<'a> Compaction<'a> {
    pub fn new(thread: &'a str) -> Self {
        Self {
            thread,
            waiting: false,
            sent: false,
            turn: None,
            compacted: false,
        }
    }

    /// The first message.
    pub fn start(&self) -> String {
        request(
            0,
            "initialize",
            json!({"clientInfo": client(), "capabilities": null}),
        )
    }

    fn compact(&mut self) -> Next {
        self.waiting = false;
        self.sent = true;
        Next::Send(vec![request(
            2,
            "thread/compact/start",
            json!({"threadId": self.thread}),
        )])
    }

    pub fn on(&mut self, v: &Value) -> Next {
        // A request of the server's: answered no (a compaction asks for nothing).
        if let (Some(id), Some(_)) = (v.get("id"), v.get("method")) {
            return Next::Send(vec![
                json!({"jsonrpc": "2.0", "id": id,
                    "error": {"code": -32601, "message": "denrei answers no requests"}})
                .to_string(),
            ]);
        }
        if let Some(id) = v.get("id").and_then(Value::as_u64) {
            if let Some(e) = v.get("error") {
                let step = ["initialize", "thread/resume", "thread/compact/start"]
                    .get(id as usize)
                    .copied()
                    .unwrap_or("codex");
                return Next::Done(Err(rpc_error(step, e)));
            }
            return match id {
                0 => Next::Send(vec![
                    json!({"jsonrpc": "2.0", "method": "initialized"}).to_string(),
                    // Its turns aren't needed: only whether it is idle.
                    request(
                        1,
                        "thread/resume",
                        json!({"threadId": self.thread, "excludeTurns": true}),
                    ),
                ]),
                1 if thread_active(v.pointer("/result/thread/status")) => {
                    self.waiting = true;
                    Next::Send(Vec::new())
                }
                1 => self.compact(),
                _ => Next::Send(Vec::new()),
            };
        }
        if v.pointer("/params/threadId").and_then(Value::as_str) != Some(self.thread) {
            return Next::Send(Vec::new());
        }
        let method = v.get("method").and_then(Value::as_str);
        if self.waiting {
            if method == Some("thread/status/changed")
                && !thread_active(v.pointer("/params/status"))
            {
                return self.compact();
            }
            return Next::Send(Vec::new());
        }
        if !self.sent {
            return Next::Send(Vec::new());
        }
        let turn = v
            .pointer("/params/turn/id")
            .or_else(|| v.pointer("/params/turnId"))
            .and_then(Value::as_str);
        let compaction =
            v.pointer("/params/item/type").and_then(Value::as_str) == Some("contextCompaction");
        match method {
            Some("turn/started") if self.turn.is_none() => {
                self.turn = turn.map(str::to_owned);
                Next::Send(Vec::new())
            }
            Some("item/started" | "item/completed") if compaction => {
                if self.turn.is_none() {
                    self.turn = turn.map(str::to_owned);
                }
                if method == Some("item/completed") && turn == self.turn.as_deref() {
                    self.compacted = true;
                }
                Next::Send(Vec::new())
            }
            Some("turn/completed") if turn.is_some() && turn == self.turn.as_deref() => {
                Next::Done(match turn_error(v) {
                    Some(why) => Err(why),
                    None if self.compacted => Ok(()),
                    None => Err(Text::plain("it didn't compact")),
                })
            }
            Some("error") => Next::Done(Err(Text::plain(
                v.pointer("/params/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("it failed")
                    .to_owned(),
            ))),
            _ => Next::Send(Vec::new()),
        }
    }
}

/// `/compact` of Codex thread `thread`: on Codex's local app-server, which a launched
/// session's wakes resume the thread on, so the compaction is the thread's own (a second
/// app-server would write the thread under the one that holds it). Over its control socket
/// (`codex app-server proxy`, a WebSocket), `thread/resume`, then `thread/compact/start`,
/// until the compaction's turn completes. It takes one of the places compactions have, and
/// all of it, the wait for the place included, has `COMPACT_TIMEOUT`. `cancel` (rc off,
/// End) stops it before `thread/compact/start` is sent, and the wait after, not Codex's
/// compaction.
pub async fn compact(
    bin: &Path,
    cwd: &str,
    thread: &str,
    cancel: &(dyn Fn() -> bool + Send + Sync),
) -> Result<(), Text> {
    if !super::is_uuid(thread) {
        return Err(Text::thread_not_uuid());
    }
    match tokio::time::timeout(COMPACT_TIMEOUT, compact_in_time(bin, cwd, thread, cancel)).await {
        Ok(r) => r,
        Err(_) => Err(Text::command_slow()),
    }
}

async fn compact_in_time(
    bin: &Path,
    cwd: &str,
    thread: &str,
    cancel: &(dyn Fn() -> bool + Send + Sync),
) -> Result<(), Text> {
    let _place = super::slash::COMPACT_SLOTS
        .acquire()
        .await
        .map_err(|_| Text::it_failed())?;
    if cancel() {
        return Err(Text::restart_withdrawn());
    }
    if super::resolve_dir(cwd).as_deref() != Ok(cwd) {
        return Err(Text::session_moved());
    }
    let mut start = tokio::process::Command::new(bin);
    start
        .args(["app-server", "daemon", "start"])
        .current_dir(cwd);
    match super::run_command(start).await {
        Ok((true, _, _)) => {}
        Ok((false, _, err)) => {
            let why = super::last_line(&err)
                .map(Text::plain)
                .unwrap_or_else(Text::it_failed);
            return Err(Text::app_server_failed(&why));
        }
        Err(e) => return Err(Text::app_server_failed(&Text::plain(e.to_string()))),
    }
    let mut c = Compaction::new(thread);
    over_proxy(bin, cwd, &mut c, cancel).await
}

/// An exchange with Codex's local app-server: its first message, then what it does next
/// after each message of the server's.
pub trait Exchange {
    fn start(&self) -> String;
    fn on(&mut self, v: &Value) -> Next;
}

impl Exchange for Compaction<'_> {
    fn start(&self) -> String {
        Compaction::start(self)
    }
    fn on(&mut self, v: &Value) -> Next {
        Compaction::on(self, v)
    }
}

/// Runs exchange `c` with Codex's local app-server over its control socket (`codex
/// app-server proxy` in `cwd`, a WebSocket), which the caller has made sure runs. `cancel`
/// is asked every `CANCEL_POLL` and before anything more is sent.
async fn over_proxy<E: Exchange>(
    bin: &Path,
    cwd: &str,
    c: &mut E,
    cancel: &(dyn Fn() -> bool + Send + Sync),
) -> Result<(), Text> {
    let mut proxy = tokio::process::Command::new(bin);
    proxy
        .args(["app-server", "proxy"])
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = proxy.spawn().map_err(|e| Text::plain(e.to_string()))?;
    let (Some(out), Some(input)) = (child.stdout.take(), child.stdin.take()) else {
        return Err(Text::it_failed());
    };
    let result = talk(out, input, c, cancel).await;
    let _ = child.kill().await;
    result
}

async fn talk<E: Exchange>(
    out: tokio::process::ChildStdout,
    input: tokio::process::ChildStdin,
    c: &mut E,
    cancel: &(dyn Fn() -> bool + Send + Sync),
) -> Result<(), Text> {
    let (mut ws, _) =
        tokio_tungstenite::client_async("ws://localhost/", tokio::io::join(out, input))
            .await
            .map_err(|e| Text::plain(format!("codex app-server proxy: {e}")))?;
    ws.send(Message::text(c.start()))
        .await
        .map_err(|e| Text::plain(e.to_string()))?;
    loop {
        let msg = tokio::select! {
            m = ws.next() => m,
            () = tokio::time::sleep(CANCEL_POLL) => {
                if cancel() {
                    return Err(Text::restart_withdrawn());
                }
                continue;
            }
        };
        let text = match msg {
            Some(Ok(Message::Text(t))) => t.to_string(),
            Some(Ok(Message::Close(_))) | None => {
                return Err(Text::plain("codex app-server closed the connection"));
            }
            Some(Ok(_)) => continue,
            Some(Err(e)) => return Err(Text::plain(e.to_string())),
        };
        let Ok(v) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        match c.on(&v) {
            Next::Done(r) => return r,
            Next::Send(lines) => {
                // Not wanted any more: nothing more is asked, `thread/compact/start` least.
                if !lines.is_empty() && cancel() {
                    return Err(Text::restart_withdrawn());
                }
                for line in lines {
                    ws.send(Message::text(line))
                        .await
                        .map_err(|e| Text::plain(e.to_string()))?;
                }
            }
        }
    }
}

/// How long setting a thread's permission mode has, once Codex's local app-server runs.
pub const MODE_TIMEOUT: Duration = Duration::from_secs(30);

/// The JSON-RPC exchange that sets a thread's permission mode on Codex's local app-server,
/// for its later turns: `initialize` (with Codex's experimental API, which
/// `thread/settings/update` is part of), `thread/resume` without its turns (for the model
/// and effort the thread has, and whether it is idle), then, once the thread is idle,
/// `thread/settings/update` with the approval policy, who reviews approvals, and the
/// collaboration mode (`plan` or `default`, with the model and effort the thread is to
/// run).
pub struct ModeUpdate<'a> {
    thread: &'a str,
    settings: &'a denrei_proto::LaunchSettings,
    /// Called right before `thread/settings/update` is sent.
    on_send: &'a (dyn Fn() + Send + Sync),
    /// `thread/resume` found a turn still ending: the model and effort to send once the
    /// thread is idle.
    waiting: Option<(String, Option<String>)>,
    /// `thread/settings/update` was sent, and Codex answered it with no error (yet).
    sent: bool,
}

/// Why a mode wasn't set, and whether Codex may have set it all the same (the update was
/// sent, and its answer never came).
#[derive(Debug, Clone, PartialEq)]
pub struct ModeFailure {
    pub why: Text,
    pub maybe_applied: bool,
}

impl<'a> ModeUpdate<'a> {
    pub fn new(
        thread: &'a str,
        settings: &'a denrei_proto::LaunchSettings,
        on_send: &'a (dyn Fn() + Send + Sync),
    ) -> Self {
        Self {
            thread,
            settings,
            on_send,
            waiting: None,
            sent: false,
        }
    }

    /// The `thread/settings/update` of mode `mode` (`manual`, `auto`, `plan`), for a thread
    /// that runs `model` with `effort`.
    pub fn update(&self, model: &str, effort: Option<&str>) -> Value {
        let mode = self.settings.mode.as_deref();
        let reviewer = if mode == Some("auto") {
            "auto_review"
        } else {
            "user"
        };
        let kind = if mode == Some("plan") {
            "plan"
        } else {
            "default"
        };
        let mut p = json!({
            "threadId": self.thread,
            "approvalPolicy": "on-request",
            "approvalsReviewer": reviewer,
            "collaborationMode": {"mode": kind, "settings": {
                "model": model, "reasoning_effort": effort, "developer_instructions": null}},
        });
        if let Some(m) = &self.settings.model {
            p["model"] = json!(m);
        }
        if let Some(e) = &self.settings.effort {
            p["effort"] = json!(e);
        }
        p
    }

    fn send(&mut self, model: &str, effort: Option<&str>) -> Next {
        self.waiting = None;
        (self.on_send)();
        self.sent = true;
        Next::Send(vec![request(
            2,
            "thread/settings/update",
            self.update(model, effort),
        )])
    }

    /// Whether Codex may have taken the update: sent, with no error back.
    pub fn maybe_applied(&self) -> bool {
        self.sent
    }
}

impl Exchange for ModeUpdate<'_> {
    fn start(&self) -> String {
        request(
            0,
            "initialize",
            json!({"clientInfo": client(), "capabilities": {"experimentalApi": true}}),
        )
    }

    fn on(&mut self, v: &Value) -> Next {
        if let (Some(id), Some(_)) = (v.get("id"), v.get("method")) {
            return Next::Send(vec![
                json!({"jsonrpc": "2.0", "id": id,
                    "error": {"code": -32601, "message": "denrei answers no requests"}})
                .to_string(),
            ]);
        }
        let Some(id) = v.get("id").and_then(Value::as_u64) else {
            if v.pointer("/params/threadId").and_then(Value::as_str) == Some(self.thread)
                && v.get("method").and_then(Value::as_str) == Some("thread/status/changed")
                && !thread_active(v.pointer("/params/status"))
                && let Some((model, effort)) = self.waiting.take()
            {
                return self.send(&model, effort.as_deref());
            }
            return Next::Send(Vec::new());
        };
        if let Some(e) = v.get("error") {
            let step = ["initialize", "thread/resume", "thread/settings/update"]
                .get(id as usize)
                .copied()
                .unwrap_or("codex");
            // An error answer to the update: Codex didn't take it.
            if id == 2 {
                self.sent = false;
            }
            return Next::Done(Err(rpc_error(step, e)));
        }
        match id {
            0 => Next::Send(vec![
                json!({"jsonrpc": "2.0", "method": "initialized"}).to_string(),
                request(
                    1,
                    "thread/resume",
                    json!({"threadId": self.thread, "excludeTurns": true}),
                ),
            ]),
            1 => {
                let r = &v["result"];
                let model = self
                    .settings
                    .model
                    .as_deref()
                    .or_else(|| r.get("model").and_then(Value::as_str));
                let Some(model) = model.map(str::to_owned) else {
                    return Next::Done(Err(Text::plain("thread/resume: no model")));
                };
                let effort = self
                    .settings
                    .effort
                    .as_deref()
                    .or_else(|| r.get("reasoningEffort").and_then(Value::as_str))
                    .map(str::to_owned);
                // A turn still ending (the one a released `Stop` hook held) would run on
                // with what it had: the update waits for it.
                if thread_active(r.pointer("/thread/status")) {
                    self.waiting = Some((model, effort));
                    return Next::Send(Vec::new());
                }
                self.send(&model, effort.as_deref())
            }
            2 => Next::Done(Ok(())),
            _ => Next::Send(Vec::new()),
        }
    }
}

/// Sets the permission mode of `settings` (one of `settings::CODEX_MODES`) on Codex thread
/// `thread` for its later turns, on Codex's local app-server, which the caller has made
/// sure runs: `codex exec resume --remote` takes no override but the model and effort, and
/// no flag of Codex's sets plan mode. `cancel`: the settings wake was withdrawn. `on_send`
/// is called right before the update is sent.
pub async fn apply_mode(
    bin: &Path,
    cwd: &str,
    thread: &str,
    settings: &denrei_proto::LaunchSettings,
    cancel: &(dyn Fn() -> bool + Send + Sync),
    on_send: &(dyn Fn() + Send + Sync),
) -> Result<(), ModeFailure> {
    let not_sent = |why| ModeFailure {
        why,
        maybe_applied: false,
    };
    if !super::is_uuid(thread) {
        return Err(not_sent(Text::thread_not_uuid()));
    }
    if super::resolve_dir(cwd).as_deref() != Ok(cwd) {
        return Err(not_sent(Text::session_moved()));
    }
    let mut c = ModeUpdate::new(thread, settings, on_send);
    let r = match tokio::time::timeout(MODE_TIMEOUT, over_proxy(bin, cwd, &mut c, cancel)).await {
        Ok(r) => r,
        Err(_) => Err(Text::command_slow()),
    };
    r.map_err(|why| ModeFailure {
        why,
        maybe_applied: c.maybe_applied(),
    })
}

#[cfg(test)]
mod tests;
