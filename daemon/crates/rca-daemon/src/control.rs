//! LocalControl: the Unix socket used by hooks, CLI commands and the development client
//! (docs/spec/01-architecture.md#local-control-socket).
//!
//! The first line of a connection says what it is:
//! - `{"type":"hook","agent":..,"event":..,"input":{..}}`: one hook call. The daemon answers
//!   with optional `deliver` messages (each acknowledged by `ack`), then one `result`.
//! - `{"type":"cli","cmd":..,"args":{..}}`: one CLI request, answered by one `result`.
//! - `{"type":"client","device":..}`: a development client. After it, the connection carries
//!   application messages (docs/spec/05-protocol.md) as JSON lines in both directions.

use std::collections::BTreeMap;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Context, bail};
use rca_proto::{Agent, ClientMessage, CommandResult, ServerMessage};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::broadcast::error::RecvError;
use tokio::time::{sleep_until, timeout};

use crate::engine::{
    CloseReason, Delivery, DiffToken, Engine, HookCall, HookReply, PermWait, StopPoll, StopWait,
    WaitSignal, permission_output,
};
use crate::paths::Paths;

pub const MAX_REQUEST: u64 = 1024 * 1024;
const FIRST_LINE_TIMEOUT: Duration = Duration::from_secs(5);
const ACK_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const DIFF_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LocalRequest {
    Hook {
        agent: Agent,
        event: String,
        input: Value,
    },
    Cli {
        cmd: String,
        #[serde(default)]
        args: Value,
    },
    Client {
        #[serde(default)]
        device: Option<String>,
    },
    Ack {
        #[serde(rename = "promptId")]
        prompt_id: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LocalReply {
    Deliver {
        #[serde(rename = "promptId")]
        prompt_id: String,
        text: String,
    },
    Result {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
}

pub type SharedEngine = Arc<Mutex<Engine>>;

fn lock(engine: &SharedEngine) -> MutexGuard<'_, Engine> {
    engine.lock().unwrap_or_else(|e| e.into_inner())
}

/// The bound socket and the daemon's lock. Dropping it removes the socket file, if it is
/// still ours.
pub struct Bound {
    pub listener: UnixListener,
    path: PathBuf,
    ino: u64,
    _lock: std::fs::File,
}

impl Drop for Bound {
    fn drop(&mut self) {
        if std::fs::metadata(&self.path).is_ok_and(|m| m.ino() == self.ino) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

pub fn ensure_private_dir(dir: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// The uid of the process at the other end of a Unix socket.
pub fn peer_uid(fd: &impl AsRawFd) -> Option<u32> {
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: getpeereid only writes the two integers we pass.
    let rc = unsafe { libc::getpeereid(fd.as_raw_fd(), &mut uid, &mut gid) };
    (rc == 0).then_some(uid)
}

pub fn my_uid() -> u32 {
    // SAFETY: getuid has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}

/// Binds the control socket. Startup is serialized by a lock in the data directory, and
/// only a stale socket (never another kind of file) is removed.
pub fn bind(paths: &Paths) -> anyhow::Result<Bound> {
    ensure_private_dir(&paths.data)?;
    let lock_path = paths.data.join("daemon.lock");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .with_context(|| format!("cannot open {}", lock_path.display()))?;
    // SAFETY: flock on a file descriptor we own.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        bail!("another rca daemon is already running (lock {})", lock_path.display());
    }
    // The socket's directory is made private only when it is rca's own (or new): an
    // RCA_CONTROL_SOCK in a shared directory leaves that directory alone.
    if let Some(parent) = paths.socket.parent()
        && (parent == paths.data || !parent.exists())
    {
        ensure_private_dir(parent)?;
    }
    if let Ok(meta) = std::fs::symlink_metadata(&paths.socket) {
        if !meta.file_type().is_socket() {
            bail!("{} exists and is not a socket; refusing to replace it", paths.socket.display());
        }
        if std::os::unix::net::UnixStream::connect(&paths.socket).is_ok() {
            bail!("another rca daemon is already running ({})", paths.socket.display());
        }
        std::fs::remove_file(&paths.socket)
            .with_context(|| format!("cannot remove stale {}", paths.socket.display()))?;
    }
    let listener = UnixListener::bind(&paths.socket)
        .with_context(|| format!("cannot bind {}", paths.socket.display()))?;
    std::fs::set_permissions(&paths.socket, std::fs::Permissions::from_mode(0o600))?;
    let ino = std::fs::metadata(&paths.socket)?.ino();
    Ok(Bound {
        listener,
        path: paths.socket.clone(),
        ino,
        _lock: lock,
    })
}

/// Accepts connections until the listener fails.
pub async fn serve(listener: &UnixListener, engine: SharedEngine) -> anyhow::Result<()> {
    let uid = my_uid();
    loop {
        let (stream, _) = listener.accept().await?;
        match stream.peer_cred() {
            Ok(cred) if cred.uid() == uid => {}
            _ => {
                tracing::warn!("dropped a control connection from another user");
                continue;
            }
        }
        let engine = engine.clone();
        tokio::spawn(async move {
            if let Err(e) = handle(stream, engine).await {
                tracing::debug!(error = %e, "control connection ended");
            }
        });
    }
}

/// Line reader that keeps partial input across cancelled reads.
pub struct Lines {
    reader: BufReader<OwnedReadHalf>,
    buf: Vec<u8>,
}

impl Lines {
    pub fn new(rd: OwnedReadHalf) -> Self {
        Self {
            reader: BufReader::new(rd),
            buf: Vec::new(),
        }
    }

    /// The next line, or `None` at EOF. Cancel-safe.
    pub async fn next(&mut self) -> std::io::Result<Option<String>> {
        loop {
            let room = MAX_REQUEST.saturating_sub(self.buf.len() as u64);
            if room == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "line too long",
                ));
            }
            let n = (&mut self.reader)
                .take(room)
                .read_until(b'\n', &mut self.buf)
                .await?;
            if n == 0 && self.buf.is_empty() {
                return Ok(None);
            }
            if self.buf.last() == Some(&b'\n') || n == 0 {
                let line = String::from_utf8_lossy(&self.buf).trim_end().to_owned();
                self.buf.clear();
                return Ok(Some(line));
            }
        }
    }
}

pub async fn write_json<T: Serialize>(wr: &mut OwnedWriteHalf, msg: &T) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(msg).map_err(std::io::Error::other)?;
    line.push(b'\n');
    match timeout(WRITE_TIMEOUT, wr.write_all(&line)).await {
        Ok(r) => r,
        Err(_) => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "write timed out",
        )),
    }
}

