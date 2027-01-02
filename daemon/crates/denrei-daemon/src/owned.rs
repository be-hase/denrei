//! Claude Code processes the daemon runs for sessions launched from a device
//! (docs/spec/02-agent-adapters.md#claude-code-1): `claude -p` with stream-json on its
//! pipes. One driver task per process turns what it writes into the hook calls the engine
//! knows (`control::run_hook`), and what the engine decides into what the
//! process reads: instructions as user messages, approvals as `can_use_tool` answers, a stop
//! as `interrupt`, new settings in place. The engine says when a process starts and when it
//! goes (`OwnedAction`); a watcher tells it when a conversation is open at the Mac.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use denrei_proto::{Agent, LaunchSettings, Text};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

use crate::attach::image_block_data;
use crate::control::{SharedEngine, run_hook};
use crate::engine::{Delivery, HookReply, PermOutcome, StopPoll, WaitSignal, permission_output};
use crate::launch::DirMark;
use crate::owned::mac::{MacHold, Seen, held_elsewhere, held_in, live_records};
use crate::side;
use crate::transcript::Knows;

/// What the engine has the driver do.
#[derive(Debug, Clone, PartialEq)]
pub enum OwnedAction {
    /// Start a process for a conversation (none runs for it).
    Open(Spawn),
    /// Let run `run` go: close its input (interrupting a turn first, when asked), and end it
    /// if it doesn't exit.
    Close {
        sid: String,
        run: u64,
        interrupt: bool,
    },
    /// End what the Codex thread of run `run` runs of the session, which is being ended
    /// (`Engine::codex_end`): reported back with `codex_ended` or `codex_end_failed`.
    End { sid: String, run: u64 },
    /// Codex: let run `run` go for the ChatGPT app, whose user wants its thread there.
    Wanted { run: u64 },
    /// Interrupt the turn of run `run`, if it is still turn `turn_gen` (a stop is for the
    /// turn it was asked in, never the next one).
    Interrupt {
        sid: String,
        run: u64,
        turn_gen: i64,
    },
    /// A process launch `launch` had under a daemon that was killed (`pid`, started at
    /// `start`): ended, alone, if it is still that process. Reported back with
    /// `owned_leftover_done`.
    Leftover {
        launch: String,
        pid: u32,
        start: String,
    },
    /// Close the terminal at the Mac that has the conversation, for a device
    /// (`mac::close_terminal`). Reported back with `owned_closed_at_mac`.
    CloseAtMac {
        launch: String,
        sid: String,
        conversation: String,
        hold: String,
        interrupt: bool,
    },
    /// Run `run`, started under key `from` (a new Codex thread's launch), is session `to`
    /// from now on: a later start for `to` waits until it has exited, and its end is
    /// reported as `to`'s.
    Bound { from: String, to: String, run: u64 },
    /// New settings for run `run`, from `prev`: change `seq` of the launch's settings.
    Settings {
        sid: String,
        run: u64,
        settings: LaunchSettings,
        prev: LaunchSettings,
        seq: u64,
    },
}

/// A process to start (Claude Code), or a Codex thread to open on Codex's app-server.
#[derive(Debug, Clone, PartialEq)]
pub struct Spawn {
    pub agent: Agent,
    /// The session's key. A new Codex thread has none yet: `launch:<launch id>` until its
    /// thread is started (`Engine::codex_bound`).
    pub sid: String,
    /// The launch it is for.
    pub launch: String,
    /// Names this process in the driver's reports: a later one of the same session has a
    /// higher number.
    pub run: u64,
    /// Claude Code's session id of the conversation, or the Codex thread's id (empty for a
    /// thread still to start).
    pub conversation: String,
    pub cwd: String,
    /// Start it in a new worktree of `cwd` (`--worktree`).
    pub worktree: bool,
    /// Continue the conversation (`--resume`); else start it with its id (`--session-id`).
    pub resume: bool,
    /// Codex: the thread a new one is started as a copy of.
    pub copy_of: Option<String>,
    /// A new conversation's name (`--name`).
    pub name: Option<String>,
    /// The mode is always set: `manual` is Claude Code's `default`.
    pub settings: LaunchSettings,
    /// `attach.allow_unsafe_modes`: a process found in `bypassPermissions` without it is
    /// ended before it runs a tool.
    pub allow_unsafe: bool,
    /// Codex: a thread `launch.start` resumes is opened only if it runs no turn.
    pub check_idle: bool,
    /// The directory the launch runs in, as it keeps it (`LaunchRec::dir`); for the first start
    /// of a launch in a new worktree, the directory it is made of. Nothing starts in another one
    /// put at `cwd` since. `None`: it isn't known yet.
    pub dir: Option<crate::launch::DirMark>,
    /// Codex: a turn is known to have run in the thread (the launch stores one did, or it
    /// resumes a conversation), so Codex has a rollout of it: its refusal to open it for
    /// none is a failure of that open, not the end of the launch.
    pub ran: bool,
    /// Codex: something the session started may run in the thread already
    /// (`LaunchRec::codex_open`, `codex_check`). If not, what runs as it is opened is the Mac's.
    pub known: bool,
    /// Codex: the instruction sent last (`LaunchRec::codex_sent`).
    pub sent: Option<String>,
    /// Codex: what the thread's turns started, as the last run knew it (`LaunchRec::codex_work`),
    /// and the turn the session shows, by Codex's id, with whose it is (`LaunchRec::codex_turn`).
    pub work: Vec<crate::store::CodexWork>,
    pub turn: Option<(String, String)>,
    /// Codex: the session is being ended, and nothing follows its thread: the run only ends
    /// what runs in it.
    pub ending: bool,
}

/// A started process: its pipes, its pid (which leads its process group) and start time,
/// and how it ended (`None`: exit status 0, or ended by the driver).
pub struct Proc {
    pub stdin: Pin<Box<dyn AsyncWrite + Send + Sync>>,
    pub stdout: Pin<Box<dyn AsyncRead + Send + Sync>>,
    pub pid: Option<u32>,
    pub start: Option<String>,
    /// The process group to signal to end it and what it started (none for a fake).
    pub group: Option<Arc<Group>>,
    pub exit: oneshot::Receiver<Option<Text>>,
}

/// The process group a process of the daemon's leads. It is signalled only until its
/// leader is reaped: until then the leader's pid, which is the group's id, can't be
/// another process's, so neither can the group.
pub struct Group {
    pgid: u32,
    reaped: std::sync::Mutex<bool>,
}

impl Group {
    fn new(pgid: u32) -> Self {
        Self {
            pgid,
            reaped: std::sync::Mutex::new(false),
        }
    }

    /// Signals the group, if its leader isn't reaped yet.
    pub fn signal(&self, sig: libc::c_int) {
        let reaped = self.reaped.lock().unwrap_or_else(|e| e.into_inner());
        if !*reaped {
            signal_group(self.pgid, sig);
        }
    }

    /// The leader exited (not reaped): what is left of its group ends, and then `reap`
    /// reaps it. Nothing signals the group after.
    fn end<T>(&self, reap: impl FnOnce() -> T) -> T {
        let mut reaped = self.reaped.lock().unwrap_or_else(|e| e.into_inner());
        signal_group(self.pgid, libc::SIGKILL);
        // Waited for, a little, while the group is still surely its own: only the leader
        // (not reaped) is to be left of it. What is still there after is left as it is (it
        // doesn't write the conversation; the leader does), and said.
        let end = Instant::now() + GROUP_WAIT;
        loop {
            match group_others(self.pgid) {
                Some(0) | None => break,
                Some(n) if Instant::now() >= end => {
                    tracing::warn!(
                        pgid = self.pgid,
                        left = n,
                        "what a process of the daemon's started outlived SIGKILL"
                    );
                    break;
                }
                Some(_) => {
                    std::thread::sleep(Duration::from_millis(10));
                    signal_group(self.pgid, libc::SIGKILL);
                }
            }
        }
        let out = reap();
        *reaped = true;
        out
    }
}

/// How long a group's other processes have to go after `SIGKILL`.
const GROUP_WAIT: Duration = Duration::from_millis(500);

/// How many processes of group `pgid` there are besides its leader (`None`: it can't be
/// told here).
#[cfg(target_os = "macos")]
fn group_others(pgid: u32) -> Option<usize> {
    // `PROC_PGRP_ONLY` of <sys/proc_info.h>.
    const PROC_PGRP_ONLY: u32 = 2;
    let mut pids = vec![0 as libc::pid_t; 256];
    let size = libc::c_int::try_from(std::mem::size_of_val(pids.as_slice())).ok()?;
    let n = unsafe { libc::proc_listpids(PROC_PGRP_ONLY, pgid, pids.as_mut_ptr().cast(), size) };
    if n < 0 {
        return None;
    }
    let count = usize::try_from(n).ok()? / std::mem::size_of::<libc::pid_t>();
    Some(
        pids[..count.min(pids.len())]
            .iter()
            .filter(|p| **p > 0 && i64::from(**p) != i64::from(pgid))
            .count(),
    )
}

#[cfg(not(target_os = "macos"))]
fn group_others(_pgid: u32) -> Option<usize> {
    None
}

/// Waits for process `pid`, a child of the daemon's, to exit, without reaping it.
async fn exited(pid: u32) {
    let id = libc::id_t::from(pid);
    let mut chld = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::child()).ok();
    loop {
        let done = {
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            let r = unsafe {
                libc::waitid(
                    libc::P_PID,
                    id,
                    &mut info,
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            };
            // Exited (`si_pid` is set then), or not a child to wait for.
            r != 0 || unsafe { info.si_pid() } != 0
        };
        if done {
            return;
        }
        // Looked at again at the next child signal, or soon (a signal may be missed).
        match &mut chld {
            Some(s) => {
                let _ = tokio::time::timeout(Duration::from_secs(1), s.recv()).await;
            }
            None => tokio::time::sleep(Duration::from_millis(200)).await,
        }
    }
}

/// Starts processes (a fake one in tests).
pub trait Spawner: Send + Sync {
    fn spawn(&self, spec: &Spawn) -> Result<Proc, Text>;
}

/// The arguments of `claude` for `spec`.
pub fn claude_args(spec: &Spawn) -> Vec<String> {
    let mut v: Vec<String> = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--permission-prompt-tool",
        "stdio",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    if spec.resume {
        v.extend(["--resume".to_owned(), spec.conversation.clone()]);
    } else {
        v.extend(["--session-id".to_owned(), spec.conversation.clone()]);
        if let Some(name) = &spec.name {
            v.extend(["--name".to_owned(), name.clone()]);
        }
    }
    if spec.worktree {
        v.push("--worktree".to_owned());
    }
    let s = &spec.settings;
    if let Some(m) = &s.model {
        v.extend(["--model".to_owned(), m.clone()]);
    }
    if let Some(e) = &s.effort {
        v.extend(["--effort".to_owned(), e.clone()]);
    }
    v.extend([
        "--permission-mode".to_owned(),
        claude_mode(s.mode.as_deref()).to_owned(),
    ]);
    v
}

/// The `initialize` request, with the daemon's `PreToolUse` hook, which sees every tool call
/// before it runs, whatever Claude Code's own permission rules allow (one that fails blocks
/// the call), and its `Stop` hook. Sent again (`Driver::ask_work`), its hooks replace the ones
/// registered before, so it is always sent whole. A device can stop each background task by
/// itself (`task.stop`), so an interrupt is to end the turn and leave them all
/// (`perTaskStopAffordance`): without it, Claude Code ends the background subagents too.
fn initialize_request() -> Value {
    json!({
        "subtype": "initialize",
        "perTaskStopAffordance": true,
        "hooks": {
            "PreToolUse": [{
                "hookCallbackIds": [PRE_TOOL_HOOK],
                "onFailure": "block",
            }],
            "Stop": [{"hookCallbackIds": [STOP_HOOK]}],
        },
    })
}

/// Claude Code's name of permission mode `mode` (denrei's `manual` is its `default`).
fn claude_mode(mode: Option<&str>) -> &str {
    match mode {
        None | Some("manual") => "default",
        Some(m) => m,
    }
}

/// The mode Claude Code starts in at a terminal of this Mac, in denrei's names, from its answer
/// to `get_settings` (docs/spec/02-agent-adapters.md#settings): the last `defaultMode` of its
/// settings files, which it lists by precedence, but for `auto` and `bypassPermissions` of a
/// project's own, which it ignores; and `auto` when none names one. A mode a device can't
/// choose, and an answer without the files, is `manual`.
pub(crate) fn terminal_mode(answer: &Value) -> &'static str {
    let Some(sources) = answer.get("sources").and_then(Value::as_array) else {
        return "manual";
    };
    let mut mode = "auto";
    for s in sources {
        let of_project = matches!(
            s.get("source").and_then(Value::as_str),
            Some("projectSettings" | "localSettings")
        );
        let Some(set) = s
            .pointer("/settings/permissions/defaultMode")
            .and_then(Value::as_str)
        else {
            continue;
        };
        mode = match set {
            "auto" if of_project => continue,
            m => crate::launch::settings::CLAUDE_MODES
                .iter()
                .find(|k| **k == m)
                .copied()
                .unwrap_or("manual"),
        };
    }
    mode
}

/// A `get_settings` sent: its id, and the last change of the model or the effort before it.
struct Asked {
    id: String,
    after: u64,
}

/// How far a process is with its start: nothing is given to it before it is through.
enum Starting {
    /// `initialize` was sent.
    Initialize,
    /// `get_settings` was: what it runs with, and what a terminal would.
    Settings,
    /// Its mode was set to the terminal's.
    Mode(&'static str),
    /// A device chose a mode meanwhile, which Claude Code is still to take (`CHOSEN`).
    Chosen,
}

/// `Driver::init_request` while no request of the start itself is waited for
/// (`Starting::Chosen`): no request has this id.
const CHOSEN: &str = "chosen";

/// The oldest Claude Code the driver is known to work with: its stream, control requests
/// and session records as described in docs/spec/02-agent-adapters.md#claude-code-1.
pub const CLAUDE_MINIMUM: &str = "2.1.354";

/// Whether version `v` ("2.1.354", maybe with more after it) is at least `CLAUDE_MINIMUM`.
pub fn version_ok(v: &str) -> bool {
    let parse = |v: &str| -> Option<Vec<u64>> {
        let core = v.split_whitespace().next()?;
        core.split(['.', '-'])
            .take(3)
            .map(|p| p.parse().ok())
            .collect()
    };
    match (parse(v), parse(CLAUDE_MINIMUM)) {
        (Some(have), Some(need)) => have >= need,
        _ => false,
    }
}

/// Signals process group `pgid` (the group a process of the daemon's leads).
fn signal_group(pgid: u32, sig: libc::c_int) {
    if pgid > 1 {
        unsafe { libc::killpg(pgid as libc::pid_t, sig) };
    }
}

/// Variables of the daemon's environment the process doesn't get: they would make it a
/// child of another Claude Code session.
fn inherited_from_claude(name: &str) -> bool {
    name == "CLAUDECODE" || name == "CLAUDE_PID" || name.starts_with("CLAUDE_CODE_")
}

/// Starts `claude` itself.
pub struct ClaudeSpawner {
    pub bins: crate::launch::Bins,
}

impl Spawner for ClaudeSpawner {
    fn spawn(&self, spec: &Spawn) -> Result<Proc, Text> {
        let Some(bin) = self.bins.get(Agent::Claude) else {
            return Err(Text::command_not_found("claude"));
        };
        let mut cmd = tokio::process::Command::new(&bin);
        cmd.args(claude_args(spec))
            .current_dir(&spec.cwd)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            // Its own process group, so that its tools end with it.
            .process_group(0)
            .kill_on_drop(true);
        for (name, _) in std::env::vars_os() {
            if name.to_str().is_some_and(inherited_from_claude) {
                cmd.env_remove(&name);
            }
        }
        // After that: the user's shell may set such a variable (Amazon Bedrock's, say).
        crate::agent_env::give(&mut cmd);
        crate::paths::user_umask(&mut cmd);
        let mut child = cmd
            .spawn()
            .map_err(|e| Text::plain(format!("claude: {e}")))?;
        let pid = child.id();
        let start = pid.and_then(crate::launch::proc_start);
        let group = pid.map(|p| Arc::new(Group::new(p)));
        let stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        let mut stderr = child.stderr.take().expect("piped");
        let (tx, rx) = oneshot::channel();
        let ended = group.clone();
        tokio::spawn(async move {
            // Only the end of the error output is kept, for the reason.
            let tail = tokio::spawn(async move {
                let mut tail = Vec::new();
                let mut buf = [0u8; 8192];
                while let Ok(n) = stderr.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    tail.extend_from_slice(&buf[..n]);
                    if tail.len() > 8 * 1024 {
                        tail.drain(..tail.len() - 8 * 1024);
                    }
                }
                tail
            });
            // Its group ends before it is reaped (see `Group`).
            let status = match (pid, &ended) {
                (Some(p), Some(g)) => {
                    exited(p).await;
                    match g.end(|| child.try_wait()) {
                        Ok(Some(st)) => Ok(st),
                        Ok(None) => child.wait().await,
                        Err(e) => Err(e),
                    }
                }
                _ => child.wait().await,
            };
            // A tool it left may hold the error output open: not waited for long.
            let tail = tokio::time::timeout(Duration::from_millis(200), tail)
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default();
            let why = match status {
                Ok(st) if st.success() => None,
                Ok(st) => {
                    let text = String::from_utf8_lossy(&tail);
                    let last = text.lines().rev().find(|l| !l.trim().is_empty());
                    Some(Text::plain(match last {
                        Some(l) => format!("{st}: {}", crate::util::truncate_chars(l.trim(), 300)),
                        None => st.to_string(),
                    }))
                }
                Err(e) => Some(Text::plain(format!("claude: {e}"))),
            };
            let _ = tx.send(why);
        });
        Ok(Proc {
            stdin: Box::pin(stdin),
            stdout: Box::pin(stdout),
            pid,
            start,
            group,
            exit: rx,
        })
    }
}

fn lock(e: &SharedEngine) -> std::sync::MutexGuard<'_, crate::engine::Engine> {
    e.lock().unwrap_or_else(|e| e.into_inner())
}

/// How long the catch-up's read may take, as the hooks' reads of a transcript.
#[cfg(not(test))]
const CATCH_UP_WAIT: Duration = Duration::from_secs(2);
/// The tests run many at once: a slow machine isn't what they are about.
#[cfg(test)]
const CATCH_UP_WAIT: Duration = Duration::from_secs(30);

/// Catches session `sid` up as run `run` opens its conversation again, with what its
/// transcript (`path`, or the session's) has that the session didn't mirror
/// (`Engine::catch_up_wanted`), read off the lock. Returns the Codex turns it read that
/// ended: what is still heard of them is past.
pub(crate) async fn catch_up(
    engine: &SharedEngine,
    sid: &str,
    run: u64,
    path: Option<&str>,
) -> Vec<String> {
    let Some(want) = lock(engine).catch_up_wanted(sid, run, path) else {
        return Vec::new();
    };
    let read = want.clone();
    let read = tokio::time::timeout(
        CATCH_UP_WAIT,
        tokio::task::spawn_blocking(move || read.read()),
    )
    .await
    .ok()
    .and_then(Result::ok);
    lock(engine).caught_up(sid, run, want, read)
}

/// Shows what another Codex wrote in the thread of session `sid` since the last look, from its
/// rollout `path`, which is at `moved_to` if it was archived. `over`: it has let go of the thread,
/// and nothing more comes of it. `left`: nothing else has the thread either
/// (`CatchUpWant::left`). Whether the rollout was read.
pub(crate) async fn follow(
    engine: &SharedEngine,
    sid: &str,
    path: &str,
    moved_to: Option<String>,
    over: bool,
    left: bool,
) -> bool {
    let Some((run, mut want)) = lock(engine).follow_wanted(sid, Some(path), over) else {
        return false;
    };
    want.moved_to = moved_to;
    want.left = left;
    let read = want.clone();
    let Ok(read) = tokio::task::spawn_blocking(move || read.read()).await else {
        return false;
    };
    let found = read != crate::transcript::CaughtUp::Refused;
    lock(engine).caught_up(sid, run, want, Some(read));
    found
}

/// Settles owned session `sid`'s cursor, for run `run`, at the end of its transcript as it
/// is now, when it is to be read from there (`transcript::FROM_THE_END`), off the lock:
/// what is written after this is read on, and caught up when the daemon opens the
/// conversation again.
pub(crate) async fn settle_end(engine: &SharedEngine, sid: &str, run: u64) {
    let Some(path) = lock(engine).end_wanted(sid, run) else {
        return;
    };
    let read = path.clone();
    let found = tokio::time::timeout(
        CATCH_UP_WAIT,
        tokio::task::spawn_blocking(move || crate::transcript::end_of(&read)),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .flatten();
    if let Some((end, mark)) = found {
        lock(engine).end_found(sid, run, &path, end, mark);
    }
}

/// What a driver hears from the engine.
enum ToDriver {
    Close {
        interrupt: bool,
    },
    /// Codex: end what the thread runs, and say so.
    End,
    /// Codex: let go of the thread once it is idle, for the ChatGPT app.
    Wanted,
    Interrupt {
        turn_gen: i64,
    },
    Settings {
        settings: LaunchSettings,
        prev: LaunchSettings,
        seq: u64,
    },
    /// Claude Code: a side question.
    Side(side::ToProcess),
    /// The daemon stops: the process group ends now.
    Shutdown,
}

/// A setting a process changes in place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setting {
    Model,
    Effort,
    Mode,
}

impl Setting {
    pub const ALL: [Setting; 3] = [Setting::Model, Setting::Effort, Setting::Mode];

    pub fn index(self) -> usize {
        match self {
            Self::Model => 0,
            Self::Effort => 1,
            Self::Mode => 2,
        }
    }

    pub fn get(self, s: &LaunchSettings) -> Option<String> {
        match self {
            Self::Model => s.model.clone(),
            Self::Effort => s.effort.clone(),
            Self::Mode => s.mode.clone(),
        }
    }

    pub fn set(self, s: &mut LaunchSettings, value: Option<String>) {
        match self {
            Self::Model => s.model = value,
            Self::Effort => s.effort = value,
            Self::Mode => s.mode = value,
        }
    }
}

/// Runs the processes the engine starts, until the daemon stops (the processes end with
/// it: their groups get SIGTERM at once, then SIGKILL). `sessions_dir`: Claude Code's session
/// records (`<config>/sessions`), checked right before each start.
pub async fn run(
    engine: SharedEngine,
    mut rx: mpsc::UnboundedReceiver<OwnedAction>,
    spawner: Arc<dyn Spawner>,
    connector: Arc<dyn codex::Connector>,
    release_after: Duration,
    sessions_dir: Option<PathBuf>,
    mut sides: mpsc::UnboundedReceiver<side::ToProcess>,
) {
    struct Running {
        run: u64,
        tx: mpsc::UnboundedSender<ToDriver>,
    }
    let mut running: HashMap<String, Running> = HashMap::new();
    // A process to start once the one before it (closing) has exited.
    let mut next: HashMap<String, Spawn> = HashMap::new();
    // A process let go of before it started (its start was waiting in `next`): its end is
    // reported once the one before it has exited, as if it had run.
    let mut dropped: HashMap<String, u64> = HashMap::new();
    // Side questions for a process still to start, and the last run there was a start for.
    let mut early: Vec<side::ToProcess> = Vec::new();
    let mut last_run = 0u64;
    let (done_tx, mut done_rx) = mpsc::unbounded_channel::<(String, u64)>();
    let mut tasks = tokio::task::JoinSet::new();
    let start = |spec: Spawn,
                 running: &mut HashMap<String, Running>,
                 tasks: &mut tokio::task::JoinSet<()>| {
        let (tx, drx) = mpsc::unbounded_channel();
        running.insert(spec.sid.clone(), Running { run: spec.run, tx });
        let (engine, spawner, done) = (engine.clone(), spawner.clone(), done_tx.clone());
        let connector = connector.clone();
        let dir = sessions_dir.clone();
        tasks.spawn(async move {
            let (sid, run) = (spec.sid.clone(), spec.run);
            match spec.agent {
                Agent::Claude => drive(engine, spawner, spec, drx, release_after, dir).await,
                Agent::Codex => codex::drive(engine, connector, spec, drx, release_after).await,
            }
            let _ = done.send((sid, run));
        });
    };
    loop {
        tokio::select! {
            a = rx.recv() => {
                let Some(a) = a else { break };
                match a {
                    OwnedAction::Open(spec) => {
                        last_run = last_run.max(spec.run);
                        dropped.remove(&spec.sid);
                        if running.contains_key(&spec.sid) {
                            next.insert(spec.sid.clone(), spec);
                        } else {
                            start(spec, &mut running, &mut tasks);
                        }
                    }
                    OwnedAction::Close { sid, run, interrupt } => {
                        if next.get(&sid).is_some_and(|s| s.run <= run)
                            && let Some(spec) = next.remove(&sid)
                        {
                            dropped.insert(sid.clone(), spec.run);
                        }
                        // By the run: a new Codex thread's run started under its launch's key.
                        if let Some(r) = running.values().find(|r| r.run == run) {
                            let _ = r.tx.send(ToDriver::Close { interrupt });
                        }
                    }
                    OwnedAction::End { sid, run } => {
                        if let Some(r) = running.values().find(|r| r.run == run) {
                            let _ = r.tx.send(ToDriver::End);
                        } else if let Some(n) = next.get_mut(&sid).filter(|n| n.run == run) {
                            // Still to start: it only ends what runs.
                            n.ending = true;
                        }
                    }
                    OwnedAction::Wanted { run } => {
                        if let Some(r) = running.values().find(|r| r.run == run) {
                            let _ = r.tx.send(ToDriver::Wanted);
                        }
                    }
                    OwnedAction::Interrupt { sid, run, turn_gen } => {
                        let _ = sid;
                        if let Some(r) = running.values().find(|r| r.run == run) {
                            let _ = r.tx.send(ToDriver::Interrupt { turn_gen });
                        }
                    }
                    OwnedAction::Settings { sid, run, settings, prev, seq } => {
                        if let Some(r) = running.values().find(|r| r.run == run) {
                            let _ = r.tx.send(ToDriver::Settings { settings, prev, seq });
                        } else if let Some(n) = next.get_mut(&sid).filter(|n| n.run == run) {
                            // For a process still to start: it starts with them, so they are
                            // answered as taken (what it reports is from after them).
                            let mut e = lock(&engine);
                            for s in Setting::ALL {
                                if s.get(&settings) != s.get(&prev) {
                                    e.owned_settings_taken(&sid, run, s, seq, s.get(&settings));
                                }
                            }
                            drop(e);
                            n.settings = settings;
                        }
                    }
                    OwnedAction::Bound { from, to, run } => {
                        if running.get(&from).is_some_and(|r| r.run == run)
                            && let Some(r) = running.remove(&from)
                        {
                            running.insert(to, r);
                        }
                    }
                    OwnedAction::CloseAtMac { launch, sid, conversation, hold, interrupt } => {
                        let (engine, dir) = (engine.clone(), sessions_dir.clone());
                        tasks.spawn(async move {
                            close_at_mac(engine, dir, (launch, sid), conversation, hold, interrupt).await
                        });
                    }
                    OwnedAction::Leftover { launch, pid, start } => {
                        // Before anything later of the driver's: a start waits for it.
                        let gone = end_leftover(&launch, pid, &start).await;
                        lock(&engine).owned_leftover_done(&launch, pid, gone);
                    }
                }
            }
            Some(q) = sides.recv() => early.push(q),
            Some((sid, run)) = done_rx.recv() => {
                // By the run: one bound since it started is under its session's key.
                let sid = running
                    .iter()
                    .find(|(_, r)| r.run == run)
                    .map(|(k, _)| k.clone())
                    .unwrap_or(sid);
                if running.get(&sid).is_some_and(|r| r.run == run) {
                    running.remove(&sid);
                }
                if let Some(gone) = dropped.remove(&sid) {
                    lock(&engine).owned_exited(&sid, gone, None);
                }
                if let Some(spec) = next.remove(&sid) {
                    start(spec, &mut running, &mut tasks);
                }
            }
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
        }
        // A side question goes to its process once that runs. One whose process is gone is
        // dropped, which tells who asked.
        for q in std::mem::take(&mut early) {
            if let Some(r) = running.values().find(|r| r.run == q.run) {
                let _ = r.tx.send(ToDriver::Side(q));
            } else if q.run > last_run || next.values().any(|s| s.run == q.run) {
                early.push(q);
            }
        }
    }
    // The daemon stops: every process group ends, at once (whoever stops the daemon may not
    // wait long).
    for r in running.values() {
        let _ = r.tx.send(ToDriver::Shutdown);
    }
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        while tasks.join_next().await.is_some() {}
    })
    .await;
    tasks.abort_all();
}