/// Diff of a file edit, masked, computed off the engine lock and bounded in time. Returns
/// the diff and the session state it was computed for.
async fn edit_diff(
    engine: &SharedEngine,
    agent: Agent,
    event: &str,
    input: &Value,
) -> (Option<String>, Option<DiffToken>) {
    let (token, redactor) = {
        let e = lock(engine);
        match e.diff_gate(agent, event, input) {
            Some(t) => (t, e.redactor().clone()),
            None => return (None, None),
        }
    };
    let tool = input
        .get("tool_name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let tool_input = input.get("tool_input").cloned().unwrap_or(Value::Null);
    let work = tokio::task::spawn_blocking(move || {
        crate::diff::tool_diff(&tool, &tool_input, &|s| redactor.text(s))
    });
    match timeout(DIFF_TIMEOUT, work).await {
        Ok(Ok(diff)) => (diff, Some(token)),
        _ => (None, None),
    }
}

async fn handle(stream: UnixStream, engine: SharedEngine) -> anyhow::Result<()> {
    let (rd, mut wr) = stream.into_split();
    let mut lines = Lines::new(rd);
    let Some(first) = timeout(FIRST_LINE_TIMEOUT, lines.next())
        .await
        .context("no request")??
    else {
        return Ok(());
    };
    let request: LocalRequest = serde_json::from_str(&first).context("bad request")?;
    match request {
        LocalRequest::Hook {
            agent,
            event,
            input,
        } => {
            let (diff, diff_token) = edit_diff(&engine, agent, &event, &input).await;
            let reply = lock(&engine).hook(HookCall {
                agent,
                event,
                input,
                diff,
                diff_token,
            });
            handle_hook(reply, &engine, &mut lines, &mut wr).await
        }
        LocalRequest::Cli { cmd, args } => {
            let reply = cli(&engine, &cmd, &args);
            write_json(&mut wr, &reply).await?;
            Ok(())
        }
        LocalRequest::Client { device } => {
            let device = device.unwrap_or_else(|| "dev-client".to_owned());
            client(engine, device, lines, wr).await
        }
        LocalRequest::Ack { .. } => Ok(()),
    }
}

async fn result(wr: &mut OwnedWriteHalf, output: Option<Value>) -> anyhow::Result<()> {
    write_json(
        wr,
        &LocalReply::Result {
            output,
            message: None,
        },
    )
    .await?;
    Ok(())
}

async fn handle_hook(
    reply: HookReply,
    engine: &SharedEngine,
    lines: &mut Lines,
    wr: &mut OwnedWriteHalf,
) -> anyhow::Result<()> {
    match reply {
        HookReply::Done(output) => result(wr, output).await,
        HookReply::Deliver(d) => deliver(d, engine, lines, wr).await,
        HookReply::StopWait(w) => stop_wait(w, engine, lines, wr).await,
        HookReply::PermWait(p) => perm_wait(p, engine, lines, wr).await,
    }
}

async fn stop_wait(
    w: StopWait,
    engine: &SharedEngine,
    lines: &mut Lines,
    wr: &mut OwnedWriteHalf,
) -> anyhow::Result<()> {
    let StopWait {
        sid,
        waiter,
        mut rx,
        deadline,
    } = w;
    loop {
        tokio::select! {
            sig = rx.recv() => match sig {
                Some(WaitSignal::Wake) => {
                    let poll = lock(engine).stop_poll(&sid, waiter);
                    match poll {
                        StopPoll::Deliver(d) => return deliver(d, engine, lines, wr).await,
                        StopPoll::Wait => {}
                        StopPoll::Release => return result(wr, None).await,
                    }
                }
                Some(WaitSignal::Release) | None => return result(wr, None).await,
            },
            _ = sleep_until(deadline.into()) => {
                lock(engine).stop_wait_ended(&sid, waiter);
                return result(wr, None).await;
            }
            line = lines.next() => {
                if !matches!(line, Ok(Some(_))) {
                    // The hook process went away (Esc at the PC).
                    lock(engine).stop_wait_ended(&sid, waiter);
                    return Ok(());
                }
            }
        }
    }
}

async fn deliver(
    d: Delivery,
    engine: &SharedEngine,
    lines: &mut Lines,
    wr: &mut OwnedWriteHalf,
) -> anyhow::Result<()> {
    let sent = write_json(
        wr,
        &LocalReply::Deliver {
            prompt_id: d.command_id.clone(),
            text: d.text.clone(),
        },
    )
    .await;
    let acked = sent.is_ok()
        && match timeout(ACK_TIMEOUT, lines.next()).await {
            Ok(Ok(Some(line))) => matches!(
                serde_json::from_str::<LocalRequest>(&line),
                Ok(LocalRequest::Ack { prompt_id }) if prompt_id == d.command_id
            ),
            _ => false,
        };
    if !acked {
        lock(engine).delivery_failed(&d);
        let _ = result(wr, None).await;
        return Ok(());
    }
    let output = lock(engine).confirm_delivery(&d);
    if let Err(e) = result(wr, output).await {
        // Claude Code may or may not have seen the instruction.
        lock(engine).delivery_unknown(&d);
        return Err(e);
    }
    Ok(())
}

async fn perm_wait(
    p: PermWait,
    engine: &SharedEngine,
    lines: &mut Lines,
    wr: &mut OwnedWriteHalf,
) -> anyhow::Result<()> {
    let PermWait {
        sid,
        key,
        mut rx,
        deadline,
        ..
    } = p;
    loop {
        tokio::select! {
            outcome = &mut rx => {
                let output = outcome.ok().map(|o| permission_output(&o));
                return result(wr, output).await;
            }
            _ = sleep_until(deadline.into()) => {
                lock(engine).approval_wait_ended(&sid, key, CloseReason::Timeout);
                // A decision may have landed just before the timeout was handled.
                let output = rx.try_recv().ok().map(|o| permission_output(&o));
                return result(wr, output).await;
            }
            line = lines.next() => {
                if !matches!(line, Ok(Some(_))) {
                    lock(engine).approval_wait_ended(&sid, key, CloseReason::HookLost);
                    return Ok(());
                }
            }
        }
    }
}

fn cli(engine: &SharedEngine, cmd: &str, args: &Value) -> LocalReply {
    let mut e = lock(engine);
    match cmd {
        "ping" => LocalReply::Result {
            output: Some(json!({"version": env!("CARGO_PKG_VERSION")})),
            message: None,
        },
        "status" => {
            let sessions = e.summaries();
            let mut text = format!(
                "rca daemon {} · devices connected: {}\n",
                env!("CARGO_PKG_VERSION"),
                e.clients()
            );
            if sessions.is_empty() {
                text.push_str("no sessions\n");
            }
            for s in &sessions {
                text.push_str(&format!(
                    "{} {} {:?} turn={:?} queue={} {}{}\n",
                    if s.rc { "ON " } else { "off" },
                    s.id,
                    s.surface,
                    s.turn,
                    s.queue,
                    s.cwd,
                    s.label
                        .as_deref()
                        .map(|l| format!(" ({l})"))
                        .unwrap_or_default(),
                ));
            }
            LocalReply::Result {
                output: Some(json!({"sessions": sessions})),
                message: Some(text),
            }
        }
        "off" => {
            let target = args.get("session").and_then(Value::as_str);
            let ids = e.cli_off(target);
            let message = if ids.is_empty() {
                "no connected session matched".to_owned()
            } else {
                format!("rc off: {}", ids.join(", "))
            };
            LocalReply::Result {
                output: Some(json!({"sessions": ids})),
                message: Some(message),
            }
        }
        other => LocalReply::Result {
            output: None,
            message: Some(format!("unknown command: {other}")),
        },
    }
}

/// Sends the logged events of one session after its cursor, a page at a time, without
/// holding the engine while writing.
async fn replay(
    engine: &SharedEngine,
    wr: &mut OwnedWriteHalf,
    cursors: &mut BTreeMap<String, i64>,
    sid: &str,
) -> anyhow::Result<()> {
    loop {
        let after = cursors.get(sid).copied().unwrap_or(0);
        let page = lock(engine).events_page(sid, after);
        if page.is_empty() {
            return Ok(());
        }
        for ev in page {
            let cursor = cursors.entry(ev.s.clone()).or_insert(0);
            if ev.seq > *cursor {
                *cursor = ev.seq;
                write_json(wr, &ServerMessage::Event(ev)).await?;
            }
        }
    }
}

struct ClientGuard(SharedEngine);

impl Drop for ClientGuard {
    fn drop(&mut self) {
        lock(&self.0).client_connected(-1);
    }
}

async fn client(
    engine: SharedEngine,
    device: String,
    mut lines: Lines,
    mut wr: OwnedWriteHalf,
) -> anyhow::Result<()> {
    let Some(first) = timeout(Duration::from_secs(30), lines.next())
        .await
        .context("no hello")??
    else {
        return Ok(());
    };
    let hello = match serde_json::from_str::<ClientMessage>(&first) {
        Ok(ClientMessage::Hello(h)) => h,
        _ => bail!("expected hello"),
    };
    lock(&engine).client_connected(1);
    let _guard = ClientGuard(engine.clone());
    let (mut rx, welcome, replay_from, mut cursors) = {
        let e = lock(&engine);
        let rx = e.subscribe();
        let (w, r, c) = e.welcome(&hello);
        (rx, w, r, c)
    };
    write_json(&mut wr, &ServerMessage::Welcome(welcome)).await?;
    for (sid, _) in replay_from {
        replay(&engine, &mut wr, &mut cursors, &sid).await?;
    }
    loop {
        tokio::select! {
            ev = rx.recv() => match ev {
                Ok(ev) => {
                    let cursor = cursors.entry(ev.s.clone()).or_insert(0);
                    if ev.seq <= *cursor {
                        continue;
                    }
                    *cursor = ev.seq;
                    write_json(&mut wr, &ServerMessage::Event(ev)).await?;
                }
                Err(RecvError::Lagged(_)) => {
                    // Fell behind the live stream: catch up from the event log.
                    let mut ids = lock(&engine).session_ids();
                    ids.push(String::new());
                    for sid in ids {
                        replay(&engine, &mut wr, &mut cursors, &sid).await?;
                    }
                }
                Err(RecvError::Closed) => return Ok(()),
            },
            line = lines.next() => {
                let Some(line) = line? else { return Ok(()) };
                if line.trim().is_empty() {
                    continue;
                }
                let reply = match serde_json::from_str::<ClientMessage>(&line) {
                    Ok(ClientMessage::Cmd(cmd)) => lock(&engine).command(&device, &cmd),
                    Ok(ClientMessage::Hello(_)) => CommandResult::err("", "bad_request", "hello was already sent"),
                    Err(e) => CommandResult::err("", "bad_request", format!("cannot parse message: {e}")),
                };
                write_json(&mut wr, &ServerMessage::Result(reply)).await?;
            }
        }
    }
}