/// Closes the terminal at the Mac that has session `sid`'s conversation, for the device that
/// asked for it. What was said there and not shown yet comes first, before anything queued
/// meanwhile starts the daemon's process.
async fn close_at_mac(
    engine: SharedEngine,
    dir: Option<PathBuf>,
    (launch, sid): (String, String),
    conversation: String,
    hold: String,
    interrupt: bool,
) {
    let Some(dir) = dir else { return };
    let pids = engine.clone();
    let ours = move || lock(&pids).owned_pids();
    let (asked, lid) = (engine.clone(), launch.clone());
    let stands = move || lock(&asked).take_over_stands(&lid);
    let how = mac::close_terminal(dir, conversation, hold.clone(), interrupt, ours, stands).await;
    if matches!(how, mac::Closing::Closed | mac::Closing::Free) {
        crate::control::drain_mac_tail(&engine, &sid).await;
    }
    lock(&engine).owned_closed_at_mac(&launch, &hold, how);
}

/// What is left of a process of a daemon that was killed (`pid`, started at `start`), as
/// looked up right now. Only the process itself counts: it alone writes the conversation.
/// What it started that outlived it (a tool) is left alone, as after any crash.
#[derive(Debug, PartialEq)]
enum Left {
    /// The process itself.
    Process,
    /// No process has the pid with that start time.
    Gone,
    /// It can't be told.
    Unknown,
}

fn left_of(pid: u32, start: &str) -> Left {
    match crate::launch::proc_lookup(pid) {
        crate::launch::Lookup::Found { start: s } if s == start => Left::Process,
        crate::launch::Lookup::Found { .. } | crate::launch::Lookup::Gone => Left::Gone,
        crate::launch::Lookup::Unknown => Left::Unknown,
    }
}

/// Signals leftover `pid` alone, never a group: it isn't the daemon's child, so whose a
/// group with its id is can't be told. Looked up right before: nothing when it is gone or
/// can't be told. What remains is the time between the look and the signal, in which the
/// process may end and its pid be given to another: macOS has no handle that names one
/// process for good.
fn signal_left(pid: u32, start: &str, sig: libc::c_int) -> Left {
    let left = left_of(pid, start);
    if left == Left::Process
        && let Ok(p) = libc::pid_t::try_from(pid)
    {
        unsafe { libc::kill(p, sig) };
    }
    left
}

/// Ends process `pid` of a daemon that was killed if it is still that process (started at
/// `start`): looked up again right before each signal. Returns whether it is gone; one that
/// can't be told, or that is still there after `SIGKILL`, isn't.
async fn end_leftover(launch: &str, pid: u32, start: &str) -> bool {
    match left_of(pid, start) {
        Left::Gone => return true,
        Left::Unknown => {
            tracing::warn!(
                launch,
                pid,
                "a Claude Code process from before the restart can't be looked up; left alone"
            );
            return false;
        }
        Left::Process => {}
    }
    tracing::warn!(
        launch,
        pid,
        "a Claude Code process outlived the daemon; ending it"
    );
    for (sig, wait) in [
        (libc::SIGTERM, TERM_GRACE),
        (libc::SIGKILL, LEFTOVER_KILL_WAIT),
    ] {
        match signal_left(pid, start, sig) {
            Left::Gone => return true,
            Left::Unknown => return false,
            Left::Process => {}
        }
        let end = Instant::now() + wait;
        while Instant::now() < end {
            tokio::time::sleep(Duration::from_millis(50)).await;
            match left_of(pid, start) {
                Left::Gone => return true,
                Left::Unknown => return false,
                Left::Process => {}
            }
        }
    }
    tracing::warn!(
        launch,
        pid,
        "a Claude Code process from before the restart didn't end"
    );
    false
}

/// How long a leftover has to go after `SIGKILL`.
const LEFTOVER_KILL_WAIT: Duration = Duration::from_secs(2);

/// What a driver task hears from its helpers.
enum Inner {
    /// The `Stop` waiter's signal.
    Wake(u64),
    Released(u64),
    /// A device's decision on approval `key` (`None`: closed without one).
    Decided {
        request: String,
        key: u64,
        outcome: Option<PermOutcome>,
    },
    /// Nobody waits for the answer to this side question any more.
    SideGivenUp(u64),
    /// The process's input can't be written any more.
    InputClosed,
    /// A line was written to the process's input, or wasn't (and won't be).
    Written(Written),
    Unwritten(Written),
}

/// A `can_use_tool` request shown on devices.
struct Asking {
    key: u64,
    tool: String,
    input: Value,
}

/// A process being let go of: its input is closed, and its group is ended after this.
const CLOSE_GRACE: Duration = Duration::from_secs(10);
/// How long the input's writer has to finish once the process is gone.
const WRITER_WAIT: Duration = Duration::from_secs(1);
/// Between SIGTERM to a process group and SIGKILL.
const TERM_GRACE: Duration = Duration::from_secs(1);
/// How long a process has to answer `initialize`.
const INIT_WAIT: Duration = Duration::from_secs(30);
/// How long a settings change waits for its answer.
const SETTINGS_WAIT: Duration = Duration::from_secs(30);
/// The longest line of output taken: a longer one is skipped.
const LINE_MAX: usize = 64 * 1024 * 1024;
/// The callback id of the daemon's `PreToolUse` hook, registered with `initialize`.
const PRE_TOOL_HOOK: &str = "denrei_pre_tool_use";
/// The callback id of its `Stop` hook, which says what is scheduled in the process.
const STOP_HOOK: &str = "denrei_stop";
/// How long the process has to say what is under way in it (`Driver::ask_work`).
const ASK_WAIT: Duration = Duration::from_secs(10);
/// How many times in a row it may leave that unsaid before it is let go of all the same,
/// with nothing it listed before still to come (`still_due`).
const MAX_UNSAID: u32 = 3;
/// How long after its start a process is sure to know all of its conversation, when what was
/// written since can't be told.
const KNOWS_FOR: Duration = Duration::from_secs(10);
/// How long an idle process that said nothing is under way is still listened to before it is
/// let go of: what it began meanwhile keeps it.
const LEAVE_WAIT: Duration = Duration::from_millis(100);
/// How long after its time a schedule still counts as to come, when the process doesn't say:
/// Claude Code starts one up to half a minute late, and later still when the Mac slept.
const SCHEDULE_GRACE_MS: i64 = 5 * 60 * 1000;
/// How long a schedule that comes again and again counts, at least, once it was last listed.
const RECURRING_MS: i64 = 24 * 60 * 60 * 1000;

/// A tool use whose result is to come.
struct Call {
    name: String,
    input: Value,
    /// The subagent it is of.
    agent: Option<String>,
}

/// Something Claude Code left running in the background, which goes with its process.
#[derive(Debug, Clone, PartialEq)]
struct Task {
    id: String,
    /// `shell` or `subagent`.
    kind: &'static str,
    description: String,
    agent_type: Option<String>,
    /// When it started (ms since the epoch).
    started_at: Option<i64>,
}

/// A prompt scheduled in the process (`CronCreate`, `ScheduleWakeup`, `/loop`): only a
/// running process starts its turn.
#[derive(Debug, Clone, PartialEq)]
struct Schedule {
    id: String,
    prompt: String,
    /// It comes once; otherwise again and again.
    once: bool,
    /// A wakeup the agent set itself (`ScheduleWakeup`): cancelled with the others by a
    /// request, where another is cancelled by the agent alone (`CronDelete`).
    wakeup: bool,
    /// When it comes next (ms since the epoch), if Claude Code says.
    next_at: Option<i64>,
}

impl Schedule {
    /// All of a `session_crons` list, Claude Code's own of what is still to come.
    fn all(list: &[Value]) -> Vec<Self> {
        let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        list.iter()
            .filter_map(|v| {
                Some(Self {
                    id: s(v, "id")?,
                    prompt: s(v, "prompt").unwrap_or_default(),
                    once: v.get("recurring").and_then(Value::as_bool) == Some(false),
                    wakeup: v.get("loop").and_then(Value::as_bool) == Some(true),
                    // With a fraction.
                    next_at: v
                        .get("next_fire_at")
                        .and_then(Value::as_f64)
                        .map(|t| t as i64),
                })
            })
            .collect()
    }
}

/// Whether one of `schedules`, last listed at `listed_at`, may still be to come at `now` (ms
/// since the epoch), as far as that list tells: until a while after its next time, and one
/// that comes again and again (or whose time isn't known) for a day after the list too. A
/// newer list, which every turn that ends as it should brings, moves both; without one, each
/// is given up some day.
fn still_due(schedules: &[Schedule], listed_at: i64, now: i64) -> bool {
    schedules.iter().any(|s| {
        s.next_at.is_some_and(|at| now < at + SCHEDULE_GRACE_MS)
            || (!(s.once && s.next_at.is_some()) && now < listed_at + RECURRING_MS)
    })
}

struct Driver {
    engine: SharedEngine,
    sid: String,
    conversation: String,
    run: u64,
    /// The process's input, written by a task of its own (`write_input`); dropped to close it.
    input: Option<mpsc::UnboundedSender<(String, Option<Written>)>>,
    inner_tx: mpsc::UnboundedSender<Inner>,
    /// The process group the process leads.
    group: Option<Arc<Group>>,
    pid: Option<u32>,
    allow_unsafe: bool,
    /// The request of its start that is to be answered: nothing is given to the process
    /// before the last one is.
    init_request: Option<String>,
    starting: Starting,
    /// No mode was chosen for it: it gets the terminal's.
    mode_open: bool,
    /// ...since this change of the settings, made while it starts.
    open_seq: Option<u64>,
    /// It was given a mode, with its start or since: it isn't known to be in `manual`.
    mode_given: bool,
    /// The mode Claude Code starts in at a terminal, once it said.
    terminal_mode: &'static str,
    /// The request that asks which model it runs with, set back to its default.
    model_asked: Option<Asked>,
    /// ...and what it was started with, asked as it starts.
    start_asked: Option<Asked>,
    init_by: Option<Instant>,
    /// Claude Code's permission mode, as it last said.
    mode: Option<String>,
    cwd: String,
    /// A turn runs at Claude Code (from an instruction written, or its own `system/init`,
    /// to its `result`).
    turn: bool,
    waiter: Option<u64>,
    /// `can_use_tool` requests on devices, by request id.
    asking: HashMap<String, Asking>,
    /// Decisions being written to the process, by request id: their approval's key.
    answering: HashMap<String, u64>,
    /// Instructions being written to the process.
    writing: Vec<String>,
    /// Claude Code's session records, looked at right before each instruction is written.
    sessions_dir: Option<PathBuf>,
    /// How much of the conversation's transcript the process knows: all of it as it started,
    /// and what it wrote itself since.
    known: Knows,
    /// The Mac went on with the conversation since: the process doesn't know of that, so it
    /// takes no more instructions.
    stale: bool,
    /// Devices were told that the conversation split beside it.
    told_split: bool,
    /// What the engine said of each tool use as it started (`PreToolUse`): an allow or a
    /// denial that its `can_use_tool` gets without asking.
    pre: HashMap<String, Value>,
    /// Tool uses seen whose result is to come, by id.
    tools: HashMap<String, Call>,
    /// The background tasks running, as Claude Code last listed them
    /// (`background_tasks_changed`).
    background: Vec<Task>,
    /// Background subagents that Claude Code starts again once a command of theirs ends.
    waiting: Vec<Task>,
    /// How many background tasks run elsewhere, and don't need the process.
    elsewhere: u64,
    /// The prompts and commands Claude Code has started to run (`command_lifecycle`), by
    /// their ids: one of its own, such as a schedule's, starts before its turn says so
    /// (`init`).
    commands: HashSet<String>,
    /// The prompts scheduled, as Claude Code last listed them (`Stop`, `initialize`): what
    /// devices are shown. Whether one is still to come is asked right before the process
    /// would go (`ask_work`).
    schedules: Vec<Schedule>,
    /// When it listed them (ms since the epoch).
    listed_at: i64,
    /// The request that asks what is under way in the idle process, and until when its
    /// answer is waited for.
    asked: Option<(String, Instant)>,
    /// How many of these in a row weren't answered.
    unsaid: u32,
    /// When the process is let go of, having nothing under way, unless it is busy by then.
    leave_at: Option<Instant>,
    /// Subagents' tool uses (by the tool use that started each).
    subagents: HashMap<String, String>,
    /// Control requests of the daemon's that change a setting, by id: which, to what, and
    /// until when its answer is waited for.
    pending: HashMap<String, (Setting, Option<String>, Instant, u64)>,
    /// Interrupts sent for a stop, by request id: the turn each was for.
    interrupts: HashMap<String, i64>,
    /// The side questions it was given.
    sides: side::Questions,
    /// The settings the process runs with: those it started with, and the changes it took.
    running: LaunchSettings,
    next_request: u64,
    idle_since: Option<Instant>,
    spawned: Instant,
    first_init: bool,
    closing: bool,
    /// Why the driver ended the process, when it did for a fault (an unsafe mode, an old
    /// Claude Code): reported as its end.
    failure: Option<Text>,
    tasks: tasks::Tasks,
}

/// Whether the directory a process is to run in is still the one it was: a real directory,
/// where its path leads (not a link put in its place since).
fn dir_unchanged(cwd: &str) -> Result<(), Text> {
    match std::fs::canonicalize(cwd) {
        Ok(real) if real == std::path::Path::new(cwd) && real.is_dir() => Ok(()),
        _ => Err(Text::dir_changed(cwd)),
    }
}

async fn drive(
    engine: SharedEngine,
    spawner: Arc<dyn Spawner>,
    spec: Spawn,
    mut rx: mpsc::UnboundedReceiver<ToDriver>,
    release_after: Duration,
    sessions_dir: Option<PathBuf>,
) {
    // Checked before the start: where it runs.
    if let Err(why) = dir_unchanged(&spec.cwd) {
        tracing::warn!(sid = %spec.sid, %why, "not starting Claude Code");
        lock(&engine).owned_exited(&spec.sid, spec.run, Some(why));
        return;
    }
    // What was written while the daemon didn't run the conversation (at the Mac) comes
    // first, before anything of this process.
    if spec.resume {
        catch_up(&engine, &spec.sid, spec.run, None).await;
    }
    // Checked after the catch-up, right before the start: still this run's to start (not let
    // go of, handed to a terminal or replaced meanwhile), and no other process has the
    // conversation open (what the engine last saw may be up to a look of the watcher old,
    // and the watcher doesn't tell a process still to start from a terminal's).
    if !lock(&engine).owned_start_due(&spec.sid, spec.run) {
        tracing::info!(sid = %spec.sid, run = spec.run, "no longer to start; not starting it");
        lock(&engine).owned_exited(&spec.sid, spec.run, None);
        return;
    }
    // What it knows of the conversation: all that is written by now.
    // What was caught up, or else all of it: what the Mac writes from here on is looked for.
    let (path, caught_up) = {
        let e = lock(&engine);
        (
            e.owned_transcript(&spec.sid, spec.run),
            e.owned_caught_up(&spec.sid, spec.run),
        )
    };
    let known = caught_up.map_or_else(|| Knows::all_of(path.as_deref()), Knows::up_to);
    // Or what the process before this one knew, if nobody else said anything since. What
    // somebody did may have split the conversation.
    let knew = look_back(&engine, &spec.sid, true).await;
    let known = knew.clone().unwrap_or(known);
    if let Some(dir) = &sessions_dir {
        // What can't be read may be a record of the Mac's: looked at again a few times, then
        // not started.
        let mut seen = Seen::Unreadable;
        for _ in 0..RECORD_TRIES {
            let ours = lock(&engine).owned_pids();
            seen = held_elsewhere(dir, &spec.conversation, &ours);
            if seen != Seen::Unreadable {
                break;
            }
            tokio::time::sleep(RECORD_RETRY).await;
        }
        match seen {
            Seen::Free => {}
            Seen::Held(hold) => {
                tracing::info!(sid = %spec.sid, ?hold, "the conversation is open elsewhere; not starting it");
                if let Some(knew) = knew {
                    lock(&engine).owned_knew(&spec.sid, spec.run, knew);
                }
                lock(&engine).owned_open_elsewhere(&spec.sid, spec.run, hold);
                return;
            }
            Seen::Unreadable => {
                tracing::warn!(sid = %spec.sid, "Claude Code's session records can't be read; not starting it");
                lock(&engine).owned_exited(&spec.sid, spec.run, Some(Text::records_unreadable()));
                return;
            }
        }
    }
    // The directory last, right before the start: another checkout put at its path since the
    // conversation last ran isn't the one it was about, and its settings and hooks aren't
    // those the user knew.
    let Some(dir) = DirMark::still(&spec.cwd, spec.dir.as_ref()) else {
        let why = Text::dir_changed(&spec.cwd);
        tracing::warn!(sid = %spec.sid, %why, "not starting Claude Code");
        lock(&engine).owned_exited(&spec.sid, spec.run, Some(why));
        return;
    };
    let spawned = Instant::now();
    let proc = match spawner.spawn(&spec) {
        Ok(p) => p,
        Err(why) => {
            tracing::warn!(sid = %spec.sid, %why, "Claude Code didn't start");
            lock(&engine).owned_exited(&spec.sid, spec.run, Some(why));
            return;
        }
    };
    tracing::info!(sid = %spec.sid, run = spec.run, pid = ?proc.pid, resume = spec.resume, "Claude Code started");
    let Proc {
        stdin,
        stdout,
        pid,
        start,
        group,
        mut exit,
    } = proc;
    {
        let mut e = lock(&engine);
        e.owned_spawned(&spec.sid, spec.run, pid, start);
        // A new worktree is known once Claude Code runs in it (`Driver::init`).
        if !spec.worktree {
            e.owned_runs_in(&spec.sid, spec.run, dir);
        }
    }
    let (inner_tx, mut inner_rx) = mpsc::unbounded_channel();
    // Written apart, so that reading its output never waits on its input.
    let (input_tx, input_rx) = mpsc::unbounded_channel();
    let writer = tokio::spawn(write_input(stdin, input_rx, inner_tx.clone()));
    let mut d = Driver {
        engine: engine.clone(),
        sid: spec.sid.clone(),
        conversation: spec.conversation.clone(),
        run: spec.run,
        input: Some(input_tx),
        inner_tx,
        group,
        pid,
        allow_unsafe: spec.allow_unsafe,
        init_request: None,
        starting: Starting::Initialize,
        mode_open: spec.settings.mode.is_none(),
        open_seq: None,
        mode_given: spec.settings.mode.is_some(),
        terminal_mode: "manual",
        model_asked: None,
        start_asked: None,
        init_by: Some(Instant::now() + INIT_WAIT),
        mode: spec.settings.mode.clone(),
        cwd: spec.cwd.clone(),
        turn: false,
        waiter: None,
        asking: HashMap::new(),
        answering: HashMap::new(),
        writing: Vec::new(),
        sessions_dir,
        known,
        stale: false,
        told_split: false,
        pre: HashMap::new(),
        tools: HashMap::new(),
        background: Vec::new(),
        waiting: Vec::new(),
        elsewhere: 0,
        commands: HashSet::new(),
        schedules: Vec::new(),
        listed_at: 0,
        asked: None,
        unsaid: 0,
        leave_at: None,
        subagents: HashMap::new(),
        pending: HashMap::new(),
        interrupts: HashMap::new(),
        sides: side::Questions::default(),
        running: spec.settings.clone(),
        next_request: 0,
        idle_since: Some(Instant::now()),
        spawned,
        first_init: true,
        closing: false,
        failure: None,
        tasks: tasks::Tasks::default(),
    };
    let (door, mut asks) = mpsc::unbounded_channel();
    lock(&engine).tasks_door(&spec.sid, spec.run, door);
    d.initialize().await;
    let mut lines = Lines::new(stdout);
    let mut out_open = true;
    let mut rx_open = true;
    let mut kill_at: Option<Instant> = None;
    let mut termed = false;
    let why = loop {
        while d.wakeups_due()
            && out_open
            && let Ok(line) = tokio::time::timeout(Duration::ZERO, lines.next_line()).await
        {
            match line {
                Some(line) => d.line(&line).await,
                None => out_open = false,
            }
        }
        d.cancel_wakeups().await;
        if d.busy() || d.idle_since.is_some() {
            // Something began since it was to go, also when that is over already.
            d.leave_at = None;
        }
        let idle_at = d
            .idle_since
            .filter(|_| {
                !d.busy()
                    && !d.closing
                    && d.init_request.is_none()
                    && d.asked.is_none()
                    && d.leave_at.is_none()
            })
            .map(|t| t + release_after);
        let asked_at = d.asked.as_ref().map(|(_, at)| *at);
        let leave_at = d.leave_at;
        let settings_at = d.pending.values().map(|(_, _, at, _)| *at).min();
        let init_at = d.init_by.filter(|_| d.init_request.is_some());
        tokio::select! {
            why = &mut exit => break why.unwrap_or(None),
            line = lines.next_line(), if out_open => match line {
                Some(line) => d.line(&line).await,
                None => out_open = false,
            },
            Some(m) = inner_rx.recv() => d.inner(m).await,
            Some(ask) = asks.recv() => d.task_ask(ask).await,
            m = rx.recv(), if rx_open => match m {
                Some(ToDriver::Close { interrupt }) => {
                    if interrupt && d.turn {
                        d.control(json!({"subtype": "interrupt"}), None).await;
                    }
                    // Let go of for a turn at the Mac, by a process there that may not know of the
                    // turns here: told now.
                    d.look(false).await;
                    d.close();
                    kill_at.get_or_insert(Instant::now() + CLOSE_GRACE);
                }
                Some(ToDriver::Interrupt { turn_gen }) => d.interrupt(turn_gen).await,
                // Codex's: a Claude Code process is let go of.
                Some(ToDriver::End | ToDriver::Wanted) => {}
                Some(ToDriver::Side(q)) => d.side(q).await,
                Some(ToDriver::Settings { settings, prev, seq }) => {
                    d.settings(&settings, &prev, seq).await
                }
                Some(ToDriver::Shutdown) | None => {
                    // The daemon stops: its group ends now.
                    rx_open = false;
                    d.closing = true;
                    d.input = None;
                    if let Some(g) = &d.group {
                        g.signal(libc::SIGTERM);
                    }
                    termed = true;
                    kill_at = Some(Instant::now() + TERM_GRACE);
                }
            },
            () = sleep_until(idle_at), if idle_at.is_some() => {
                // Let go of once it says that nothing is under way in it.
                d.idle_since = None;
                d.ask_work().await;
            }
            () = sleep_until(asked_at), if asked_at.is_some() => {
                d.asked = None;
                d.said(None);
            }
            () = sleep_until(leave_at), if leave_at.is_some() => {
                // What it wrote by now counts: a turn of its own, or a task, it has begun.
                while !d.busy()
                    && out_open
                    && let Ok(line) = tokio::time::timeout(Duration::ZERO, lines.next_line()).await
                {
                    match line {
                        Some(line) => d.line(&line).await,
                        None => out_open = false,
                    }
                }
                d.leave_at = None;
                if d.leave() {
                    kill_at.get_or_insert(Instant::now() + CLOSE_GRACE);
                }
            }
            () = sleep_until(settings_at), if settings_at.is_some() => d.settings_timed_out().await,
            () = sleep_until(init_at), if init_at.is_some() => {
                d.fail(Text::claude_not_started(&Text::no_answer()));
            }
            () = sleep_until(kill_at), if kill_at.is_some() => {
                tracing::warn!(sid = %d.sid, "Claude Code didn't exit; ending it");
                if let Some(g) = &d.group {
                    g.signal(if termed { libc::SIGKILL } else { libc::SIGTERM });
                }
                kill_at = (!termed).then(|| Instant::now() + TERM_GRACE);
                termed = true;
            }
        }
    };
    // What is left of its group (a tool it started) ended with it, before it was reaped
    // (`Group::end`). What was still being written to it is told as written or not.
    d.input = None;
    let _ = tokio::time::timeout(WRITER_WAIT, writer).await;
    while let Ok(m) = inner_rx.try_recv() {
        if let Inner::Written(_) | Inner::Unwritten(_) = m {
            d.inner(m).await;
        }
    }
    d.unwritten_left();
    // Its last words may be written only as it goes. What the Mac says from now on is compared
    // with them as it comes (`look_back`).
    d.look(false).await;
    if !d.stale {
        lock(&engine).owned_knew(&d.sid, d.run, d.known.clone());
    }
    // Requests it can no longer take answers for close with it.
    let why = match d.failure.take() {
        Some(f) => Some(f),
        None if d.closing => None,
        None => why.or_else(|| Some(Text::plain("it exited"))),
    };
    lock(&engine).owned_exited(&d.sid, d.run, why);
    tracing::info!(sid = %d.sid, run = d.run, "Claude Code ended");
}

/// Looks whether what was written to session `sid`'s transcript since the daemon's last process
/// of it knew all of it follows what that process said: answers given on both sides at once are
/// told (`Engine::owned_looked_back`). Returns what the next process (`starts`) knows more than
/// the transcript's length, if nobody else said anything.
pub(crate) async fn look_back(engine: &SharedEngine, sid: &str, starts: bool) -> Option<Knows> {
    let (path, knew) = lock(engine).owned_look_back(sid, starts)?;
    let read = tokio::task::spawn_blocking(move || knew.since(&path));
    let since = tokio::time::timeout(CATCH_UP_WAIT, read)
        .await
        .ok()?
        .ok()??;
    let known = (!since.mac).then(|| since.known.clone());
    lock(engine).owned_looked_back(sid, since, starts);
    known
}

/// Writes the lines it is given to a process's input, until they end (the input then
/// closes) or the input can't be written. Each line whose arrival matters is reported as
/// written, or as not (the line that failed, and every one after it).
async fn write_input(
    mut stdin: Pin<Box<dyn AsyncWrite + Send + Sync>>,
    mut rx: mpsc::UnboundedReceiver<(String, Option<Written>)>,
    tx: mpsc::UnboundedSender<Inner>,
) {
    while let Some((line, what)) = rx.recv().await {
        if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
            let _ = tx.send(Inner::InputClosed);
            if let Some(w) = what {
                let _ = tx.send(Inner::Unwritten(w));
            }
            rx.close();
            while let Some((_, what)) = rx.recv().await {
                if let Some(w) = what {
                    let _ = tx.send(Inner::Unwritten(w));
                }
            }
            return;
        }
        if let Some(w) = what {
            let _ = tx.send(Inner::Written(w));
        }
    }
    let _ = stdin.shutdown().await;
}

/// A line written to the process whose arrival the engine records.
#[derive(Debug)]
enum Written {
    /// Instruction `command_id`.
    Instruction(String),
    /// A device's decision on approval `key`, the answer to `request`.
    Decision { request: String, key: u64 },
}

/// Lines of a process's output: at most `LINE_MAX` bytes each (a longer one is skipped),
/// read as UTF-8 with what isn't replaced. Its reads can be cancelled without losing a line.
struct Lines {
    r: BufReader<Pin<Box<dyn AsyncRead + Send + Sync>>>,
    buf: Vec<u8>,
    skipping: bool,
    done: bool,
}

impl Lines {
    fn new(r: Pin<Box<dyn AsyncRead + Send + Sync>>) -> Self {
        Self {
            r: BufReader::new(r),
            buf: Vec::new(),
            skipping: false,
            done: false,
        }
    }

    async fn next_line(&mut self) -> Option<String> {
        loop {
            if self.done {
                return None;
            }
            let chunk = match self.r.fill_buf().await {
                Ok(c) => c,
                Err(_) => {
                    self.done = true;
                    return None;
                }
            };
            if chunk.is_empty() {
                self.done = true;
                if self.buf.is_empty() || self.skipping {
                    return None;
                }
                return Some(String::from_utf8_lossy(&std::mem::take(&mut self.buf)).into_owned());
            }
            let (part, end) = match chunk.iter().position(|b| *b == b'\n') {
                Some(i) => (&chunk[..i], Some(i + 1)),
                None => (chunk, None),
            };
            if !self.skipping {
                if self.buf.len() + part.len() > LINE_MAX {
                    tracing::warn!("a line of Claude Code's output is too long; skipped");
                    self.skipping = true;
                    self.buf.clear();
                } else {
                    self.buf.extend_from_slice(part);
                }
            }
            let used = end.unwrap_or(chunk.len());
            self.r.consume(used);
            if end.is_some() {
                let skipped = std::mem::take(&mut self.skipping);
                let line = std::mem::take(&mut self.buf);
                if !skipped {
                    return Some(String::from_utf8_lossy(&line).into_owned());
                }
            }
        }
    }
}

async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at.into()).await,
        None => std::future::pending().await,
    }
}

impl Driver {
    /// Something keeps the process from being idle.
    fn busy(&self) -> bool {
        self.turn
            || !self.commands.is_empty()
            || !self.asking.is_empty()
            || !self.background.is_empty()
            || !self.waiting.is_empty()
            || !self.sides.is_empty()
    }

    /// Asks side question `q`, once the process has answered `initialize`.
    async fn side(&mut self, q: side::ToProcess) {
        if self.closing {
            return;
        }
        // Answered from what the process knows, as an instruction would be. Between turns it is
        // looked whether that is all there is: with something said at the Mac since, or with
        // the conversation held there, a fork answers, which reads it all (`q` goes with this),
        // and an idle process makes way as it does for an instruction.
        if !self.turn {
            let hold = self.look(true).await;
            if hold.is_some() || self.stale {
                if !self.busy() {
                    lock(&self.engine).owned_replace(&self.sid, self.run, hold);
                }
                return;
            }
        }
        let (n, given_up) = self.sides.take(q);
        let tx = self.inner_tx.clone();
        tokio::spawn(async move {
            let _ = given_up.await;
            let _ = tx.send(Inner::SideGivenUp(n));
        });
        self.idle_since = None;
        self.ask_sides().await;
    }

    async fn ask_sides(&mut self) {
        if self.init_request.is_some() {
            return;
        }
        for (asked, request) in self.sides.due() {
            let id = self.control(request, None).await;
            self.sides.sent(id, asked);
        }
    }

    /// A side question is over: the process may be idle now.
    fn side_over(&mut self) {
        if !self.busy() {
            self.idle_since.get_or_insert_with(Instant::now);
        }
    }

    /// Asks the idle process what is under way in it that only it knows of: what is scheduled
    /// (a resumed conversation's schedules too, and those of a turn that ended without a
    /// `Stop`), and what its end would cut short. `initialize` may be sent again at any time,
    /// and says it in its answer (`work_in_flight`).
    async fn ask_work(&mut self) {
        let id = self.control(initialize_request(), None).await;
        self.asked = Some((id, Instant::now() + ASK_WAIT));
    }

    /// What the process said is under way in it (`None`: nothing it was asked for): it is let
    /// go of if nothing is (`leave`), and asked again after another idle `release_after`
    /// otherwise. One that says nothing `MAX_UNSAID` times in a row goes all the same, once
    /// nothing it listed before is to come.
    fn said(&mut self, answer: Option<&Value>) {
        let work = answer.and_then(|a| a.get("work_in_flight"));
        let count = |k: &str| work.and_then(|w| w.get(k)).and_then(Value::as_u64);
        let free = match (count("background_tasks"), count("session_crons")) {
            (Some(tasks), Some(crons)) => {
                self.unsaid = 0;
                let busy = work.and_then(|w| w.get("busy")).and_then(Value::as_bool);
                tasks <= self.elsewhere && crons == 0 && busy != Some(true)
            }
            _ => {
                self.unsaid += 1;
                tracing::info!(sid = %self.sid, times = self.unsaid, "Claude Code didn't say what is under way in it");
                self.unsaid >= MAX_UNSAID
                    && !still_due(&self.schedules, self.listed_at, crate::util::now_ms())
            }
        };
        self.note_schedules(answer);
        // A turn began meanwhile, say.
        if self.busy() || self.closing {
            return;
        }
        if free {
            self.leave_at = Some(Instant::now() + LEAVE_WAIT);
        } else {
            self.idle_since = Some(Instant::now());
        }
    }

    /// Lets the idle process go, if nothing has begun since it said that nothing was under
    /// way: here, or at the engine (an instruction, say). The engine's part and the end of
    /// the process's input are one step, so that nothing comes in between: until then the
    /// daemon holds the conversation as before, its waiter included. Whether it goes.
    fn leave(&mut self) -> bool {
        // `idle_since`: something began and is over again.
        if self.closing || self.busy() || self.idle_since.is_some() {
            return false;
        }
        let goes = lock(&self.engine).owned_idle(&self.sid, self.run);
        if goes {
            self.close();
        } else {
            self.idle_since = Some(Instant::now());
        }
        goes
    }

    /// Closes the process's input, which ends it.
    fn close(&mut self) {
        self.closing = true;
        for id in self.sides.clear() {
            let msg = json!({"type": "control_cancel_request", "request_id": id});
            self.write_marked(&msg, None);
        }
        self.input = None;
    }

    /// What `answer` to `initialize` says is scheduled, for devices.
    fn note_schedules(&mut self, answer: Option<&Value>) {
        if let Some(list) = answer
            .and_then(|a| a.pointer("/work_in_flight/session_cron_list"))
            .and_then(Value::as_array)
        {
            self.list_schedules(list);
            self.show_background();
        }
    }

    fn list_schedules(&mut self, list: &[Value]) {
        self.schedules = Schedule::all(list);
        self.listed_at = crate::util::now_ms();
    }

    /// What runs besides the turn, as a `Stop` hook's `background_tasks`: what is scheduled
    /// too, which goes on by itself as well.
    fn in_background(&self) -> Value {
        let tasks = self.background.iter().chain(&self.waiting).map(|t| {
            json!({"id": t.id, "type": t.kind, "status": "running",
                "description": t.description, "agent_type": t.agent_type,
                "started_at": t.started_at, "command": self.tasks.commands.get(&t.id)})
        });
        let schedules = self.schedules.iter().map(|s| {
            json!({"id": s.id, "type": denrei_proto::SCHEDULE, "status": "running",
                "description": s.prompt, "next_at": s.next_at, "recurring": !s.once,
                "wakeup": s.wakeup})
        });
        tasks.chain(schedules).collect()
    }

    /// Tells the engine of it as it changes, for devices.
    fn show_background(&self) {
        let list = json!({"background_tasks": self.in_background()});
        lock(&self.engine).owned_background(&self.sid, self.run, &list);
    }

    async fn write(&mut self, msg: &Value) -> bool {
        self.write_marked(msg, None)
    }

    /// Queues `msg` for the process's input, reported back as `what` once it is written (or
    /// isn't). `false`: the input is closed, and nothing will be reported.
    fn write_marked(&mut self, msg: &Value, what: Option<Written>) -> bool {
        let Some(input) = self.input.as_ref() else {
            return false;
        };
        let mut line = msg.to_string();
        line.push('\n');
        input.send((line, what)).is_ok()
    }

    async fn control(
        &mut self,
        request: Value,
        sets: Option<(Setting, Option<String>, u64)>,
    ) -> String {
        self.next_request += 1;
        let id = format!("denrei-{}", self.next_request);
        if let Some((setting, value, seq)) = sets {
            self.pending.insert(
                id.clone(),
                (setting, value, Instant::now() + SETTINGS_WAIT, seq),
            );
        }
        let msg = json!({"type": "control_request", "request_id": id, "request": request});
        self.write(&msg).await;
        id
    }

    /// The first thing the process is given.
    async fn initialize(&mut self) {
        let id = self.control(initialize_request(), None).await;
        self.init_request = Some(id);
    }

    /// The request of the start was answered: the next one, or the process is ready.
    async fn start_answered(&mut self, r: &Value) {
        self.init_request = None;
        let failed = r.get("subtype").and_then(Value::as_str) == Some("error");
        match self.starting {
            Starting::Initialize => self.initialized(r).await,
            Starting::Settings => {
                if let Some(asked) = self.start_asked.take() {
                    self.runs_with(r, asked.after);
                }
                let answer = r.get("response").filter(|_| !failed);
                self.terminal_mode = answer.map_or("manual", terminal_mode);
                if self.mode_open && (self.terminal_mode != "manual" || self.mode_given) {
                    self.give_mode(self.terminal_mode).await;
                    return;
                }
                self.ready().await;
            }
            Starting::Mode(mode) => {
                if !failed {
                    self.mode = Some(claude_mode(Some(mode)).to_owned());
                    self.running.mode = Some(mode.to_owned());
                } else if mode != "manual" {
                    // Not available here (turned off, or not for this model): a terminal
                    // starts in `manual` then.
                    self.terminal_mode = "manual";
                    if self.mode_open && self.mode_given {
                        self.give_mode("manual").await;
                        return;
                    }
                } else {
                    // Still in the one it was given, which nobody chose now.
                    let why = r.get("error").and_then(Value::as_str).unwrap_or("refused");
                    let why = crate::util::truncate_chars(why, 300);
                    self.fail(Text::plain(format!(
                        "Claude Code didn't leave the permission mode it was in ({why})"
                    )));
                    return;
                }
                self.ready().await;
            }
            // Nothing was asked.
            Starting::Chosen => {}
        }
    }

    /// Sets the terminal's mode, before the first instruction.
    async fn give_mode(&mut self, mode: &'static str) {
        let set = json!({"subtype": "set_permission_mode", "mode": claude_mode(Some(mode))});
        self.starting = Starting::Mode(mode);
        self.init_request = Some(self.control(set, None).await);
    }

    /// Whether a change of the model or the effort is still to be answered.
    fn changing_runs(&self) -> bool {
        self.pending
            .values()
            .any(|(s, _, _, _)| *s != Setting::Mode)
    }

    /// A change of a setting was answered, or given up on: a start that waited for the mode a
    /// device chose goes on.
    async fn setting_settled(&mut self) {
        if self.init_request.as_deref() == Some(CHOSEN) {
            self.init_request = None;
            self.ready().await;
        }
    }

    /// Asks what Claude Code is set up with, and runs with.
    async fn ask_settings(&mut self) -> Asked {
        let after = {
            let e = lock(&self.engine);
            let of = |s| e.owned_change(&self.sid, s);
            of(Setting::Model).max(of(Setting::Effort))
        };
        let id = self.control(json!({"subtype": "get_settings"}), None).await;
        Asked { id, after }
    }

    /// `get_settings` was answered: devices are told the model and the effort, before it replies.
    fn runs_with(&self, r: &Value, after: u64) {
        let Some(answer) = r.get("response") else {
            return;
        };
        let runs = crate::launch::defaults::of_claude(answer);
        let mut e = lock(&self.engine);
        // Unless another was set since it was asked, taken or not.
        let stale = [Setting::Model, Setting::Effort].into_iter().any(|s| {
            e.owned_change(&self.sid, s) > after || e.owned_changing(&self.sid, self.run, s, None)
        });
        if !stale {
            // (its mode is the launch's, once it has one)
            e.owned_runs(&self.sid, self.run, LaunchSettings { mode: None, ..runs });
        }
    }

    /// The process is through with its start, and gets what is queued.
    async fn ready(&mut self) {
        let first = {
            let mut e = lock(&self.engine);
            // A mode a device changed, whether the process was asked for it yet or not: no
            // instruction runs before it is taken. Checked with the first one's delivery.
            if e.owned_changing(&self.sid, self.run, Setting::Mode, self.open_seq) {
                self.starting = Starting::Chosen;
                self.init_request = Some(CHOSEN.to_owned());
                return;
            }
            if self.mode_open || self.running.mode.is_none() {
                // (`manual` with one chosen that was refused)
                let mode = match self.mode_open {
                    true => self.terminal_mode,
                    false => "manual",
                };
                self.running.mode = Some(mode.to_owned());
                let seq = self.open_seq.take();
                e.owned_mode_open(&self.sid, self.run, mode, seq);
                self.mode_open = false;
            }
            e.owned_started(&self.sid, self.run, self.pid)
        };
        self.take(first).await;
        self.ask_sides().await;
    }

    /// `initialize` was answered: the process runs a Claude Code denrei knows, in a mode it
    /// allows, and is asked what it is set up with.
    async fn initialized(&mut self, r: &Value) {
        if r.get("subtype").and_then(Value::as_str) == Some("error") {
            let why = r.get("error").and_then(Value::as_str).unwrap_or("refused");
            self.fail(Text::claude_too_old(
                &format!("(initialize: {})", crate::util::truncate_chars(why, 200)),
                CLAUDE_MINIMUM,
            ));
            return;
        }
        let answer = r.get("response").cloned().unwrap_or(Value::Null);
        let version = answer
            .get("claude_code_version")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !version_ok(version) {
            let shown = if version.is_empty() {
                "(unknown)"
            } else {
                version
            };
            self.fail(Text::claude_too_old(shown, CLAUDE_MINIMUM));
            return;
        }
        let mode = answer
            .get("current_permission_mode")
            .and_then(Value::as_str);
        if self.unsafe_mode(mode) {
            return;
        }
        if let Some(m) = mode {
            self.mode = Some(m.to_owned());
        }
        // A resumed conversation's schedules, before its first turn.
        self.note_schedules(Some(&answer));
        self.starting = Starting::Settings;
        let asked = self.ask_settings().await;
        self.init_request = Some(asked.id.clone());
        self.start_asked = Some(asked);
    }

    /// Whether Claude Code says it runs in `bypassPermissions` without the daemon allowing
    /// it: the process is then ended.
    fn unsafe_mode(&mut self, mode: Option<&str>) -> bool {
        if mode == Some(crate::launch::settings::UNSAFE_MODE) && !self.allow_unsafe {
            self.fail(Text::unsafe_start());
            return true;
        }
        false
    }

    /// Ends the process for a fault, reported as its end.
    fn fail(&mut self, why: Text) {
        tracing::warn!(sid = %self.sid, %why, "ending Claude Code");
        if self.failure.is_none() {
            self.failure = Some(why);
        }
        self.init_request = None;
        self.input = None;
        if let Some(g) = &self.group {
            g.signal(libc::SIGKILL);
        }
    }

    /// A stop of turn `turn_gen`: the turn is interrupted, if it is still the one running.
    async fn interrupt(&mut self, turn_gen: i64) {
        if !self.turn || !lock(&self.engine).owned_interrupt_due(&self.sid, turn_gen) {
            return;
        }
        let id = self.control(json!({"subtype": "interrupt"}), None).await;
        self.interrupts.insert(id, turn_gen);
    }

    /// Settings changes whose answer didn't come in time: refused.
    async fn settings_timed_out(&mut self) {
        let now = Instant::now();
        let late: Vec<String> = self
            .pending
            .iter()
            .filter(|(_, (_, _, at, _))| *at <= now)
            .map(|(id, _)| id.clone())
            .collect();
        for id in late {
            if let Some((setting, _, _, seq)) = self.pending.remove(&id) {
                self.setting_refused(setting, seq, Text::no_answer());
            }
        }
        self.setting_settled().await;
    }

    /// Claude Code didn't take change `seq` of a setting: it goes back to the one the
    /// process runs with, unless an earlier change of it is still to be answered (whose
    /// answer says then).
    fn setting_refused(&mut self, setting: Setting, seq: u64, why: Text) {
        let back = (!self.pending.values().any(|(s, _, _, _)| *s == setting))
            .then(|| setting.get(&self.running));
        lock(&self.engine).owned_settings_failed(&self.sid, self.run, setting, seq, back, why);
    }

    /// The base of each hook input made from the stream.
    fn input(&self, event: &str) -> Value {
        let mut v = json!({
            "session_id": self.conversation,
            "hook_event_name": event,
            "cwd": self.cwd,
            // Which run of the process it is: a process being let go of may still report as
            // the next one starts.
            "denrei_run": self.run,
        });
        if let Some(m) = &self.mode {
            v["permission_mode"] = json!(m);
        }
        v
    }

    async fn hook(&self, event: &str, input: Value) -> HookReply {
        run_hook(&self.engine, Agent::Claude, event.to_owned(), input).await
    }

    /// What the process does after a `Stop` (or at its start): wait, or take an
    /// instruction.
    async fn take(&mut self, reply: HookReply) {
        match reply {
            HookReply::StopWait(w) => self.wait_for(w),
            HookReply::Deliver(d) => self.deliver(d).await,
            HookReply::Done(_) | HookReply::PermWait(_) => {}
        }
    }

    /// Waits for the next instruction: `w`'s signals come to the driver.
    fn wait_for(&mut self, w: crate::engine::StopWait) {
        self.waiter = Some(w.waiter);
        let (tx, id, mut rx) = (self.inner_tx.clone(), w.waiter, w.rx);
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Some(WaitSignal::Wake) => {
                        if tx.send(Inner::Wake(id)).is_err() {
                            return;
                        }
                    }
                    Some(WaitSignal::Release) | None => {
                        let _ = tx.send(Inner::Released(id));
                        return;
                    }
                }
            }
        });
    }

    /// Looks at what was written to the conversation's transcript since the process last knew
    /// all of it, and at who has the conversation now, right before an instruction is written
    /// (`who`). What the Mac said beside the process has it `stale`, and is told
    /// (`Engine::owned_beside`).
    async fn look(&mut self, who: bool) -> Option<MacHold> {
        let (path, ours) = {
            let e = lock(&self.engine);
            (e.owned_transcript(&self.sid, self.run), e.owned_pids())
        };
        let dir = self.sessions_dir.clone().filter(|_| who);
        let (conversation, known) = (self.conversation.clone(), self.known.clone());
        let read = tokio::task::spawn_blocking(move || {
            // The records first: a turn that is over in them is in the transcript.
            let seen = dir.map(|d| {
                let mut seen = Seen::Unreadable;
                for _ in 0..RECORD_TRIES {
                    seen = held_elsewhere(&d, &conversation, &ours);
                    if seen != Seen::Unreadable {
                        break;
                    }
                    std::thread::sleep(RECORD_RETRY);
                }
                seen
            });
            let since = path.as_deref().map(|p| {
                (
                    known.since(p),
                    known.clone().moved_to(Knows::all_of(Some(p))),
                )
            });
            (since, seen)
        });
        let (since, seen) = match tokio::time::timeout(CATCH_UP_WAIT, read).await {
            Ok(Ok(r)) => r,
            _ => (Some((None, self.known.clone())), None),
        };
        match since {
            None => {}
            Some((Some(mut since), _)) => {
                self.known = since.known.clone();
                // Told once: it takes nothing more that could split it again.
                since.split &= !self.told_split;
                self.told_split |= since.split;
                if since.mac {
                    self.stale = true;
                    lock(&self.engine).owned_beside(&self.sid, self.run, since);
                }
            }
            // It can't be told what was written: a process started anew knows it all. One that
            // has just started does.
            Some((None, now)) => {
                tracing::warn!(sid = %self.sid, "what was written to the transcript can't be told");
                self.known = now;
                self.stale |= self.spawned.elapsed() > KNOWS_FOR;
            }
        }
        match seen {
            Some(Seen::Held(hold)) => Some(hold),
            _ => None,
        }
    }

    async fn deliver(&mut self, mut d: Delivery) {
        // The watcher's last look may be 2 seconds old, and a turn at the Mac shorter still.
        let hold = self.look(true).await;
        if hold.is_some() || self.stale {
            self.waiter = None;
            lock(&self.engine).owned_replace(&self.sid, self.run, hold);
            return;
        }
        loop {
            self.waiter = None;
            if lock(&self.engine).confirm_delivery(&d) {
                break;
            }
            // Withdrawn between the offer and the claim (a stop): the process waits again,
            // or takes what is queued now, so that no instruction is left without a taker.
            let again = lock(&self.engine).owned_rewait(&self.sid, self.run);
            match again {
                HookReply::Deliver(next) => d = next,
                HookReply::StopWait(w) => return self.wait_for(w),
                HookReply::Done(_) | HookReply::PermWait(_) => return,
            }
        }
        // Claude Code keeps it under this name in the transcript.
        let uuid = uuid::Uuid::new_v4().to_string();
        self.known.wrote(&uuid, false);
        let msg = json!({
            "type": "user",
            "uuid": uuid,
            "message": {"role": "user", "content": d.text},
            "parent_tool_use_id": null,
        });
        if !self.write_marked(&msg, Some(Written::Instruction(d.command_id.clone()))) {
            lock(&self.engine).delivery_unknown(&d);
            return;
        }
        self.writing.push(d.command_id.clone());
        self.turn = true;
        self.idle_since = None;
    }

    async fn inner(&mut self, m: Inner) {
        match m {
            Inner::Wake(id) if self.waiter == Some(id) => {
                let poll = lock(&self.engine).stop_poll(&self.sid, id);
                match poll {
                    StopPoll::Deliver(d) => self.deliver(d).await,
                    StopPoll::Wait => {}
                    StopPoll::Release => self.waiter = None,
                }
            }
            Inner::Released(id) if self.waiter == Some(id) => self.waiter = None,
            Inner::Wake(_) | Inner::Released(_) => {}
            Inner::Decided {
                request,
                key,
                outcome,
            } => {
                let Some(a) = self.asking.remove(&request) else {
                    return;
                };
                if a.key != key {
                    // Not the request this decision was for.
                    self.asking.insert(request, a);
                    return;
                }
                let answer = match &outcome {
                    Some(o) => answer_of(&a.tool, &a.input, o),
                    None => deny(DENIED_CLOSED),
                };
                let msg = response(&request, answer);
                if outcome.is_some() {
                    // Recorded as delivered once it is written (`Inner::Written`).
                    let what = Written::Decision {
                        request: request.clone(),
                        key,
                    };
                    if self.write_marked(&msg, Some(what)) {
                        self.answering.insert(request, key);
                    } else {
                        lock(&self.engine).decision_undelivered(&self.sid, key);
                    }
                } else {
                    self.write(&msg).await;
                }
                if !self.busy() {
                    self.idle_since.get_or_insert_with(Instant::now);
                }
            }
            Inner::SideGivenUp(n) => {
                let (open, request) = self.sides.given_up(n);
                if let Some(id) = request {
                    let msg = json!({"type": "control_cancel_request", "request_id": id});
                    self.write(&msg).await;
                }
                if open {
                    self.side_over();
                }
            }
            Inner::InputClosed => {
                tracing::warn!(sid = %self.sid, "Claude Code's input is closed");
                self.input = None;
            }
            Inner::Written(w) => self.written(w, true),
            Inner::Unwritten(w) => self.written(w, false),
        }
    }

    /// Line `w` was written to the process (`ok`), or wasn't: what the engine records of it.
    fn written(&mut self, w: Written, ok: bool) {
        match w {
            Written::Instruction(id) => {
                let Some(i) = self.writing.iter().position(|c| *c == id) else {
                    return;
                };
                self.writing.remove(i);
                let mut e = lock(&self.engine);
                if ok {
                    e.owned_written(&self.sid, &id);
                } else {
                    e.owned_unwritten(&self.sid, &id);
                }
            }
            Written::Decision { request, key } => {
                // Taken back by Claude Code meanwhile: recorded as not delivered already.
                if self.answering.get(&request) != Some(&key) {
                    return;
                }
                self.answering.remove(&request);
                let mut e = lock(&self.engine);
                if ok {
                    e.decision_delivered(key);
                } else {
                    e.decision_undelivered(&self.sid, key);
                }
            }
        }
    }

    /// What is still to be reported written when the process is gone: it wasn't, or isn't
    /// known to have been.
    fn unwritten_left(&mut self) {
        for id in std::mem::take(&mut self.writing) {
            lock(&self.engine).owned_unwritten(&self.sid, &id);
        }
        for (_, key) in std::mem::take(&mut self.answering) {
            lock(&self.engine).decision_undelivered(&self.sid, key);
        }
    }

    async fn respond(&mut self, request: &str, answer: Value) -> bool {
        let msg = response(request, answer);
        self.write(&msg).await
    }

    async fn settings(&mut self, new: &LaunchSettings, prev: &LaunchSettings, seq: u64) {
        if new.model != prev.model {
            let model = new.model.clone().unwrap_or_else(|| "default".to_owned());
            self.control(
                json!({"subtype": "set_model", "model": model}),
                Some((Setting::Model, new.model.clone(), seq)),
            )
            .await;
        }
        if new.effort != prev.effort {
            self.control(
                json!({"subtype": "apply_flag_settings", "settings": {"effortLevel": new.effort}}),
                Some((Setting::Effort, new.effort.clone(), seq)),
            )
            .await;
        }
        let starts = self.init_request.is_some()
            && matches!(self.starting, Starting::Initialize | Starting::Settings);
        if new.mode != prev.mode && new.mode.is_none() && starts {
            // The terminal's, which it is still to say.
            (self.mode_open, self.open_seq) = (true, Some(seq));
        } else if new.mode != prev.mode {
            // Chosen while it starts: that one stands.
            (self.mode_open, self.open_seq) = (false, None);
            self.mode_given = true;
            // None: the terminal's.
            let mode = new.mode.as_deref().unwrap_or(self.terminal_mode);
            self.control(
                json!({"subtype": "set_permission_mode", "mode": claude_mode(Some(mode))}),
                Some((Setting::Mode, Some(mode.to_owned()), seq)),
            )
            .await;
        }
    }

    async fn line(&mut self, line: &str) {
        let Ok(msg) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let kind = msg.get("type").and_then(Value::as_str).unwrap_or("");
        let subtype = msg.get("subtype").and_then(Value::as_str).unwrap_or("");
        if let ("assistant" | "user", Some(id)) = (kind, msg.get("uuid").and_then(Value::as_str)) {
            self.known.wrote(id, kind == "assistant");
        }
        match (kind, subtype) {
            ("system", "init") => self.init(&msg),
            ("system", "status") => {
                if let Some(m) = msg.get("permissionMode").and_then(Value::as_str) {
                    // A mode the daemon doesn't allow ends it at once, not at its next tool
                    // call.
                    if self.unsafe_mode(Some(m)) {
                        return;
                    }
                    self.mode = Some(m.to_owned());
                    let mode = if m == "default" { "manual" } else { m };
                    self.running.mode = Some(mode.to_owned());
                    lock(&self.engine).owned_mode(&self.sid, self.run, m);
                }
            }
            ("system", "compact_boundary") => {
                let meta = msg.get("compact_metadata");
                let n = |k: &str| meta.and_then(|m| m.get(k)).and_then(Value::as_u64);
                lock(&self.engine).owned_compacted(&self.sid, n("pre_tokens"), n("post_tokens"));
            }
            ("system", "session_title_changed") => {
                if let Some(t) = msg.get("title").and_then(Value::as_str) {
                    lock(&self.engine).owned_title(&self.sid, t);
                }
            }
            ("system", "task_started") => self.task_started(&msg).await,
            ("system", "task_notification") => self.task_ended(&msg).await,
            ("system", "background_tasks_changed") => self.tasks_changed(&msg),
            ("command_lifecycle", _) => {
                self.command(&msg);
            }
            ("conversation_reset", _) => {
                lock(&self.engine).owned_reset(&self.sid);
            }
            ("assistant", _) => self.assistant(&msg).await,
            ("user", _) => self.tool_results(&msg).await,
            ("result", _) => self.result(&msg).await,
            ("control_request", _) => self.request(&msg).await,
            ("control_cancel_request", _) => {
                let id = msg.get("request_id").and_then(Value::as_str).unwrap_or("");
                if let Some(a) = self.asking.remove(id) {
                    // Taken back, perhaps after a device decided: what was recorded of that
                    // decision is corrected, since it never reached the tool.
                    let mut e = lock(&self.engine);
                    e.owned_approval_cancelled(&self.sid, a.key);
                    e.decision_undelivered(&self.sid, a.key);
                } else if let Some(key) = self.answering.remove(id) {
                    // Taken back before its decision was written: it never reached the tool.
                    lock(&self.engine).decision_undelivered(&self.sid, key);
                }
            }
            ("control_response", _) => {
                let r = msg.get("response").cloned().unwrap_or(Value::Null);
                let id = r.get("request_id").and_then(Value::as_str).unwrap_or("");
                let failed = r.get("subtype").and_then(Value::as_str) == Some("error");
                let why = || {
                    let why = r.get("error").and_then(Value::as_str).unwrap_or("refused");
                    Text::plain(crate::util::truncate_chars(why, 300))
                };
                if self.sides.answered(id, &r) {
                    self.side_over();
                } else if self.init_request.as_deref() == Some(id) {
                    self.start_answered(&r).await;
                } else if let Some(asked) = self.model_asked.take_if(|a| a.id == id) {
                    self.runs_with(&r, asked.after);
                } else if self.asked.as_ref().is_some_and(|(asked, _)| asked == id) {
                    self.asked = None;
                    self.said(r.get("response").filter(|_| !failed));
                } else if self.task_answered(id, &r).await {
                } else if let Some(turn_gen) = self.interrupts.remove(id) {
                    if failed {
                        let why = why();
                        lock(&self.engine).owned_interrupt_failed(&self.sid, turn_gen, why);
                    }
                } else if let Some((setting, value, _, seq)) = self.pending.remove(id) {
                    if failed {
                        self.setting_refused(setting, seq, why());
                    } else {
                        setting.set(&mut self.running, value.clone());
                        lock(&self.engine)
                            .owned_settings_taken(&self.sid, self.run, setting, seq, value);
                    }
                    if setting != Setting::Mode && !self.changing_runs() {
                        // The effort may go with the model, and a default is its own: it says what
                        // it runs with. So it does after a change it refused.
                        self.model_asked = Some(self.ask_settings().await);
                    }
                    self.setting_settled().await;
                }
            }
            _ => {}
        }
    }

    fn init(&mut self, msg: &Value) {
        if self.first_init {
            self.first_init = false;
            tracing::info!(
                sid = %self.sid,
                ms = self.spawned.elapsed().as_millis() as u64,
                "Claude Code began its first turn"
            );
        }
        // A turn no instruction started: Claude Code's own (a background task ended).
        self.turn = true;
        self.idle_since = None;
        if let Some(cwd) = msg.get("cwd").and_then(Value::as_str) {
            self.cwd = cwd.to_owned();
        }
        let mode = msg.get("permissionMode").and_then(Value::as_str);
        if self.unsafe_mode(mode) {
            return;
        }
        if let Some(m) = mode {
            self.mode = Some(m.to_owned());
        }
        let dir = DirMark::of(&self.cwd);
        let mut e = lock(&self.engine);
        e.owned_init(&self.sid, self.run, Some(&self.cwd), mode);
        if let Some(dir) = dir {
            e.owned_runs_in(&self.sid, self.run, dir);
        }
    }

    /// The subagent whose message `msg` is, if it is one's.
    fn agent_of(&self, msg: &Value) -> Option<String> {
        let parent = msg.get("parent_tool_use_id").and_then(Value::as_str)?;
        Some(
            self.subagents
                .get(parent)
                .cloned()
                .unwrap_or_else(|| parent.to_owned()),
        )
    }

    async fn assistant(&mut self, msg: &Value) {
        let agent = self.agent_of(msg);
        if let Some(model) = crate::transcript::model_of(msg) {
            lock(&self.engine).owned_model(&self.sid, self.run, model);
        }
        let Some(content) = msg.pointer("/message/content").and_then(Value::as_array) else {
            return;
        };
        for block in content.clone() {
            if block.get("type").and_then(Value::as_str) != Some("tool_use") {
                continue;
            }
            let id = block
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let name = block
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let input = block.get("input").cloned().unwrap_or(json!({}));
            let agent = agent.clone();
            // Its `PreToolUse` comes from Claude Code itself, as the call is about to run
            // (`hook_callback`).
            self.tools.insert(id, Call { name, input, agent });
        }
    }

    async fn tool_results(&mut self, msg: &Value) {
        let agent = self.agent_of(msg);
        let Some(content) = msg.pointer("/message/content").and_then(Value::as_array) else {
            return;
        };
        let results: Vec<&Value> = content
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
            .collect();
        let structured = msg.get("tool_use_result").filter(|_| results.len() == 1);
        for block in results {
            let id = block
                .get("tool_use_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let Some(call) = self.tools.remove(&id) else {
                continue;
            };
            self.pre.remove(&id);
            let is_error = block
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut response = match structured {
                Some(v) if v.is_object() => v.clone(),
                _ => json!({"content": block.get("content").cloned().unwrap_or(Value::Null)}),
            };
            if is_error && let Some(m) = response.as_object_mut() {
                m.insert("is_error".into(), json!(true));
            }
            let mut input = self.input("PostToolUse");
            input["tool_name"] = json!(call.name);
            input["tool_input"] = call.input;
            input["tool_use_id"] = json!(id);
            // An image may be in either: what the tool reports beside its result, and the result
            // that the model is given, can each leave it out. A list beside it is content blocks
            // as the result's own are, and is looked in only when those have none.
            let image = structured
                .filter(|v| v.is_object())
                .and_then(image_block_data)
                .or_else(|| block.get("content").and_then(image_block_data))
                .or_else(|| structured.and_then(image_block_data));
            if let Some(data) = image {
                input["denrei_image"] = json!(data);
            }
            input["tool_response"] = response;
            if let Some(a) = &agent {
                input["agent_id"] = json!(a);
            }
            self.hook("PostToolUse", input).await;
        }
    }

    /// The background tasks Claude Code runs now, all of them: also one that began in the
    /// foreground and was moved to the background since. Those that run elsewhere
    /// (`off_host`) don't need this process.
    fn tasks_changed(&mut self, msg: &Value) {
        let was = self.busy();
        let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        let list = |k: &str| msg.get(k).and_then(Value::as_array).cloned();
        let (away, here): (Vec<Value>, Vec<Value>) = list("tasks")
            .unwrap_or_default()
            .into_iter()
            // `ambient`: Claude Code's own housekeeping, which nobody started.
            .partition(|t| {
                ["off_host", "ambient"]
                    .iter()
                    .any(|k| t.get(k).and_then(Value::as_bool) == Some(true))
            });
        self.elsewhere = away.len() as u64;
        // One that waits is named by its id only: what it does is known from when it ran.
        let mut known = std::mem::take(&mut self.background);
        known.append(&mut self.waiting);
        self.waiting = list("waiting_task_ids")
            .unwrap_or_default()
            .iter()
            .filter_map(Value::as_str)
            .map(|id| {
                known.iter().find(|t| t.id == id).cloned().unwrap_or(Task {
                    id: id.to_owned(),
                    kind: "subagent",
                    description: String::new(),
                    agent_type: None,
                    started_at: None,
                })
            })
            .collect();
        self.background = here
            .iter()
            .filter_map(|t| {
                let agent = s(t, "task_type").as_deref() == Some("local_agent");
                Some(Task {
                    id: s(t, "task_id").filter(|id| !id.is_empty())?,
                    kind: if agent { "subagent" } else { "shell" },
                    description: s(t, "description").unwrap_or_default(),
                    agent_type: s(t, "subagent_type").filter(|_| agent),
                    started_at: t.get("start_time").and_then(Value::as_i64),
                })
            })
            .collect();
        self.show_background();
        self.stops_settled();
        if self.busy() {
            self.idle_since = None;
        } else if was || !self.leaving() && self.idle_since.is_none() {
            self.idle_since = Some(Instant::now());
        }
    }

    /// Whether the idle process is asked what is under way in it, or is about to go. Claude
    /// Code sends its list of tasks after each `initialize`, also when nothing changed, which
    /// must not count as something begun.
    fn leaving(&self) -> bool {
        self.asked.is_some() || self.leave_at.is_some()
    }

    /// A prompt or command that Claude Code runs was queued, started, completed or
    /// cancelled. Started, it counts until it ends or a turn does, whichever comes first.
    fn command(&mut self, msg: &Value) {
        let text = |k: &str| msg.get(k).and_then(Value::as_str).unwrap_or("");
        let id = text("command_uuid");
        match text("state") {
            "queued" => {}
            "started" => {
                self.commands.insert(id.to_owned());
                self.idle_since = None;
            }
            _ => {
                if self.commands.remove(id) && !self.busy() {
                    // It ended without a turn.
                    self.idle_since = Some(Instant::now());
                }
            }
        }
    }

    async fn task_started(&mut self, msg: &Value) {
        let s = |k: &str| msg.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        let (task, tool_use, kind) = (s("task_id"), s("tool_use_id"), s("task_type"));
        if task.is_empty() {
            return;
        }
        self.note_command(&task, &tool_use);
        if kind == "local_agent" {
            if !tool_use.is_empty() {
                self.subagents.insert(tool_use, task.clone());
            }
            let mut input = self.input("SubagentStart");
            input["agent_id"] = json!(task);
            input["agent_type"] = json!(s("subagent_type"));
            input["description"] = json!(s("description"));
            self.hook("SubagentStart", input).await;
        }
    }

    async fn task_ended(&mut self, msg: &Value) {
        let task = msg
            .get("task_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        self.note_ended(&task, msg).await;
        if self.subagents.values().any(|t| *t == task) {
            self.subagents.retain(|_, t| *t != task);
            self.calls_over(|agent| agent == Some(&task));
            let mut input = self.input("SubagentStop");
            input["agent_id"] = json!(task);
            input["state"] = json!(tasks::end_state(msg));
            self.hook("SubagentStop", input).await;
        }
    }

    /// The calls of whom `over` says so have no result any more. Devices are told of a
    /// subagent's: the turn's own end with the turn.
    fn calls_over(&mut self, over: impl Fn(Option<&String>) -> bool) {
        let gone: Vec<(String, Call)> = self
            .tools
            .extract_if(|_, call| over(call.agent.as_ref()))
            .collect();
        for (id, call) in gone {
            self.pre.remove(&id);
            if let Some(agent) = call.agent {
                lock(&self.engine).owned_call_lost(&self.sid, self.run, &agent, id);
            }
        }
    }

    async fn result(&mut self, msg: &Value) {
        self.turn = false;
        self.commands.clear();
        // A background subagent's go on.
        let at_work: HashSet<String> = (self.background.iter().chain(&self.waiting))
            .map(|t| t.id.clone())
            .collect();
        self.calls_over(|agent| agent.is_none_or(|a| !at_work.contains(a)));
        self.pre.retain(|id, _| self.tools.contains_key(id));
        let mut input = self.input("Stop");
        if let Some(text) = msg.get("result").and_then(Value::as_str) {
            input["last_assistant_message"] = json!(text);
        }
        if msg.get("is_error").and_then(Value::as_bool) == Some(true) {
            input["denrei_end"] = json!("failed");
        }
        input["background_tasks"] = self.in_background();
        let reply = self.hook("Stop", input).await;
        if !self.busy() {
            self.idle_since = Some(Instant::now());
        }
        self.take(reply).await;
        if !self.turn {
            // An answer given at the Mac meanwhile is told now, not at the next instruction.
            self.look(false).await;
        }
    }

    async fn request(&mut self, msg: &Value) {
        let id = msg
            .get("request_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let req = msg.get("request").cloned().unwrap_or(Value::Null);
        if req.get("subtype").and_then(Value::as_str) == Some("hook_callback") {
            self.hook_callback(&id, &req).await;
            return;
        }
        if req.get("subtype").and_then(Value::as_str) != Some("can_use_tool") {
            // Nothing else is asked of the daemon: refused, so it doesn't wait.
            let msg = json!({
                "type": "control_response",
                "response": {"subtype": "error", "request_id": id, "error": "not supported by Denrei"},
            });
            self.write(&msg).await;
            return;
        }
        if self.asking.contains_key(&id) {
            // A request id already waiting: the first one stands.
            tracing::warn!(sid = %self.sid, id, "a repeated request id; ignored");
            return;
        }
        let tool = req
            .get("tool_name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let tool_input = req.get("input").cloned().unwrap_or(json!({}));
        let tool_use = req
            .get("tool_use_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        // The engine's word on the tool as it started (a read of an attachment, a denial
        // while the turn stops) answers it.
        if let Some(out) = tool_use.as_ref().and_then(|t| self.pre.get(t)).cloned() {
            let hs = out
                .get("hookSpecificOutput")
                .cloned()
                .unwrap_or(Value::Null);
            let reason = hs
                .get("permissionDecisionReason")
                .and_then(Value::as_str)
                .unwrap_or("denied by Denrei");
            let answer = match hs.get("permissionDecision").and_then(Value::as_str) {
                Some("allow") => json!({
                    "behavior": "allow",
                    "updatedInput": hs.get("updatedInput").cloned().unwrap_or(tool_input.clone()),
                }),
                _ => deny(reason),
            };
            self.respond(&id, answer).await;
            return;
        }
        if tool == "AskUserQuestion" {
            self.ask(&id, &tool_input).await;
            return;
        }
        let mut input = self.input("PermissionRequest");
        input["tool_name"] = json!(tool);
        input["tool_input"] = tool_input.clone();
        if let Some(t) = &tool_use {
            input["tool_use_id"] = json!(t);
        }
        if let Some(s) = req.get("permission_suggestions") {
            input["permission_suggestions"] = s.clone();
        }
        if let Some(a) = req.get("agent_id").and_then(Value::as_str) {
            input["agent_id"] = json!(a);
        }
        match self.hook("PermissionRequest", input).await {
            HookReply::PermWait(p) => {
                self.asking.insert(
                    id.clone(),
                    Asking {
                        key: p.key,
                        tool,
                        input: tool_input,
                    },
                );
                self.idle_since = None;
                let tx = self.inner_tx.clone();
                let key = p.key;
                let (engine, sid) = (self.engine.clone(), self.sid.clone());
                tokio::spawn(async move {
                    let mut rx = p.rx;
                    // Its wait running out closes it, denied; a decision that landed just
                    // before still counts.
                    let outcome = tokio::select! {
                        r = &mut rx => r.ok(),
                        () = tokio::time::sleep_until(p.deadline.into()) => {
                            lock(&engine).approval_wait_ended(&sid, key);
                            rx.await.ok()
                        }
                    };
                    let _ = tx.send(Inner::Decided {
                        request: id,
                        key,
                        outcome,
                    });
                });
            }
            HookReply::Done(Some(out)) => {
                let answer = out
                    .pointer("/hookSpecificOutput/decision")
                    .map(|d| decision_answer(&tool, &tool_input, d))
                    .unwrap_or_else(|| deny(DENIED_UNSHOWN));
                self.respond(&id, answer).await;
            }
            _ => {
                self.respond(&id, deny(DENIED_UNSHOWN)).await;
            }
        }
    }

    /// Claude Code runs the daemon's `PreToolUse` hook for a tool call about to run: the
    /// engine's checks (an attachment of another session, a call while the turn stops, an
    /// unsafe mode) answer it, before Claude Code's own permission rules apply.
    async fn hook_callback(&mut self, id: &str, req: &Value) {
        let input = req.get("input").cloned().unwrap_or(json!({}));
        if req.get("callback_id").and_then(Value::as_str) == Some(STOP_HOOK) {
            // The turn ends: its `result` follows.
            if let Some(list) = input.get("session_crons").and_then(Value::as_array) {
                self.list_schedules(list);
                self.show_background();
            }
            self.respond(id, json!({})).await;
            return;
        }
        let pre = req.get("callback_id").and_then(Value::as_str) == Some(PRE_TOOL_HOOK)
            && input.get("hook_event_name").and_then(Value::as_str) == Some("PreToolUse");
        if !pre {
            self.respond(id, json!({})).await;
            return;
        }
        let mode = input.get("permission_mode").and_then(Value::as_str);
        if mode == Some(crate::launch::settings::UNSAFE_MODE) && !self.allow_unsafe {
            let out = json!({"hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "deny",
                "permissionDecisionReason": "denrei: an unsafe permission mode",
            }});
            self.respond(id, out).await;
            self.unsafe_mode(mode);
            return;
        }
        if let Some(m) = mode {
            self.mode = Some(m.to_owned());
        }
        let mut hook = self.input("PreToolUse");
        for k in ["tool_name", "tool_input", "tool_use_id", "agent_id"] {
            if let Some(v) = input.get(k) {
                hook[k] = v.clone();
            }
        }
        let tool_use = input
            .get("tool_use_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let out = match self.hook("PreToolUse", hook).await {
            HookReply::Done(Some(out)) => out,
            _ => json!({}),
        };
        // A decision of the engine's also answers the call's `can_use_tool`, should one come.
        let decided = out
            .pointer("/hookSpecificOutput/permissionDecision")
            .is_some();
        if let Some(t) = tool_use.filter(|_| decided) {
            self.pre.insert(t, out.clone());
        }
        self.respond(id, out).await;
    }

    /// `AskUserQuestion`: the questions go to devices as text, and Claude Code is told the
    /// answer comes in the chat (the next instruction).
    async fn ask(&mut self, request: &str, input: &Value) {
        let mut text = String::new();
        let mut annotations = serde_json::Map::new();
        for q in input
            .get("questions")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let question = q.get("question").and_then(Value::as_str).unwrap_or("");
            annotations.insert(
                question.to_owned(),
                json!({"unanswered": "replied_in_chat"}),
            );
            text.push_str(&format!("**{question}**\n"));
            for o in q
                .get("options")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let label = o.get("label").and_then(Value::as_str).unwrap_or("");
                match o
                    .get("description")
                    .and_then(Value::as_str)
                    .filter(|d| !d.is_empty())
                {
                    Some(d) => text.push_str(&format!("- {label}: {d}\n")),
                    None => text.push_str(&format!("- {label}\n")),
                }
            }
            text.push('\n');
        }
        {
            let mut e = lock(&self.engine);
            e.owned_text(&self.sid, text.trim_end());
            e.owned_asked(&self.sid);
        }
        let mut updated = input.clone();
        if let Some(m) = updated.as_object_mut() {
            m.insert("answers".into(), json!({}));
            m.insert("annotations".into(), Value::Object(annotations));
        }
        self.respond(
            request,
            json!({"behavior": "allow", "updatedInput": updated}),
        )
        .await;
    }
}

const DENIED_CLOSED: &str = "denrei: the request was closed on the device without a decision";
const DENIED_UNSHOWN: &str = "denrei: the request couldn't be shown on a device";

/// The answer to control request `request`.
fn response(request: &str, answer: Value) -> Value {
    json!({
        "type": "control_response",
        "response": {"subtype": "success", "request_id": request, "response": answer},
    })
}

fn deny(message: &str) -> Value {
    json!({"behavior": "deny", "message": message})
}

/// The `can_use_tool` answer for a device's decision.
fn answer_of(tool: &str, input: &Value, outcome: &PermOutcome) -> Value {
    let out = permission_output(outcome);
    let decision = out
        .pointer("/hookSpecificOutput/decision")
        .cloned()
        .unwrap_or(Value::Null);
    decision_answer(tool, input, &decision)
}

/// A hook's decision (`{behavior, updatedPermissions?, message?}`) as a `can_use_tool`
/// answer. An approved plan leaves plan mode: for the session when allowed for it (edits
/// accepted), else back to asking.
fn decision_answer(tool: &str, input: &Value, decision: &Value) -> Value {
    match decision.get("behavior").and_then(Value::as_str) {
        Some("allow") => {
            let mut answer = json!({"behavior": "allow", "updatedInput": input});
            let rules = decision.get("updatedPermissions").cloned();
            if tool == "ExitPlanMode" {
                let mode = if rules.is_some() {
                    "acceptEdits"
                } else {
                    "default"
                };
                answer["updatedPermissions"] =
                    json!([{"type": "setMode", "mode": mode, "destination": "session"}]);
            } else if let Some(r) = rules {
                answer["updatedPermissions"] = r;
            }
            answer
        }
        _ => deny(
            decision
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("denied on the device"),
        ),
    }
}

/// Watches for owned conversations opened at the Mac (and for processes from before a
/// restart that couldn't be ended to be gone): a live process other than the daemon's has a
/// record of the conversation among Claude Code's sessions
/// (`<claude>/sessions/<pid>.json`, `mac::held_in`). What it sees is compared with what the engine has, so a
/// change missed between two looks is made up for at the next.
pub async fn watch_mac(engine: SharedEngine, sessions_dir: PathBuf) {
    loop {
        tokio::time::sleep(WATCH_EVERY).await;
        // Hand-offs to a terminal that no terminal took up: what waited goes on, once the
        // process that asked for one is gone (or, if it can't be followed, its time is up).
        lock(&engine).mac_handoffs_expire();
        let holders = lock(&engine).mac_handoff_holders();
        for (sid, pid, start) in &holders {
            if left_of(*pid, start) == Left::Gone {
                lock(&engine).mac_handoff_gone(sid, *pid);
            }
        }
        // Processes from before a restart that couldn't be ended: gone yet?
        let stuck = lock(&engine).owned_stuck();
        for (launch, pid, start) in stuck {
            if left_of(pid, &start) == Left::Gone {
                lock(&engine).owned_leftover_done(&launch, pid, true);
            }
        }
        if lock(&engine).owned_watch_list().is_empty() {
            continue;
        }
        let dir = sessions_dir.clone();
        let Ok(Some(records)) = tokio::task::spawn_blocking(move || live_records(&dir)).await
        else {
            // Not readable now: what is known stays.
            continue;
        };
        // Asked after the records were read: a process the daemon started meanwhile is
        // known as its own.
        let watched = lock(&engine).owned_watch_list();
        for w in watched {
            let ours: Vec<u32> = w.pid.into_iter().collect();
            let (look, conversation, own) = (records.clone(), w.conversation.clone(), ours.clone());
            // May read a transcript (`mac::Live::hold`).
            let seen =
                tokio::task::spawn_blocking(move || held_in(Some(&look), &conversation, &own))
                    .await
                    .unwrap_or(Seen::Unreadable);
            let unread = seen == Seen::Unreadable;
            let hold = match seen {
                Seen::Held(h) => Some(h),
                Seen::Free => None,
                // A record that can't be read now keeps a conversation known to be open there.
                Seen::Unreadable if w.at_mac => w.mac.clone(),
                Seen::Unreadable => None,
            };
            let open = hold.is_some() || (unread && w.at_mac);
            // The process a hand-off is kept for (or one it runs: a wrapper the configured
            // command may be) has the conversation open: it is the Mac's as any terminal's,
            // and the hand-off is over (`mac_handoff_taken`).
            let taken = holders
                .iter()
                .find(|(sid, _, _)| *sid == w.sid)
                .filter(|(_, pid, start)| {
                    records.iter().any(|r| {
                        Some(r.pid) != w.pid
                            && r.conversation.as_deref() == Some(w.conversation.as_str())
                            && descends_from(r.pid, *pid, start)
                    })
                })
                .map(|(_, pid, _)| *pid);
            if open != w.at_mac || (open && hold != w.mac) {
                // Closed there: what it wrote since the last read is shown first, before
                // anything queued meanwhile starts the daemon's process.
                if !open {
                    crate::control::drain_mac_tail(&engine, &w.sid).await;
                }
                lock(&engine).owned_mac(&w.sid, hold);
            }
            // What runs in it there, which no one tells the daemon.
            let since = records
                .iter()
                .filter(|r| r.conversation.as_deref() == Some(w.conversation.as_str()))
                .filter(|r| !ours.contains(&r.pid))
                .map(|r| r.started_at)
                .min()
                .filter(|_| open);
            let place = lock(&engine).mac_agents_place(&w.sid, since);
            let running = match place {
                Some((place, redactor)) => {
                    tokio::task::spawn_blocking(move || place.running(&redactor))
                        .await
                        .unwrap_or_default()
                }
                None => Vec::new(),
            };
            lock(&engine).mac_agents(&w.sid, &running);
            if let Some(pid) = taken {
                lock(&engine).mac_handoff_taken(&w.sid, pid);
            }
            // Looked for once since a restart, and told: shown where it is from now on.
            if w.unscanned && (open || !unread) {
                lock(&engine).owned_scanned(&w.sid);
            }
        }
    }
}

/// How far up from a process its ancestors are looked for (`descends_from`).
const ANCESTRY_MAX: usize = 32;

/// Whether process `pid` is process `ancestor` (by its pid and start time) or runs under it:
/// a child of it, or of one of its children.
fn descends_from(pid: u32, ancestor: u32, start: &str) -> bool {
    let mut p = pid;
    for _ in 0..ANCESTRY_MAX {
        if p == ancestor {
            return crate::launch::proc_start(ancestor).as_deref() == Some(start);
        }
        match crate::launch::proc_parent(p) {
            Some(parent) if parent > 1 && parent != p => p = parent,
            _ => return false,
        }
    }
    false
}

/// How often the records are read before a start when they can't be, and how far apart.
const RECORD_TRIES: usize = 3;
const RECORD_RETRY: Duration = Duration::from_millis(100);

pub mod agents;
pub mod codex;
pub mod commands;
pub mod mac;
mod tasks;
#[cfg(test)]
mod tests;

/// How often the watcher looks.
const WATCH_EVERY: Duration = Duration::from_secs(2);
