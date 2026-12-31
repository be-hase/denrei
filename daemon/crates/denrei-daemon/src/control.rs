//! LocalControl: the Unix socket used by CLI commands, the Mac app and the development client
//! (docs/spec/01-architecture.md#local-control-socket).
//!
//! The first line of a connection says what it is:
//! - `{"type":"hook",..}`: a hook, from the `denrei hook` of a denrei up to 0.1.4 that an
//!   agent plugin still runs. The daemon follows no hooks: it answers one with a `result`
//!   without output, which that `denrei hook` prints nothing for.
//! - `{"type":"cli","cmd":..,"args":{..}}`: one CLI request, answered by one `result`.
//! - `{"type":"app","cmd":..,"args":{..}}`: one request from the Mac app (its menu's
//!   status), answered by one `result`.
//! - `{"type":"client","device":..}`: a development client, in builds with the `dev-client`
//!   feature only. After it, the connection carries application messages
//!   (docs/spec/05-protocol.md) as JSON lines in both directions.
//!
//! Hooks and some CLI requests are open to any process of the user. The rest (pairing, the
//! Mac app's requests, development clients) need the peer the daemon's signature names
//! (`codesign::PeerCheck`): in a signed build, denrei for Mac itself.

use std::collections::BTreeMap;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Context, bail};
use denrei_proto::Text;
use denrei_proto::{Agent, ClientMessage, CommandResult, HostUpdate, ServerMessage};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::broadcast::error::{RecvError, TryRecvError};
use tokio::time::timeout;

use crate::codesign::{AuditToken, PeerCheck};
use crate::engine::{BaseCheck, DiffToken, Engine, HookCall, HookReply};
use crate::keys::HostKeys;
use crate::local::LocalHandle;
use crate::pairing::{PairEvent, Pairing};
use crate::paths::Paths;

/// The longest line a connection may send: more than any `denrei hook` sends.
pub const MAX_REQUEST: u64 = 8 * 1024 * 1024;
const FIRST_LINE_TIMEOUT: Duration = Duration::from_secs(5);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const DIFF_TIMEOUT: Duration = Duration::from_secs(2);
/// Limits of the reads a command waits for: the check of an allow's files, and the agents'
/// history. Long in tests, which hold such reads back and release them (`HeldReads`).
#[cfg(not(test))]
const BASE_TIMEOUT: Duration = DIFF_TIMEOUT;
#[cfg(not(test))]
const HISTORY_TIMEOUT: Duration = crate::launch::HISTORY_TIMEOUT;
#[cfg(test)]
const BASE_TIMEOUT: Duration = Duration::from_secs(60);
#[cfg(test)]
const HISTORY_TIMEOUT: Duration = Duration::from_secs(60);
/// How long a transcript read may take.
const TRANSCRIPT_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LocalRequest {
    /// A hook an agent plugin's older `denrei hook` sends. Whatever else it carries is
    /// ignored: an error would be printed as the hook's output.
    Hook {},
    Cli {
        cmd: String,
        #[serde(default)]
        args: Value,
    },
    /// From the Mac app (docs/spec/01-architecture.md#requests-from-the-mac-app).
    App {
        cmd: String,
        #[serde(default)]
        args: Value,
    },
    #[cfg(feature = "dev-client")]
    Client {
        #[serde(default)]
        device: Option<String>,
    },
    /// `denrei pair`: open a pairing ticket and report progress.
    Pair,
    /// `denrei pair`: the user's answer after comparing the words.
    PairConfirm { ok: bool },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LocalReply {
    Result {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// Pairing: the link to show as a QR code.
    PairTicket { link: String, expires_in: u64 },
    /// Pairing: a device to confirm.
    PairCandidate {
        name: String,
        model: String,
        words: Vec<String>,
    },
    /// Pairing ended: `detail` says by code what `message` does (docs/spec/05-protocol.md#text-codes).
    PairDone {
        ok: bool,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<Value>,
    },
}

impl LocalReply {
    fn pair_done(ok: bool, message: Text) -> Self {
        let (message, detail) = message.into_parts();
        Self::PairDone {
            ok,
            message,
            detail,
        }
    }
}

/// What the control socket needs besides the engine.
#[derive(Clone, Default)]
pub struct Services {
    /// The local path, when it runs.
    pub local: Option<LocalHandle>,
    pub keys: Option<Arc<HostKeys>>,
    pub pairing: Pairing,
    /// The relay, when there are host keys and a gateway.
    pub relay: Option<crate::relay::RelayService>,
    /// The internet path, when the relay is there.
    pub internet: Option<crate::internet::Internet>,
    /// Device channels kept for resumption.
    pub channels: crate::channels::Channels,
    /// Who may make the privileged requests.
    pub peers: Arc<PeerCheck>,
}

/// In every binary that accepts development clients, for scripts/check-release-build.sh to
/// find whatever the log level and the command line's features.
#[cfg(feature = "dev-client")]
#[used]
pub static DEV_CLIENT_BUILD: &str = "denrei build with the dev-client feature: not for release";

/// What a request needs from the process that sent it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Any process of the user.
    Any,
    /// The process the daemon's signature names (any process in an unsigned build).
    App,
}

/// CLI commands any process of the user may run: they read state, take access away (ending
/// a device's session, revoking a device, letting go of a device's conversation so that a
/// terminal opens it) or rename a device. None adds a device or grants access, and the
/// command line of a signed build still needs them. A terminal of the user can open a
/// device's conversation anyway, which the daemon then gives up
/// (docs/spec/02-agent-adapters.md#opening-them-at-the-mac).
const OPEN_CLI: &[&str] = &[
    "ping",
    "status",
    "local",
    "internet",
    "off",
    "devices.list",
    "devices.revoke",
    "devices.rename",
    "resume.list",
    "resume.release",
];

impl LocalRequest {
    pub fn access(&self) -> Access {
        match self {
            // Agents run the hook client: hooks can't be tied to a signature.
            Self::Hook {} => Access::Any,
            Self::Cli { cmd, .. } if OPEN_CLI.contains(&cmd.as_str()) => Access::Any,
            Self::Cli { .. } | Self::App { .. } | Self::Pair | Self::PairConfirm { .. } => {
                Access::App
            }
            #[cfg(feature = "dev-client")]
            Self::Client { .. } => Access::App,
        }
    }

    /// The one-line answer to this request when its peer is refused.
    fn refusal(&self, why: String) -> LocalReply {
        match self {
            Self::Pair => LocalReply::pair_done(false, Text::plain(why)),
            _ => failed(why),
        }
    }
}

/// Whether a request with `access` is let through under `check`. `peer` checks the
/// connection's peer against a code requirement.
pub fn admit(
    check: &PeerCheck,
    access: Access,
    pairing: bool,
    peer: impl FnOnce(&str) -> Result<(), String>,
) -> Result<(), String> {
    match (access, check) {
        (Access::Any, _) | (Access::App, PeerCheck::Off) => Ok(()),
        (Access::App, PeerCheck::Required { requirement, .. }) => match peer(requirement) {
            Ok(()) => Ok(()),
            Err(e) => {
                tracing::warn!(error = %e, "refused a control request from another program");
                Err(if pairing {
                    "pairing is done from the Denrei for Mac menu bar app in signed builds"
                } else {
                    "this request is accepted only from Denrei for Mac in signed builds"
                }
                .into())
            }
        },
        (Access::App, PeerCheck::Unavailable(reason)) => Err(format!(
            "this signed denrei can't tell which app it belongs to, so it refuses this \
             request: {reason}"
        )),
    }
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
        bail!(
            "another Denrei daemon is already running (lock {})",
            lock_path.display()
        );
    }
    // The socket's directory is made private only when it is denrei's own (or new): a
    // DENREI_CONTROL_SOCK in a shared directory leaves that directory alone.
    if let Some(parent) = paths.socket.parent()
        && (parent == paths.data || !parent.exists())
    {
        ensure_private_dir(parent)?;
    }
    if let Ok(meta) = std::fs::symlink_metadata(&paths.socket) {
        if !meta.file_type().is_socket() {
            bail!(
                "{} exists and is not a socket; refusing to replace it",
                paths.socket.display()
            );
        }
        if std::os::unix::net::UnixStream::connect(&paths.socket).is_ok() {
            bail!(
                "another Denrei daemon is already running ({})",
                paths.socket.display()
            );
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
pub async fn serve(
    listener: &UnixListener,
    engine: SharedEngine,
    services: Services,
) -> anyhow::Result<()> {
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
        // Taken now, while the connection is fresh; checked only for requests that need it.
        let token = crate::codesign::peer_token(&stream);
        let engine = engine.clone();
        let services = services.clone();
        tokio::spawn(async move {
            if let Err(e) = handle(stream, token, engine, services).await {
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

/// File reads for edits done at once (`edit_reads`).
static DIFF_SLOTS: std::sync::LazyLock<Arc<tokio::sync::Semaphore>> =
    std::sync::LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(4)));

/// What a file edit's hook reads, outside the engine lock and bounded in time.
#[derive(Default)]
struct EditReads {
    /// The diff, masked.
    diff: Option<String>,
    /// The session state it was computed for.
    diff_token: Option<DiffToken>,
    /// A permission request: the state of the files it would change (from the bytes the
    /// diff was computed from).
    base: Option<crate::diff::Base>,
}

async fn edit_reads(engine: &SharedEngine, agent: Agent, event: &str, input: &Value) -> EditReads {
    let (token, want_base, redactor) = {
        let e = lock(engine);
        (
            e.diff_gate(agent, event, input),
            e.base_wanted(agent, event, input),
            e.redactor().clone(),
        )
    };
    if token.is_none() && !want_base {
        return EditReads::default();
    }
    let tool = input
        .get("tool_name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let tool_input = input.get("tool_input").cloned().unwrap_or(Value::Null);
    let cwd = input.get("cwd").and_then(Value::as_str).map(str::to_owned);
    // Few reads run at once: one that times out keeps running, and others would queue
    // behind it (and the reads hooks wait on). Without a slot in time, nothing is read:
    // no diff, and an allow of the request fails.
    let deadline = tokio::time::Instant::now() + DIFF_TIMEOUT;
    let Ok(Ok(slot)) = tokio::time::timeout_at(deadline, DIFF_SLOTS.clone().acquire_owned()).await
    else {
        return EditReads {
            diff_token: token,
            ..EditReads::default()
        };
    };
    let diff_wanted = token.is_some();
    let work = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let (diff, base) = if diff_wanted {
            crate::diff::tool_diff_based(&tool, &tool_input, &|s| redactor.text(s))
        } else {
            (None, None)
        };
        let base = want_base.then(|| {
            base.unwrap_or_else(|| crate::diff::edit_base(&tool, &tool_input, cwd.as_deref()))
        });
        (diff, base)
    });
    match tokio::time::timeout_at(deadline, work).await {
        Ok(Ok((diff, base))) => EditReads {
            diff,
            diff_token: token,
            base,
        },
        _ => EditReads::default(),
    }
}

/// An allow's check of the files its request was shown for, outside the engine lock and
/// bounded in time (one that doesn't finish fails the allow). Handed to the engine right
/// before the command (`Engine::set_base_check`).
pub(crate) async fn base_check(
    engine: &SharedEngine,
    cmd: &denrei_proto::Command,
) -> Option<BaseCheck> {
    let check = lock(engine).base_to_check(cmd)?;
    let mut work = check.clone();
    // Bounded like the other reads: one check of a request at a time.
    let done = bounded_read(format!("base:{}", check.key()), BASE_TIMEOUT, move || {
        work.run();
        work
    })
    .await;
    Some(done.unwrap_or(check))
}

/// A Codex effort that only its catalog has is checked against the catalog, so a launch
/// command with one reads the catalog first if it hasn't been read yet (after a restart,
/// before any device asked for the models). Off the engine lock, like `launch.models`.
async fn catalog_reads(engine: &SharedEngine, cmd: &denrei_proto::Command) {
    use denrei_proto::CommandOp;
    let effort = match &cmd.op {
        CommandOp::LaunchStart {
            agent: Agent::Codex,
            effort,
            ..
        } => effort.clone(),
        // The one kept is the session's own.
        CommandOp::LaunchSettings { s, keep, .. } if keep.iter().any(|k| k == "effort") => {
            let session = lock(engine).session(s);
            session
                .and_then(|s| s.launch)
                .and_then(|l| l.settings.effort)
        }
        // The session's agent is known only under the lock; a Claude Code effort that
        // isn't among the fixed levels is refused either way.
        CommandOp::LaunchSettings { effort, .. } => effort.clone(),
        _ => return,
    };
    let Some(e) = effort else { return };
    if crate::launch::settings::CODEX_EFFORTS.contains(&e.as_str())
        || !crate::launch::models::valid_effort(&e)
    {
        return;
    }
    let catalog = lock(engine).codex_models();
    if catalog.cached().is_none() {
        let _ = catalog.get().await;
    }
}

/// An instruction with a slash command is checked against the session's list of commands,
/// read less than `slash::FRESH` ago: one sent without such a list reads it first, off the
/// engine lock, unless it won't be taken anyway (`Engine::command_list_wanted`). The read
/// is bounded (`slash::LOOKUP_TIMEOUT`); a list that can't be read refuses the command.
/// Whether the command would be taken is asked again once the read may start, and while
/// it runs. `sender` is the device's name and id (none for a local client).
pub async fn command_reads(
    engine: &SharedEngine,
    cmd: &denrei_proto::Command,
    received: i64,
    offset: Option<i64>,
    sender: (&str, Option<&str>),
) {
    let (lists, wanted) = {
        let e = lock(engine);
        (
            e.command_lists(),
            e.command_list_wanted(cmd, received, offset, sender),
        )
    };
    let Some((agent, cwd)) = wanted else {
        return;
    };
    let (engine, cmd) = (engine.clone(), cmd.clone());
    let (name, id) = (sender.0.to_owned(), sender.1.map(str::to_owned));
    let still: crate::launch::slash::Wanted = Arc::new(move || {
        lock(&engine)
            .command_list_admissible(&cmd, received, offset, (&name, id.as_deref()))
            .is_some()
    });
    let _ = lists.get(agent, &cwd, Some(still)).await;
}

/// What a launch command needs from the agents' history, read off the engine lock and
/// bounded in time (`None` when it didn't finish).
async fn launch_reads(
    engine: &SharedEngine,
    cmd: &denrei_proto::Command,
) -> Option<crate::launch::Reads> {
    let (agent, path) = Engine::launch_reads_wanted(cmd)?;
    let page = Engine::launch_page_wanted(cmd);
    let (resume, history) = Engine::launch_history_wanted(cmd);
    let (loc, bins) = {
        let e = lock(engine);
        (e.launch_locations(), e.launch_bins())
    };
    let (want_resume, want_history) = (resume.is_some(), history.clone());
    let resumed = resume.clone();
    // Before the time runs out, so that what was read by then still answers.
    let until = std::time::Instant::now() + HISTORY_TIMEOUT.mul_f32(0.7);
    let mut reads = bounded_read(
        format!("history:{}", agent.as_str()),
        HISTORY_TIMEOUT,
        move || {
            let reads = crate::launch::read(agent, path.as_deref(), &loc).with_history(
                resume.as_deref(),
                history.as_ref().map(|c| c.as_deref()),
                &loc,
                until,
            );
            match page {
                Some((query, cursor)) => reads.paged(query.as_deref(), cursor.as_deref()),
                None => reads,
            }
        },
    )
    .await?;
    // What the agents say of their conversations: whether one runs (Claude Code), or the
    // list itself (Codex). Bounded in time on their own.
    // Only for a candidate: the engine refuses any other directory.
    let dir = reads.candidate().map(|c| c.path.clone());
    if let (Some(bins), Some(dir)) = (bins, dir) {
        match agent {
            Agent::Claude if want_resume || want_history.is_some() => {
                let mut ids: std::collections::HashSet<String> = resumed.into_iter().collect();
                if let Some(Ok(Some((page, _)))) = &reads.conversations {
                    ids.extend(page.iter().map(|p| p.id.clone()));
                }
                reads.agents = Some(match bins.claude_agents().await {
                    Some(roster) => Some(who_has(engine, &bins, roster, ids).await),
                    None => None,
                });
            }
            Agent::Codex => {
                if let Some(cursor) = want_history {
                    // A cursor longer than any Codex gives isn't one of its.
                    reads.conversations = if cursor
                        .as_ref()
                        .is_some_and(|c| c.len() > crate::launch::history::MAX_CURSOR)
                    {
                        Some(Ok(None))
                    } else {
                        Some(
                            bins.codex_threads(&dir, &reads.worktrees, cursor.as_deref())
                                .await,
                        )
                    };
                }
                let mut threads: Vec<(String, Option<String>)> =
                    resumed.into_iter().map(|id| (id, None)).collect();
                if let Some(Ok(Some((page, _)))) = &reads.conversations {
                    threads.extend(page.iter().map(|p| (p.id.clone(), p.rollout.clone())));
                }
                if !threads.is_empty() {
                    // Not read in time: Codex says so as it is resumed.
                    let codex = lock(engine).launch_locations().codex;
                    reads.elsewhere = bounded_read("writers".into(), HISTORY_TIMEOUT, move || {
                        crate::launch::writers::look(&codex, &threads)
                    })
                    .await
                    .unwrap_or_default();
                }
            }
            Agent::Claude => {}
        }
    }
    Some(reads)
}

/// `roster` with what Claude Code's session records say of conversations `ids`
/// (`Roster::with_records`), read off the engine lock. Not read in time, the roster stands
/// alone: every process it lists counts.
async fn who_has(
    engine: &SharedEngine,
    bins: &crate::launch::Bins,
    roster: crate::launch::agents::Roster,
    ids: std::collections::HashSet<String>,
) -> crate::launch::agents::Roster {
    let ours = lock(engine).owned_pids();
    let dir = bins.claude_config.join("sessions");
    let alone = roster.clone();
    bounded_read("records".into(), HISTORY_TIMEOUT, move || {
        let records = crate::owned::mac::live_records(&dir);
        roster.with_records(records.as_deref(), &ids, &ours)
    })
    .await
    .unwrap_or(alone)
}

/// Image work at once (decoding is heavy): uploads checked, agent images made.
static IMAGE_SLOTS: std::sync::LazyLock<Arc<tokio::sync::Semaphore>> =
    std::sync::LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(2)));

/// Runs blocking image work, waiting at most `limit` for a slot; with `bounded`, the work
/// too must end within `limit` (it then keeps its slot until it ends, so it never piles
/// up). `None`: it didn't.
async fn image_work<T: Send + 'static>(
    limit: Duration,
    bounded: bool,
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let deadline = tokio::time::Instant::now() + limit;
    let permit = tokio::time::timeout_at(deadline, IMAGE_SLOTS.clone().acquire_owned())
        .await
        .ok()?
        .ok()?;
    let task = tokio::task::spawn_blocking(move || {
        let out = f();
        drop(permit);
        out
    });
    if bounded {
        tokio::time::timeout_at(deadline, task).await.ok()?.ok()
    } else {
        task.await.ok()
    }
}

/// Files read for devices at once.
static FILE_SLOTS: std::sync::LazyLock<Arc<tokio::sync::Semaphore>> =
    std::sync::LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(8)));

/// Runs a blocking read for a device. `None`: it didn't end in time. It keeps its slot until it
/// ends, so reads that hang never pile up.
async fn file_work<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let deadline = tokio::time::Instant::now() + crate::files::READ_TIME;
    let permit = tokio::time::timeout_at(deadline, FILE_SLOTS.clone().acquire_owned())
        .await
        .ok()?
        .ok()?;
    let task = tokio::task::spawn_blocking(move || {
        let out = f();
        drop(permit);
        out
    });
    tokio::time::timeout_at(deadline, task).await.ok()?.ok()
}

/// The image of a `PostToolUse` (`Engine::image_wanted`): which file it read, and a copy
/// made and written to `dir` under a new id, unless that file is in denrei's attachments
/// directory (`dir_id`). The copy is made of the image in the tool's result; only without
/// one, of the file, and only while it is still the file checked before the tool read it.
async fn agent_image(
    source: crate::engine::ImageSource,
    dir: PathBuf,
    dir_id: crate::attach::FileId,
) -> crate::engine::ImageRead {
    use crate::engine::{ImageRead, ImageSource};
    let dir2 = dir.clone();
    let read = image_work(crate::attach::AGENT_TIME, true, move || {
        let from_inline = |data: &str| {
            crate::attach::decode_inline(data)
                .and_then(|b| crate::attach::agent_image_from_bytes(&b))
        };
        match source {
            ImageSource::File {
                path,
                cwd,
                inline,
                expect,
            } => {
                let check = crate::attach::ReadCheck::new(&path, cwd.as_deref(), &dir2, dir_id);
                let file = check.target.map(|t| t.id);
                // denrei's own files are named as they are, never copied.
                let made = if check.under_dir {
                    None
                } else if let Some(data) = inline {
                    from_inline(&data)
                } else {
                    crate::attach::absolute(&path, cwd.as_deref())
                        .and_then(|p| crate::attach::agent_image_from_file(&p, expect.as_ref()?))
                };
                (file, made)
            }
            ImageSource::Inline(data) => (None, from_inline(&data)),
        }
    })
    .await;
    let Some((file, made)) = read else {
        return ImageRead::default();
    };
    // Written only once made in time, so no file is left without its record for long.
    let made = match made {
        Some(img) => {
            let id = crate::attach::new_id();
            let path = dir.join(format!("{id}.jpg"));
            let jpeg = img.jpeg.clone();
            let written =
                tokio::task::spawn_blocking(move || crate::attach::write_new(&path, &jpeg)).await;
            match written {
                Ok(Ok(stat)) => Some((id, img, stat.id)),
                Ok(Err(e)) => {
                    tracing::warn!(error = %e, "storing an agent image failed");
                    None
                }
                Err(_) => None,
            }
        }
        None => None,
    };
    ImageRead { file, made }
}

/// Which file a tool is about to read (`Engine::read_check_wanted`), and the attachment
/// stored as that file, if any, as it is at its own name. A check that doesn't finish in
/// time goes by the path's text (`ReadCheck::by_name`).
async fn read_check(
    engine: &SharedEngine,
    given: String,
    cwd: Option<String>,
    dir: PathBuf,
    dir_id: crate::attach::FileId,
) -> crate::attach::ReadCheck {
    let (path, cwd2, dir2) = (given.clone(), cwd.clone(), dir.clone());
    let check = bounded_read(format!("read:{given}"), BIND_DIR_TIMEOUT, move || {
        crate::attach::ReadCheck::new(&path, cwd2.as_deref(), &dir2, dir_id)
    })
    .await;
    let Some(mut check) = check else {
        // Nothing found in time: what the path's text says.
        let mut check = crate::attach::ReadCheck::by_name(&given, cwd.as_deref(), &dir);
        check.late = true;
        return check;
    };
    let stored = check
        .target
        .and_then(|t| lock(engine).attachment_path_of(t.id));
    if let Some(stored) = stored {
        check.stored = bounded_read(format!("read:{given}"), BIND_DIR_TIMEOUT, move || {
            crate::attach::lstat(&stored)
        })
        .await
        .flatten();
    }
    check
}

/// How long reading where a binding session runs may take.
const BIND_DIR_TIMEOUT: Duration = Duration::from_secs(2);

/// Blocking reads of transcripts and other files at once, overall.
const MAX_READS: usize = 8;
static READ_SLOTS: std::sync::LazyLock<Arc<tokio::sync::Semaphore>> =
    std::sync::LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(MAX_READS)));
/// One read at a time of each file, for each kind of read.
type ReadKeys = Mutex<std::collections::HashMap<String, Arc<tokio::sync::Mutex<()>>>>;
static READ_KEYS: std::sync::LazyLock<ReadKeys> = std::sync::LazyLock::new(Default::default);

/// Runs blocking read `f` off the engine lock within `limit`: one at a time per `key`, and
/// at most `MAX_READS` overall. A read that times out keeps running and holds its slots,
/// so the reads after it wait for them (within their own limit) rather than piling up in
/// the blocking pool. `None` when it didn't finish in time.
async fn bounded_read<T: Send + 'static>(
    key: String,
    limit: Duration,
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let deadline = tokio::time::Instant::now() + limit;
    let one = {
        let mut keys = READ_KEYS.lock().unwrap_or_else(|e| e.into_inner());
        // Keys no read holds or waits for.
        keys.retain(|_, m| Arc::strong_count(m) > 1);
        keys.entry(key).or_default().clone()
    };
    let held = tokio::time::timeout_at(deadline, one.lock_owned())
        .await
        .ok()?;
    let slot = tokio::time::timeout_at(deadline, READ_SLOTS.clone().acquire_owned())
        .await
        .ok()?
        .ok()?;
    let work = tokio::task::spawn_blocking(move || {
        let _held = held;
        let _slot = slot;
        f()
    });
    tokio::time::timeout_at(deadline, work).await.ok()?.ok()
}

/// Keeps image work waiting while held.
#[cfg(test)]
pub(crate) struct HeldImageWork(#[allow(dead_code)] tokio::sync::OwnedSemaphorePermit);

#[cfg(test)]
impl HeldImageWork {
    pub(crate) async fn new() -> Self {
        Self(IMAGE_SLOTS.clone().acquire_many_owned(2).await.unwrap())
    }

    /// Whether any waits for it.
    pub(crate) fn waiting(&self) -> bool {
        // Held by the static and here.
        Arc::strong_count(&IMAGE_SLOTS) > 2
    }
}

/// Keeps the reads of `key` waiting while it is held, as a slow one before them would.
#[cfg(test)]
pub(crate) struct HeldReads {
    key: Arc<tokio::sync::Mutex<()>>,
    _held: tokio::sync::OwnedMutexGuard<()>,
}

#[cfg(test)]
impl HeldReads {
    pub(crate) async fn new(key: &str) -> Self {
        let key = {
            let mut keys = READ_KEYS.lock().unwrap_or_else(|e| e.into_inner());
            keys.entry(key.to_owned()).or_default().clone()
        };
        Self {
            _held: key.clone().lock_owned().await,
            key,
        }
    }

    /// Whether a read waits for it.
    pub(crate) fn waiting(&self) -> bool {
        // Held here twice, and by the table.
        Arc::strong_count(&self.key) > 3
    }
}

/// Reads the transcript a hook needs, off the engine lock and bounded in time (a read
/// that doesn't finish, or can't start, mirrors nothing this time).
async fn read_transcript(
    want: Option<crate::transcript::Want>,
) -> Option<crate::transcript::Reading> {
    let want = want?;
    let key = format!("transcript:{}", want.path);
    bounded_read(key, TRANSCRIPT_TIMEOUT, move || want.read()).await
}

/// How often the transcript of a turn that runs is read between its hooks.
const TAIL_EVERY: Duration = Duration::from_millis(1500);

/// Reads the transcripts of the turns that run between their hooks, so that text the agent
/// writes reaches devices before its next hook (docs/spec/02-agent-adapters.md, "Transcript
/// tail"). One read at a time, each as a hook's is made (off the engine lock, within the same
/// limit, one at a time per file); a read finds nothing new without reading more than the
/// file's length. Asleep while no turn runs.
pub async fn follow_transcripts(engine: SharedEngine) {
    let mut changes = lock(&engine).watch_tails();
    loop {
        changes.borrow_and_update();
        // First what was said before, then what follows.
        let unread = lock(&engine).at_mac_unread();
        for (sid, run, want) in unread {
            let key = format!("transcript:{}", want.path);
            let read = want.clone();
            let read = bounded_read(key, TRANSCRIPT_TIMEOUT, move || read.read()).await;
            lock(&engine).caught_up(&sid, run, want, read);
        }
        let models = lock(&engine).models_wanted();
        for (sid, path, id) in models {
            let key = format!("transcript:{path}");
            let read = move || crate::transcript::last_model(&path, &id);
            let model = bounded_read(key, TRANSCRIPT_TIMEOUT, read).await;
            lock(&engine).model_read(&sid, model);
        }
        // Asked at once: while either has something, no change is told (`Engine::commit`).
        let (wants, unread) = {
            let mut e = lock(&engine);
            let unread = !e.at_mac_unread().is_empty() || !e.models_wanted().is_empty();
            (e.tails_wanted(), unread)
        };
        if wants.is_empty() && !unread {
            if changes.changed().await.is_err() {
                return;
            }
            continue;
        }
        for (sid, want) in wants {
            let key = format!("transcript:{}", want.path);
            let mac = want.mac;
            if let Some(tail) = bounded_read(key, TRANSCRIPT_TIMEOUT, move || want.read()).await {
                apply_read(&engine, &sid, tail).await;
            }
            if mac {
                // Whether what is said there knows of what the daemon's process said.
                crate::owned::look_back(&engine, &sid, false).await;
            }
        }
        tokio::time::sleep(TAIL_EVERY).await;
    }
}

/// The most images taken from one read of what a conversation at the Mac wrote.
const MAC_IMAGES: usize = 8;

/// Applies a read of a transcript, with the images in it read first.
async fn apply_read(engine: &SharedEngine, sid: &str, tail: crate::transcript::Tail) {
    let images = mac_images(engine, &tail).await;
    let unused = {
        let mut e = lock(engine);
        e.set_mac_images(images);
        e.apply_tail(sid, tail, std::time::Instant::now());
        e.take_unused_images()
    };
    remove_images(engine, unused).await;
}

/// Copies of the images in the results of tools called at the Mac, by the call.
async fn mac_images(
    engine: &SharedEngine,
    tail: &crate::transcript::Tail,
) -> std::collections::HashMap<String, crate::engine::ImageRead> {
    use crate::transcript::{MacItem, TailFound};
    let mut out = std::collections::HashMap::new();
    let TailFound::Mac { items, .. } = &tail.found else {
        return out;
    };
    let images = items.iter().filter_map(|i| match i {
        MacItem::Result {
            id, image: Some(i), ..
        } => Some((id.clone(), i.clone())),
        _ => None,
    });
    for (id, data) in images.take(MAC_IMAGES) {
        if out.contains_key(&id) {
            continue;
        }
        let Some((dir, dir_id)) = lock(engine).read_check_dir() else {
            break;
        };
        let source = crate::engine::ImageSource::Inline(data);
        out.insert(id, agent_image(source, dir, dir_id).await);
    }
    out
}

async fn remove_images(engine: &SharedEngine, files: Vec<String>) {
    let dir = lock(engine).attachments_dir();
    if let Some(dir) = dir.filter(|_| !files.is_empty()) {
        let _ =
            tokio::task::spawn_blocking(move || crate::attach::remove_files(&dir, &files)).await;
    }
}

/// The most reads that catch up a conversation closed at the Mac (`drain_mac_tail`): each
/// reads up to the tail's limit, so a long reply written since the last read is read in a
/// few.
const MAC_DRAIN_READS: usize = 4;

/// Reads conversation `sid`'s transcript to its end once more as it is seen closed at the
/// Mac, and mirrors what was written there since the last read, before what was queued
/// meanwhile starts the daemon's process (docs/spec/02-agent-adapters.md#mirroring). Each
/// read is off the engine lock and bounded as the tail's are.
pub(crate) async fn drain_mac_tail(engine: &SharedEngine, sid: &str) {
    drain(engine, sid).await;
    crate::owned::look_back(engine, sid, false).await;
}

async fn drain(engine: &SharedEngine, sid: &str) {
    for _ in 0..MAC_DRAIN_READS {
        let Some(want) = lock(engine).mac_tail_wanted(sid) else {
            return;
        };
        let key = format!("transcript:{}", want.path);
        let Some(tail) = bounded_read(key, TRANSCRIPT_TIMEOUT, move || want.read()).await else {
            return;
        };
        let images = mac_images(engine, &tail).await;
        let (more, unused) = {
            let mut e = lock(engine);
            e.set_mac_images(images);
            let more = apply_drained(&mut e, sid, tail);
            (more, e.take_unused_images())
        };
        remove_images(engine, unused).await;
        if !more {
            return;
        }
    }
}

/// Applies one read of `drain_mac_tail`, and says whether another is needed: there was more
/// than one read takes, or the periodic read moved on from where this one began meanwhile,
/// so that this one is dropped and what it found past there is still to be read.
pub(crate) fn apply_drained(engine: &mut Engine, sid: &str, tail: crate::transcript::Tail) -> bool {
    let more = matches!(
        tail.found,
        crate::transcript::TailFound::Mac { whole: false, .. }
    );
    let stale = engine
        .mac_tail_wanted(sid)
        .is_some_and(|w| w.offset != tail.offset);
    engine.apply_tail(sid, tail, std::time::Instant::now());
    more || stale
}

async fn handle(
    stream: UnixStream,
    token: Option<AuditToken>,
    engine: SharedEngine,
    services: Services,
) -> anyhow::Result<()> {
    // The process at the other end: a hand-off to a terminal is kept while it lives.
    let peer_pid = stream
        .peer_cred()
        .ok()
        .and_then(|c| c.pid())
        .and_then(|p| u32::try_from(p).ok());
    let (rd, mut wr) = stream.into_split();
    let mut lines = Lines::new(rd);
    let Some(first) = timeout(FIRST_LINE_TIMEOUT, lines.next())
        .await
        .context("no request")??
    else {
        return Ok(());
    };
    let request: LocalRequest = match serde_json::from_str(&first) {
        Ok(r) => r,
        Err(e) => {
            let _ = write_json(&mut wr, &failed(format!("bad request: {e}"))).await;
            return Err(e).context("bad request");
        }
    };
    let access = request.access();
    if access == Access::App {
        let check = services.peers.clone();
        let pairing = matches!(
            request,
            LocalRequest::Pair | LocalRequest::PairConfirm { .. }
        );
        // The code signature lookups may read the peer's files.
        let verdict = tokio::task::spawn_blocking(move || {
            admit(&check, access, pairing, |requirement| match &token {
                Some(t) => crate::codesign::satisfies(t, requirement),
                None => Err("the peer's audit token can't be read".into()),
            })
        })
        .await
        .unwrap_or_else(|e| Err(format!("the peer check failed: {e}")));
        if let Err(why) = verdict {
            write_json(&mut wr, &request.refusal(why)).await?;
            return Ok(());
        }
    }
    match request {
        // Nothing of it is read, and the engine isn't asked.
        LocalRequest::Hook {} => {
            let reply = LocalReply::Result {
                output: None,
                message: None,
            };
            write_json(&mut wr, &reply).await?;
            Ok(())
        }
        LocalRequest::Cli { cmd, args } => {
            let reply = if cmd.starts_with("devices.") {
                devices_cli(&engine, &services, &cmd, &args)
            } else if cmd.starts_with("resume.") {
                resume_cli(&engine, &cmd, &args, peer_pid).await
            } else if cmd == "local" {
                match &services.local {
                    Some(l) => LocalReply::Result {
                        output: Some(json!({"port": l.port()})),
                        message: Some(format!("local path on TCP port {}", l.port())),
                    },
                    None => failed("the local path is not running"),
                }
            } else {
                let plugins = installed_plugins(&engine, &cmd).await;
                cli(&engine, &services, &cmd, &args, &plugins)
            };
            write_json(&mut wr, &reply).await?;
            Ok(())
        }
        LocalRequest::App { cmd, .. } if cmd == "codex.resident" => {
            write_json(&mut wr, &codex_resident(&engine).await).await?;
            Ok(())
        }
        LocalRequest::App { cmd, .. } => {
            let plugins = installed_plugins(&engine, &cmd).await;
            let reply = app(&engine, &services, &cmd, &plugins);
            write_json(&mut wr, &reply).await?;
            Ok(())
        }
        LocalRequest::Pair => pair(&services, &mut lines, &mut wr).await,
        LocalRequest::PairConfirm { .. } => Ok(()),
        #[cfg(feature = "dev-client")]
        LocalRequest::Client { device } => {
            std::hint::black_box(DEV_CLIENT_BUILD);
            let device = device.unwrap_or_else(|| "dev-client".to_owned());
            client(engine, device, lines, wr).await
        }
    }
}

/// Runs what a driver reports of a process or thread the daemon runs (`owned.rs`,
/// `owned/codex.rs`), in the shape of the agent's hook of that name: what it needs read off
/// the lock, then the engine.
pub(crate) async fn run_hook(
    engine: &SharedEngine,
    agent: Agent,
    event: String,
    mut input: Value,
) -> HookReply {
    let engine = engine.clone();
    // In which turn it was reported, before anything is read for it.
    let turn_gen = lock(&engine).hook_turn_gen(agent, &input);
    // An image in a tool's result, for `image_wanted`, unless the driver found one.
    let image = (event == "PostToolUse" && input.get("denrei_image").is_none())
        .then(|| input.get("tool_response"))
        .flatten()
        .and_then(crate::attach::image_block_data)
        .map(str::to_owned);
    if let (Some(data), Some(input)) = (image, input.as_object_mut()) {
        input.insert("denrei_image".into(), Value::String(data));
    }
    let EditReads {
        diff,
        diff_token,
        base,
    } = edit_reads(&engine, agent, &event, &input).await;
    let (want_transcript, want_image, attachments) = {
        let mut e = lock(&engine);
        (
            e.transcript_wanted(agent, &input),
            e.image_wanted(agent, &event, &input),
            e.read_check_dir(),
        )
    };
    let transcript = read_transcript(want_transcript).await;
    // A tool that reads a file: which file it is (denrei's attachments are their
    // session's alone).
    let read_check = match (Engine::read_check_wanted(&event, &input), &attachments) {
        (Some((given, cwd)), Some((dir, dir_id))) => {
            Some(read_check(&engine, given, cwd, dir.clone(), *dir_id).await)
        }
        _ => None,
    };
    // An image the tool read or returned: a copy made and written off the lock.
    let image = match (want_image, attachments) {
        (Some(source), Some((dir, dir_id))) => Some(agent_image(source, dir, dir_id).await),
        _ => None,
    };
    let (reply, unused) = {
        let mut e = lock(&engine);
        e.set_hook_read(read_check);
        e.set_hook_image(image);
        let reply = e.hook(HookCall {
            agent,
            event,
            input,
            diff,
            diff_token,
            transcript,
            turn_gen,
            base,
        });
        e.set_hook_read(None);
        let unused = e.take_unused_image().zip(e.attachments_dir());
        (reply, unused)
    };
    if let Some((file, dir)) = unused {
        let _ = tokio::task::spawn_blocking(move || {
            crate::attach::remove_files(&dir, &[file]);
        })
        .await;
    }
    reply
}

fn failed(message: impl Into<String>) -> LocalReply {
    let message = message.into();
    LocalReply::Result {
        output: Some(json!({"error": message})),
        message: Some(message),
    }
}

/// How long `resume.release` waits for the daemon's process to be gone: it exits in a
/// fraction of a second when idle, and the watcher looks again every 2 seconds after a
/// restart. Shorter than the hand-off is kept while it ends (`engine::mac::HANDOFF_ENDING`).
const RESUME_WAIT: Duration = Duration::from_secs(15);
const RESUME_POLL: Duration = Duration::from_millis(100);
/// How long a request of the Mac's may take to read Claude Code's session records and find
/// the agents' commands, off the engine lock: what isn't read by then reads as unreadable.
const MAC_SCAN_TIMEOUT: Duration = Duration::from_secs(2);
/// How long `resume.list` may take to read titles in transcripts, beside that: the
/// conversations whose title isn't read by then are listed without.
const MAC_TITLES_TIMEOUT: Duration = Duration::from_secs(2);

/// `resume.list`, with what it reads read off the lock first.
async fn mac_list(engine: &SharedEngine) -> Result<Vec<crate::engine::MacConversation>, String> {
    let untitled = lock(engine).mac_untitled();
    let titles = async {
        if untitled.is_empty() {
            return Default::default();
        }
        // It stops by itself before the time runs out, with the titles it has.
        let until = std::time::Instant::now() + MAC_TITLES_TIMEOUT.mul_f32(0.7);
        bounded_read("mac:titles".into(), MAC_TITLES_TIMEOUT, move || {
            untitled.read(until)
        })
        .await
        .unwrap_or_default()
    };
    let (seen, titles) = tokio::join!(mac_seen(engine), titles);
    lock(engine).mac_conversations(&seen, titles)
}

/// Reads what a request of the Mac's needs off the engine lock (`Engine::mac_scan`).
async fn mac_seen(engine: &SharedEngine) -> crate::engine::MacSeen {
    let scan = lock(engine).mac_scan();
    bounded_read("mac:scan".into(), MAC_SCAN_TIMEOUT, move || scan.read())
        .await
        .unwrap_or_default()
}

/// `resume.list` and `resume.release`: the conversations devices started or resumed, and
/// handing one to a terminal at the Mac (`denrei resume`, denrei for Mac's menu). `peer`:
/// the pid of the process that asks, which a hand-off is kept for.
async fn resume_cli(
    engine: &SharedEngine,
    cmd: &str,
    args: &Value,
    peer: Option<u32>,
) -> LocalReply {
    let reply = |r: crate::engine::MacRelease| LocalReply::Result {
        message: r.message.clone(),
        output: Some(serde_json::to_value(&r).unwrap_or_default()),
    };
    match cmd {
        "resume.list" => match mac_list(engine).await {
            Ok(list) => LocalReply::Result {
                output: Some(json!({"conversations": list})),
                message: None,
            },
            Err(e) => failed(e),
        },
        "resume.release" => {
            let Some(key) = args.get("session").and_then(Value::as_str) else {
                return failed("resume.release needs a session");
            };
            // An interrupt names the turn it was asked for, so it never stops another.
            // What runs in the background is named the same way.
            let interrupt = args
                .get("interrupt_turn")
                .and_then(Value::as_i64)
                .map(|turn| crate::engine::Interrupt {
                    turn,
                    background: args
                        .get("interrupt_background")
                        .and_then(Value::as_array)
                        .map(|l| {
                            l.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_owned)
                                .collect()
                        })
                        .unwrap_or_default(),
                });
            let deadline = tokio::time::Instant::now() + RESUME_WAIT;
            // By its start time too, so that the pid given to another process later doesn't
            // keep the conversation.
            let holder = peer.and_then(|pid| match crate::launch::proc_lookup(pid) {
                crate::launch::Lookup::Found { start } => Some((pid, start)),
                _ => None,
            });
            // Let go of once; then only looked at until the process is gone.
            let seen = mac_seen(engine).await;
            let r = match lock(engine).mac_release(key, interrupt, holder, &seen) {
                Ok(r) => r,
                Err(e) => return failed(e),
            };
            let sid = r.session.clone();
            if r.state != "releasing" {
                return reply(r);
            }
            loop {
                tokio::time::sleep(RESUME_POLL).await;
                let seen = mac_seen(engine).await;
                let r = match lock(engine).mac_handoff_poll(&sid, &seen) {
                    Ok(r) => r,
                    Err(e) => return failed(e),
                };
                if r.state != "releasing" {
                    return reply(r);
                }
                if tokio::time::Instant::now() >= deadline {
                    lock(engine).mac_handoff_cancel(&sid);
                    return reply(r);
                }
            }
        }
        other => failed(format!("unknown command: {other}")),
    }
}

fn devices_cli(engine: &SharedEngine, services: &Services, cmd: &str, args: &Value) -> LocalReply {
    let arg = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or_default();
    let mut e = lock(engine);
    let result = match cmd {
        "devices.list" => e.devices().map(|list| {
            let mut text = String::new();
            for d in list.iter().filter(|d| {
                d.revoked_at.is_none() || args.get("all").and_then(Value::as_bool) == Some(true)
            }) {
                let seen = d
                    .last_seen_at
                    .map(|t| format!("last seen {}", crate::util::ago(t)))
                    .unwrap_or_else(|| "never connected".into());
                text.push_str(&format!(
                    "{}  {}  {}  {}{}\n",
                    crate::util::printable(&d.name),
                    crate::util::printable(&d.model),
                    d.id,
                    seen,
                    if d.revoked_at.is_some() {
                        "  (revoked)"
                    } else {
                        ""
                    }
                ));
            }
            if text.is_empty() {
                text.push_str("no paired devices; run denrei pair\n");
            }
            LocalReply::Result {
                output: Some(json!({"devices": list.iter().map(|d| json!({
                    "id": d.id, "name": d.name, "model": d.model, "added_at": d.added_at,
                    "revoked": d.revoked_at.is_some(), "last_seen_at": d.last_seen_at,
                })).collect::<Vec<_>>()})),
                message: Some(text),
            }
        }),
        "devices.revoke" => e
            .find_device(arg("device"))
            .and_then(|d| {
                // Its pairing answer is being written: revoked once that settles, not meanwhile.
                if services.pairing.is_staged(&d.id) {
                    bail!(
                        "{} is being paired right now; try again in a moment",
                        crate::util::printable(&d.name)
                    )
                }
                e.revoke(d)
            })
            .map(|d| LocalReply::Result {
                output: Some(json!({"revoked": d.id})),
                message: Some(format!("revoked {}", crate::util::printable(&d.name))),
            }),
        "devices.rename" => {
            e.rename_device(arg("device"), arg("name"))
                .map(|()| LocalReply::Result {
                    output: Some(json!({})),
                    message: Some(format!(
                        "renamed to {}",
                        crate::util::printable(arg("name").trim())
                    )),
                })
        }
        other => Ok(failed(format!("unknown command: {other}"))),
    };
    // A revocation ended what the device had open, through the engine's cut-off
    // (`cut_off`), with the engine locked.
    match result {
        Ok(reply) => reply,
        Err(e) => failed(format!("{e:#}")),
    }
}

/// What ends a revoked device's connections, channels and internet attempts, for
/// [`crate::engine::Engine::set_cut_off`]. Runs with the engine locked: a connection that
/// passed its device check before the revocation is registered by now (see
/// `link::Register`).
pub fn cut_off(
    local: Option<LocalHandle>,
    internet: Option<crate::internet::WeakInternet>,
    channels: crate::channels::Channels,
) -> crate::engine::CutOff {
    Arc::new(move |id: &str| {
        if let Some(local) = &local {
            local.disconnect(id);
            // The discovery key was replaced.
            local.retag();
        }
        if let Some(internet) = internet.as_ref().and_then(|i| i.upgrade()) {
            internet.revoke(id);
        }
        channels.end_device(id);
    })
}

/// `denrei pair`: opens a ticket, shows the link, and passes on the confirmation.
async fn pair(
    services: &Services,
    lines: &mut Lines,
    wr: &mut OwnedWriteHalf,
) -> anyhow::Result<()> {
    let (Some(_), Some(keys)) = (&services.local, &services.keys) else {
        let message = if services.keys.is_none() {
            Text::no_host_keys()
        } else {
            Text::local_path_down()
        };
        write_json(wr, &LocalReply::pair_done(false, message)).await?;
        return Ok(());
    };
    let (ticket, mut events) = services.pairing.open();
    // With the relay, devices can also pair over the internet path.
    let over_internet = services
        .internet
        .as_ref()
        .is_some_and(crate::internet::Internet::pairs_over_internet);
    let grant = services
        .relay
        .as_ref()
        .filter(|_| over_internet)
        .and_then(|r| r.pairing_grant(&ticket, crate::pairing::TICKET_TTL));
    let link = crate::pairing::link(
        &keys.id_text(),
        &keys.public(),
        &keys.box_public(),
        &ticket,
        grant.as_ref(),
    );
    let shown = LocalReply::PairTicket {
        link,
        expires_in: crate::pairing::TICKET_TTL.as_secs(),
    };
    let result = match write_json(wr, &shown).await {
        Ok(()) => pair_wait(wr, lines, &mut events, &services.pairing, &ticket).await,
        Err(e) => Err(e.into()),
    };
    // However the terminal's wait ended: an unclaimed ticket is dropped, and a pairing in
    // progress is told to stop (it closes the ticket itself, after answering the device).
    services.pairing.cancel(&ticket);
    result
}

async fn pair_wait(
    wr: &mut OwnedWriteHalf,
    lines: &mut Lines,
    events: &mut tokio::sync::mpsc::Receiver<PairEvent>,
    pairing: &Pairing,
    ticket: &[u8; 32],
) -> anyhow::Result<()> {
    // Until the ticket expires; then only while a device that claimed it is still pairing.
    let mut deadline = pairing
        .expiry(ticket)
        .map_or_else(tokio::time::Instant::now, tokio::time::Instant::from_std);
    // Where the user's answers go, once a device is to be confirmed. The user may confirm
    // and then cancel while the device hasn't confirmed; the device's pairing task bounds
    // the wait and reports the end.
    let mut reply: Option<tokio::sync::watch::Sender<Option<bool>>> = None;
    loop {
        tokio::select! {
            ev = events.recv() => match ev {
                Some(PairEvent::Candidate { name, model, words, reply: answer }) => {
                    write_json(wr, &LocalReply::PairCandidate { name, model, words: words.to_vec() }).await?;
                    reply = Some(answer);
                }
                Some(PairEvent::Done { ok, message }) => {
                    write_json(wr, &LocalReply::pair_done(ok, message)).await?;
                    return Ok(());
                }
                None => return Ok(()),
            },
            line = lines.next() => match line {
                Ok(Some(line)) => {
                    if let (Ok(LocalRequest::PairConfirm { ok }), Some(reply)) =
                        (serde_json::from_str::<LocalRequest>(&line), &reply)
                    {
                        // A later answer replaces an earlier one only while the pairing waits.
                        let _ = reply.send(Some(ok));
                    }
                }
                // `denrei pair` was interrupted.
                _ => return Ok(()),
            },
            () = tokio::time::sleep_until(deadline) => {
                if pairing.is_claimed(ticket) {
                    // The device's pairing task bounds its own steps and reports the end.
                    deadline = tokio::time::Instant::now() + crate::pairing::DECISION_TIMEOUT;
                    continue;
                }
                // The attempt is over. An outcome that arrived meanwhile wins over the
                // expiry (a candidate before it no longer needs an answer).
                while let Ok(ev) = events.try_recv() {
                    if let PairEvent::Done { ok, message } = ev {
                        write_json(wr, &LocalReply::pair_done(ok, message)).await?;
                        return Ok(());
                    }
                }
                write_json(wr, &LocalReply::pair_done(false, Text::ticket_expired())).await?;
                return Ok(());
            }
        }
    }
}

/// How long looking for denrei's plugins in the agents' files may take.
const PLUGINS_TIMEOUT: Duration = Duration::from_secs(1);

/// For a `status` request, denrei's agent plugins that are still installed, read off the
/// engine lock; none for any other.
async fn installed_plugins(engine: &SharedEngine, cmd: &str) -> Vec<crate::plugins::Installed> {
    if cmd != "status" {
        return Vec::new();
    }
    let loc = lock(engine).launch_locations();
    bounded_read("plugins".into(), PLUGINS_TIMEOUT, move || {
        crate::plugins::installed(&loc)
    })
    .await
    .unwrap_or_default()
}

/// `codex.resident`: the control socket of the user's resident Codex app-server, started if it
/// doesn't run, for the ChatGPT app to be opened on it
/// (docs/spec/08-setup-and-operations.md#one-codex-for-the-chatgpt-app-too).
async fn codex_resident(engine: &SharedEngine) -> LocalReply {
    let (loc, bins) = {
        let e = lock(engine);
        (e.launch_locations(), e.launch_bins())
    };
    let Some(bin) = bins.and_then(|b| b.get(Agent::Codex)) else {
        return failed(denrei_proto::Text::command_not_found("codex").to_string());
    };
    if let Err(why) = crate::launch::codex::start_local(&bin, &loc.home.to_string_lossy()).await {
        return failed(why.to_string());
    }
    let socket = loc
        .codex
        .join("app-server-control")
        .join("app-server-control.sock");
    if let Err(e) = UnixStream::connect(&socket).await {
        return failed(format!("no app-server on {}: {e}", socket.display()));
    }
    LocalReply::Result {
        output: Some(json!({"socket": socket.to_string_lossy()})),
        message: None,
    }
}

/// Requests from the Mac app. Each is answered at once. `plugins`: for `status`
/// (`installed_plugins`).
fn app(
    engine: &SharedEngine,
    services: &Services,
    cmd: &str,
    plugins: &[crate::plugins::Installed],
) -> LocalReply {
    match cmd {
        "status" => {
            let (devices, outdated, continued) = {
                let e = lock(engine);
                let devices = e
                    .devices()
                    .map(|d| d.iter().filter(|d| d.revoked_at.is_none()).count())
                    .unwrap_or(0);
                // Paired devices whose last channel was refused for its revisions.
                let outdated: Vec<Value> = e
                    .outdated_devices()
                    .into_iter()
                    .map(|(name, too_old)| json!({"device": name, "too_old": too_old}))
                    .collect();
                (devices, outdated, e.continued())
            };
            LocalReply::Result {
                output: Some(json!({
                    "version": env!("CARGO_PKG_VERSION"),
                    "local": services.local.as_ref().map(|l| json!({"port": l.port()})),
                    "devices": devices,
                    "outdated": outdated,
                    "continued": continued,
                    "installed_plugins": plugins,
                    "pairing": services.pairing.is_open(),
                    "relay": serde_json::to_value(relay_status(engine, services)).unwrap_or_default(),
                    "internet": serde_json::to_value(internet_status(engine, services)).unwrap_or_default(),
                })),
                message: None,
            }
        }
        other => failed(format!("unknown command: {other}")),
    }
}

/// Why the internet path and the relay are off when the configuration says so.
const LOCAL_ONLY: &str = "local network only";
/// Why there is no relay when the configuration doesn't name a gateway and the Mac app
/// gave none.
const NO_GATEWAY: &str = "no relay gateway";

/// The relay's state, or why there is none.
fn relay_status(engine: &SharedEngine, services: &Services) -> crate::relay::RelayStatus {
    match &services.relay {
        Some(r) => r.status(),
        None => crate::relay::RelayStatus::Off {
            reason: if services.keys.is_none() {
                "this Mac has no host keys"
            } else if !lock(engine).config().transport.internet {
                LOCAL_ONLY
            } else {
                NO_GATEWAY
            }
            .into(),
        },
    }
}

/// The internet path's state, or why it doesn't run.
fn internet_status(engine: &SharedEngine, services: &Services) -> crate::internet::InternetStatus {
    match &services.internet {
        Some(i) => i.status(),
        None => crate::internet::InternetStatus {
            enabled: false,
            reason: Some(
                if services.keys.is_none() {
                    "this Mac has no host keys"
                } else if !lock(engine).config().transport.internet {
                    LOCAL_ONLY
                } else {
                    NO_GATEWAY
                }
                .into(),
            ),
            attempts: 0,
            pairing: false,
            last: None,
            no_address: false,
        },
    }
}

fn cli(
    engine: &SharedEngine,
    services: &Services,
    cmd: &str,
    args: &Value,
    plugins: &[crate::plugins::Installed],
) -> LocalReply {
    if cmd == "internet" {
        let status = internet_status(engine, services);
        return LocalReply::Result {
            message: Some(status.to_string()),
            output: Some(serde_json::to_value(status).unwrap_or_default()),
        };
    }
    let mut e = lock(engine);
    match cmd {
        "ping" => LocalReply::Result {
            output: Some(json!({
                "version": env!("CARGO_PKG_VERSION"),
                "peers": {
                    "check": match *services.peers {
                        PeerCheck::Off => "off",
                        PeerCheck::Required { .. } => "app",
                        PeerCheck::Unavailable(_) => "unavailable",
                    },
                    "detail": services.peers.describe(),
                },
            })),
            message: None,
        },
        "status" => {
            let sessions = e.summaries();
            let mut text = format!(
                "denrei daemon {} · devices connected: {}\n",
                env!("CARGO_PKG_VERSION"),
                e.clients()
            );
            let outdated = e.outdated_devices();
            // The relay's status locks the engine itself.
            drop(e);
            let relay = relay_status(engine, services);
            text.push_str(&format!("relay: {relay}\n"));
            for (name, too_old) in &outdated {
                text.push_str(&format!("{}\n", too_old.describe(name)));
            }
            for p in plugins {
                text.push_str(&format!("{}: {}\n", p.name(), p.describe()));
            }
            let internet = internet_status(engine, services);
            text.push_str(&format!("internet path: {internet}\n"));
            if sessions.is_empty() {
                text.push_str("no sessions\n");
            }
            for s in &sessions {
                text.push_str(&format!(
                    "{} {} {:?} turn={:?} queue={} {}{}\n",
                    if s.rc { "open " } else { "ended" },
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
                output: Some(json!({
                    "sessions": sessions, "relay": relay, "internet": internet,
                    "outdated": outdated.iter()
                        .map(|(name, too_old)| json!({"device": name, "too_old": too_old}))
                        .collect::<Vec<_>>(),
                    "installed_plugins": plugins,
                })),
                message: Some(text),
            }
        }
        // `denrei end`: one session, or every one when that is said (`--all`). The `denrei off`
        // of denrei up to 0.1.4 without a session names none and doesn't say so: refused.
        "off" => {
            let target = match (args.get("session"), args.get("all")) {
                (Some(Value::String(s)), None | Some(Value::Null | Value::Bool(false)))
                    if !s.is_empty() =>
                {
                    Some(s.as_str())
                }
                (None | Some(Value::Null), Some(Value::Bool(true))) => None,
                _ => {
                    return failed(
                        "nothing was ended: name a session (`denrei end <session>`, with an id from \
                         `denrei status`), or end every one with `denrei end --all`",
                    );
                }
            };
            let ids = e.cli_end(target);
            // A Codex session ends once Codex has ended what it ran.
            let (ending, ended): (Vec<&str>, Vec<&str>) =
                ids.iter().map(String::as_str).partition(|id| e.ending(id));
            let message = if !ids.is_empty() {
                [("ended", ended), ("ending", ending)]
                    .into_iter()
                    .filter(|(_, ids)| !ids.is_empty())
                    .map(|(what, ids)| format!("{what}: {}", ids.join(", ")))
                    .collect::<Vec<_>>()
                    .join("; ")
            } else if target.is_some() {
                "no open session matched".to_owned()
            } else {
                "no session is open".to_owned()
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

/// One client connection: the local dev client's socket, or an encrypted channel to a
/// device. Both carry the same JSON messages.
pub trait ClientIo: Send {
    /// The next message, or `None` when the client went away. Must be cancel-safe.
    fn recv(&mut self) -> impl std::future::Future<Output = anyhow::Result<Option<String>>> + Send;
    /// Keeps the client's channel going while no message is taken from it: what it sends is
    /// taken in and acknowledged, up to the channel's limit, and kept for `recv`. Resolves
    /// only once the channel is over. Must be cancel-safe. A local client's socket is just
    /// not read meanwhile.
    fn idle(&mut self) -> impl std::future::Future<Output = anyhow::Result<()>> + Send {
        std::future::pending()
    }
    fn send(
        &mut self,
        msg: &ServerMessage,
    ) -> impl std::future::Future<Output = anyhow::Result<()>> + Send;
    /// For a channel that can move to another transport: counts the moves.
    fn resumptions(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
        None
    }
    /// Sends `msg` and runs `then` once the client has it: for a device channel, once the
    /// device acknowledged it. If it never does (the channel ends first), `then` is dropped
    /// without running.
    fn send_then(
        &mut self,
        msg: &ServerMessage,
        then: Box<dyn FnOnce() + Send>,
    ) -> impl std::future::Future<Output = anyhow::Result<()>> + Send;
}

#[cfg(any(test, feature = "dev-client"))]
struct LocalIo {
    lines: Lines,
    wr: OwnedWriteHalf,
}

#[cfg(any(test, feature = "dev-client"))]
impl ClientIo for LocalIo {
    async fn recv(&mut self) -> anyhow::Result<Option<String>> {
        Ok(self.lines.next().await?)
    }

    async fn send(&mut self, msg: &ServerMessage) -> anyhow::Result<()> {
        Ok(write_json(&mut self.wr, msg).await?)
    }

    async fn send_then(
        &mut self,
        msg: &ServerMessage,
        then: Box<dyn FnOnce() + Send>,
    ) -> anyhow::Result<()> {
        write_json(&mut self.wr, msg).await?;
        then();
        Ok(())
    }
}

/// Sends the logged events of one session after its cursor, a page at a time, without
/// holding the engine while writing.
async fn replay<I: ClientIo>(
    engine: &SharedEngine,
    client: &mut Client,
    io: &mut I,
    cursors: &mut BTreeMap<String, i64>,
    sid: &str,
    upto: Option<i64>,
) -> anyhow::Result<()> {
    // Bounded: events written meanwhile arrive on the live stream. After `welcome`, the
    // bound is taken with it, so everything after the snapshot is live.
    let upto = upto.unwrap_or_else(|| lock(engine).last_seq(sid));
    loop {
        let after = cursors.get(sid).copied().unwrap_or(0);
        if after >= upto {
            return Ok(());
        }
        let page = lock(engine).events_page(sid, after);
        if page.is_empty() {
            return Ok(());
        }
        for ev in page {
            if ev.seq > upto {
                return Ok(());
            }
            if !client.authorized(&lock(engine)) {
                bail!("the device was revoked");
            }
            let cursor = cursors.entry(ev.s.clone()).or_insert(0);
            if ev.seq > *cursor {
                *cursor = ev.seq;
                io.send(&ServerMessage::Event(ev)).await?;
            }
        }
    }
}

/// An open channel, counted in the engine while it lasts.
struct ClientGuard(SharedEngine, u64);

impl Drop for ClientGuard {
    fn drop(&mut self) {
        lock(&self.0).channel_closed(self.1);
    }
}

#[cfg(any(test, feature = "dev-client"))]
pub(crate) async fn client(
    engine: SharedEngine,
    device: String,
    lines: Lines,
    wr: OwnedWriteHalf,
) -> anyhow::Result<()> {
    serve_client(engine, Client::local(device), LocalIo { lines, wr }).await
}

/// Who is on the other end of a channel.
pub struct Client {
    /// Shown in events and logs.
    name: String,
    /// The paired device's id, checked before everything sent or run: a revoked device is
    /// cut off even if its connection is still open. `None` for local clients.
    paired_id: Option<String>,
    /// When that device's record was added: a channel belongs to one enrollment, so one
    /// left over from before a revocation, or from before the device paired again, stays
    /// cut off.
    enrolled_at: i64,
    /// The engine's device epoch when the device was last found authorized.
    checked: Option<u64>,
}

/// Longest `command_id` (a UUID) or `id` accepted, in characters.
const MAX_COMMAND_ID: usize = 64;

impl Client {
    #[cfg(any(test, feature = "dev-client"))]
    pub fn local(name: String) -> Self {
        Self {
            name,
            paired_id: None,
            enrolled_at: 0,
            checked: None,
        }
    }

    pub fn device(name: String, id: String, enrolled_at: i64) -> Self {
        Self {
            name,
            paired_id: Some(id),
            enrolled_at,
            checked: None,
        }
    }

    /// Whether the client may still be served: a local client, or a paired device whose
    /// enrollment is still the active one. Looked up again only after devices changed.
    pub fn authorized(&mut self, e: &Engine) -> bool {
        let Some(id) = &self.paired_id else {
            return true;
        };
        let epoch = e.device_epoch();
        if self.checked == Some(epoch) {
            return true;
        }
        let ok = e
            .active_device(id)
            .is_some_and(|d| d.added_at == self.enrolled_at);
        if ok {
            self.checked = Some(epoch);
        }
        ok
    }
}

/// The discovery key, base64url, with its epoch: messages carry the two together.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DiscoveryKey {
    key: String,
    epoch: u64,
}

/// The discovery key, as `welcome` and `host` carry it.
fn discovery_key(e: &mut Engine) -> Option<DiscoveryKey> {
    match e.discovery() {
        Ok((k, epoch)) => Some(DiscoveryKey {
            key: denrei_proto::ids::b64(&k),
            epoch,
        }),
        Err(err) => {
            tracing::warn!(error = %err, "no discovery key");
            None
        }
    }
}

/// A `host` update with the discovery key, its epoch beside it.
fn host_update(key: DiscoveryKey) -> HostUpdate {
    HostUpdate {
        discovery_epoch: Some(key.epoch),
        discovery_key: Some(key.key),
    }
}

/// Commands that launch or end launched sessions.
/// Commands whose file or process work runs off the engine lock (`offlock_command`). Their
/// results aren't stored: they change nothing when run again.
fn is_offlock_command(op: &denrei_proto::CommandOp) -> bool {
    matches!(
        op,
        denrei_proto::CommandOp::LaunchModels { .. }
            | denrei_proto::CommandOp::LaunchDefaults { .. }
            | denrei_proto::CommandOp::CommandsList { .. }
            | denrei_proto::CommandOp::SessionUnarchive { .. }
            | denrei_proto::CommandOp::AttachChunk { .. }
            | denrei_proto::CommandOp::AttachEnd { .. }
            | denrei_proto::CommandOp::AttachDiscard { .. }
            | denrei_proto::CommandOp::AttachGet { .. }
            | denrei_proto::CommandOp::FileGet { .. }
            | denrei_proto::CommandOp::VocabGet { .. }
            | denrei_proto::CommandOp::HostUsage { .. }
            | denrei_proto::CommandOp::NotifySet { .. }
    ) || crate::tasks::is_command(op)
}

/// Runs an `is_offlock_command` for `owner` (a paired device's id, or `local:<name>` for
/// a `local` client).
async fn offlock_command(
    engine: SharedEngine,
    owner: String,
    local: bool,
    cmd: denrei_proto::Command,
) -> denrei_proto::CommandResult {
    use denrei_proto::CommandOp;
    let (engine, owner, cmd) = (&engine, owner.as_str(), &cmd);
    let id = cmd.command_id.as_str();
    match &cmd.op {
        CommandOp::LaunchModels { agent } => {
            let (catalog, claude, configured) = {
                let e = lock(engine);
                if local && !e.local_launches_allowed() {
                    return launches_of_devices(id);
                }
                (e.codex_models(), e.claude_catalog(), e.claude_models())
            };
            let models = match agent {
                // Read again off the lock when it is old; none (no catalog) is an empty list.
                denrei_proto::Agent::Codex => {
                    catalog.get().await.map(|m| m.to_vec()).unwrap_or_default()
                }
                // The config's; else Claude Code's own, or denrei's list when it lists none.
                denrei_proto::Agent::Claude => match configured {
                    Some(list) => list,
                    None => claude
                        .get()
                        .await
                        .map(|m| m.to_vec())
                        .filter(|m| !m.is_empty())
                        .unwrap_or_else(crate::launch::models::claude_builtin),
                },
            };
            let data = denrei_proto::LaunchModels {
                models,
                permission_modes: crate::launch::settings::modes(*agent)
                    .iter()
                    .map(|m| (*m).to_owned())
                    .collect(),
                resume: true,
                copy: *agent == Agent::Codex,
            };
            let mut r = denrei_proto::CommandResult::ok(id, None);
            r.data = serde_json::to_value(data).ok();
            r
        }
        CommandOp::LaunchDefaults { agent, path } => {
            let (locations, bins, catalog) = {
                let e = lock(engine);
                if local && !e.local_launches_allowed() {
                    return launches_of_devices(id);
                }
                (e.launch_locations(), e.launch_bins(), e.codex_models())
            };
            let err = |code: &str, why: &str| {
                denrei_proto::CommandResult::err(id, code, Text::plain(why))
            };
            let dir = match path {
                None => "/".to_owned(),
                Some(path) => match candidate(&[*agent], path.clone(), locations).await {
                    Some(dir) => dir,
                    None => return err("not_found", "not a directory this agent was used in"),
                },
            };
            let models = match agent {
                Agent::Codex => catalog.get().await,
                Agent::Claude => None,
            };
            let Some(bins) = bins else {
                return err("unavailable", "no agent command");
            };
            match crate::launch::defaults::read(
                *agent,
                &bins,
                &dir,
                models.as_deref().map(|m| &m[..]),
            )
            .await
            {
                Ok(defaults) => {
                    let mut r = denrei_proto::CommandResult::ok(id, None);
                    r.data = Some(json!({"defaults": defaults}));
                    r
                }
                Err(why) => {
                    tracing::warn!(agent = agent.as_str(), %why, "an agent's defaults couldn't be read");
                    err("unavailable", "the agent's defaults couldn't be read")
                }
            }
        }
        CommandOp::HostUsage {} => {
            let usage = tokio::task::spawn_blocking(crate::usage::now).await;
            let Some(usage) = usage.ok().flatten() else {
                return denrei_proto::CommandResult::err(
                    id,
                    "unavailable",
                    Text::plain("the Mac's use couldn't be read"),
                );
            };
            let mut r = denrei_proto::CommandResult::ok(id, None);
            r.data = serde_json::to_value(usage).ok();
            r
        }
        CommandOp::SessionUnarchive { s } => {
            let (thread, locations, bins) = {
                let e = lock(engine);
                match e.unarchive_wanted(s) {
                    Ok(t) => (t, e.launch_locations(), e.launch_bins()),
                    Err((code, why)) => {
                        return denrei_proto::CommandResult::err(id, code, why);
                    }
                }
            };
            let archived = {
                let thread = thread.clone();
                tokio::task::spawn_blocking(move || {
                    crate::launch::history::codex_archived(&locations, &thread)
                })
                .await
                .unwrap_or(true)
            };
            // Unarchived meanwhile, at the Mac or by another device: nothing is left to do.
            if archived {
                let done = match bins.and_then(|b| b.get(Agent::Codex)) {
                    Some(bin) => crate::launch::history::codex_unarchive(&bin, &thread).await,
                    None => false,
                };
                if !done {
                    let why = Text::codex_not_unarchived();
                    return denrei_proto::CommandResult::err(id, "unavailable", why);
                }
            }
            lock(engine).codex_seen_archived(s, None, false);
            denrei_proto::CommandResult::ok(id, None)
        }
        CommandOp::CommandsList { s } => {
            let (lists, target) = {
                let e = lock(engine);
                (e.command_lists(), e.commands_target(s))
            };
            let (agent, cwd, launched) = match target {
                Ok(t) => t,
                Err(mut r) => {
                    r.command_id = id.to_owned();
                    return r;
                }
            };
            match lists.get(agent, &cwd, None).await {
                Ok(listed) => {
                    let data = denrei_proto::CommandsList {
                        commands: crate::launch::slash::offer(agent, &listed.items, launched),
                        fresh_at: listed.at,
                    };
                    let mut r = denrei_proto::CommandResult::ok(id, None);
                    r.data = serde_json::to_value(data).ok();
                    r
                }
                Err(_) => denrei_proto::CommandResult::err(
                    id,
                    "unavailable",
                    Text::commands_unavailable(),
                ),
            }
        }
        CommandOp::AttachChunk { .. } => {
            let plan = match lock(engine).attach_chunk_plan(owner, cmd) {
                Ok(p) => p,
                Err(r) => return r,
            };
            let (path, offset, data, fresh) = (
                plan.path.clone(),
                plan.offset,
                plan.data.clone(),
                plan.fresh,
            );
            let (shared, aid, token) = (engine.clone(), plan.id.clone(), plan.token);
            let written = tokio::task::spawn_blocking(move || {
                if !lock(&shared).attach_op_current(&aid, token) {
                    return Err(std::io::Error::other("given up"));
                }
                crate::attach::write_chunk(&path, offset, &data, fresh)
            })
            .await
            .unwrap_or_else(|e| Err(std::io::Error::other(e)));
            lock(engine).attach_chunk_done(id, &plan, written)
        }
        CommandOp::AttachEnd { .. } => {
            let plan = match lock(engine).attach_end_plan(owner, cmd) {
                Ok(p) => p,
                Err(r) => return r,
            };
            let (part, done, tmp, bytes, sha256, mime) = (
                plan.part.clone(),
                plan.done.clone(),
                plan.tmp.clone(),
                plan.bytes,
                plan.sha256.clone(),
                plan.mime.clone(),
            );
            // Bounded: one that takes longer is given up (its late result changes nothing),
            // and the upload can be ended again.
            let (shared, aid, token) = (engine.clone(), plan.id.clone(), plan.token);
            let tool = plan.video_tool.clone();
            let limit = match tool {
                Some(_) => crate::attach::VIDEO_TIME,
                None => crate::attach::UPLOAD_TIME,
            };
            let checked = image_work(limit, true, move || {
                // Moved into place only while this end is still the upload's.
                let current = || lock(&shared).attach_op_current(&aid, token);
                match tool {
                    Some(tool) => crate::attach::finish_video(
                        &tool, &part, &done, &tmp, bytes, &sha256, &current,
                    ),
                    None => crate::attach::finish_upload(
                        &part, &done, &tmp, bytes, &sha256, &mime, &current,
                    ),
                }
            })
            .await
            .unwrap_or(Err(crate::attach::EndError::NotRun));
            let sheets: Vec<String> = checked
                .iter()
                .flat_map(|c| &c.sheets)
                .map(|s| crate::attach::made_name(&s.id))
                .collect();
            let (r, known) = {
                let mut engine = lock(engine);
                (
                    engine.attach_end_done(id, &plan, checked),
                    sheets.is_empty() || engine.has_attachment_files(&sheets),
                )
            };
            // Given up just before: its sheets are no one's.
            if !known && let Some(dir) = plan.done.parent().map(std::path::Path::to_owned) {
                let _ =
                    tokio::task::spawn_blocking(move || crate::attach::remove_files(&dir, &sheets))
                        .await;
            }
            // Recorded as ended, or dropped: the partial file isn't needed any more.
            if r.ok || matches!(r.code.as_deref(), Some("checksum" | "bad_image")) {
                let part = plan.part.clone();
                let _ = tokio::task::spawn_blocking(move || std::fs::remove_file(part)).await;
            }
            r
        }
        CommandOp::AttachDiscard { .. } => {
            let (r, files, dir) = match lock(engine).attach_discard_plan(owner, cmd) {
                Ok(p) => p,
                Err(r) => return r,
            };
            let _ = tokio::task::spawn_blocking(move || crate::attach::remove_files(&dir, &files))
                .await;
            r
        }
        CommandOp::AttachGet { .. } => {
            let plan = match lock(engine).attach_get_plan(owner, cmd) {
                Ok(p) => p,
                Err(r) => return r,
            };
            let (path, offset) = (plan.path.clone(), plan.offset);
            let read = tokio::task::spawn_blocking(move || {
                crate::attach::read_chunk(&path, offset, crate::attach::MAX_CHUNK)
            })
            .await
            .unwrap_or_else(|e| Err(std::io::Error::other(e)));
            match read {
                Ok(bytes) if !bytes.is_empty() => {
                    let mut r = plan.result;
                    if let Some(serde_json::Value::Object(m)) = r.data.as_mut() {
                        m.insert("data".into(), json!(data_encoding::BASE64.encode(&bytes)));
                    }
                    r
                }
                Ok(_) => {
                    denrei_proto::CommandResult::err(id, "not_found", Text::unknown_attachment())
                }
                Err(e) => {
                    tracing::warn!(error = %e, "reading an attachment failed");
                    denrei_proto::CommandResult::err(id, "not_found", Text::unknown_attachment())
                }
            }
        }
        CommandOp::FileGet { asset, offset, .. } => {
            let path = match lock(engine).file_get_plan(cmd) {
                Ok(p) => p,
                Err(r) => return r,
            };
            let (asset, offset) = (asset.clone(), *offset);
            let refused = |code: &str, text: &str| {
                denrei_proto::CommandResult::err(id, code, Text::plain(text))
            };
            let read = file_work(move || {
                crate::files::read(&path, asset.as_deref(), offset, crate::attach::MAX_CHUNK)
            });
            match read.await {
                Some(Ok(part)) => {
                    let mut r = denrei_proto::CommandResult::ok(id, None);
                    r.data = Some(json!({
                        "mime": part.mime,
                        "bytes": part.bytes,
                        "version": part.version,
                        "offset": offset,
                        "data": data_encoding::BASE64.encode(&part.data),
                    }));
                    r
                }
                Some(Err(crate::files::ReadError::NotFound)) => refused(
                    "not_found",
                    "the file isn't there, or can't be opened from a device",
                ),
                Some(Err(crate::files::ReadError::TooLarge)) => {
                    refused("too_large", "the file is over 20 MiB")
                }
                Some(Err(crate::files::ReadError::BadOffset)) => {
                    refused("bad_offset", "offset is past the end")
                }
                None => refused("busy", "the Mac couldn't read the file in time"),
            }
        }
        CommandOp::NotifySet { .. } if local => denrei_proto::CommandResult::err(
            id,
            "not_allowed",
            Text::plain("only a paired device gets notifications"),
        ),
        CommandOp::NotifySet {
            on,
            address,
            key,
            hubs,
        } => {
            let settings = match crate::notify::settings(on, address.as_ref(), key.as_deref(), hubs)
            {
                Ok(s) => s,
                Err(why) => {
                    return denrei_proto::CommandResult::err(id, "bad_request", Text::plain(why));
                }
            };
            lock(engine).notify_set(owner, id, settings)
        }
        CommandOp::VocabGet { .. } => {
            let plan = match lock(engine).vocab_plan(cmd) {
                Ok(p) => p,
                Err(r) => return r,
            };
            let dir = match &plan.candidate {
                None => plan.dir.clone(),
                Some(path) => match candidate(&BOTH, path.clone(), plan.locations.clone()).await {
                    Some(dir) => Some(dir),
                    None => {
                        return denrei_proto::CommandResult::err(
                            id,
                            "not_found",
                            Text::plain("not a directory an agent was used in"),
                        );
                    }
                },
            };
            let (terms, partial) =
                crate::vocab::terms(dir.as_deref().map(Path::new), &plan.diffs, plan.diffs_cut)
                    .await;
            let mut r = denrei_proto::CommandResult::ok(id, None);
            r.data = Some(if partial {
                json!({"terms": terms, "partial": true})
            } else {
                json!({"terms": terms})
            });
            r
        }
        op => crate::tasks::command(engine, id, op).await,
    }
}

/// The refusal of a launch command of a local client.
fn launches_of_devices(id: &str) -> denrei_proto::CommandResult {
    denrei_proto::CommandResult::err(
        id,
        "not_allowed",
        Text::plain(
            "launch commands come from paired devices (local clients need \
             [launch] dev_local_clients = true)",
        ),
    )
}

const BOTH: [denrei_proto::Agent; 2] = [denrei_proto::Agent::Claude, denrei_proto::Agent::Codex];

/// `path`, resolved, if it is a launch candidate of one of `agents`.
async fn candidate(
    agents: &[denrei_proto::Agent],
    path: String,
    loc: crate::launch::Locations,
) -> Option<String> {
    for &agent in agents {
        let (path, loc) = (path.clone(), loc.clone());
        let reads = bounded_read(
            format!("history:{}", agent.as_str()),
            HISTORY_TIMEOUT,
            move || crate::launch::read(agent, Some(&path), &loc),
        )
        .await;
        let found = reads.and_then(|r| {
            let real = r.resolved.and_then(Result::ok)?;
            r.candidates?.iter().any(|c| c.path == real).then_some(real)
        });
        if found.is_some() {
            return found;
        }
    }
    None
}

/// Launch commands, and `/compact`, which restarts a launched session as `launch.settings`
/// does: a paired device's (or a local client's, for development only).
fn is_launch_command(op: &denrei_proto::CommandOp) -> bool {
    match op {
        denrei_proto::CommandOp::LaunchCandidates { .. }
        | denrei_proto::CommandOp::LaunchModels { .. }
        | denrei_proto::CommandOp::LaunchDefaults { .. }
        | denrei_proto::CommandOp::LaunchStart { .. }
        | denrei_proto::CommandOp::LaunchHistory { .. }
        | denrei_proto::CommandOp::LaunchSettings { .. }
        | denrei_proto::CommandOp::SessionTakeOver { .. }
        | denrei_proto::CommandOp::SessionEnd { .. } => true,
        denrei_proto::CommandOp::SessionCommand { name, .. } => name == "compact",
        _ => false,
    }
}

fn too_long(id: &str) -> bool {
    id.chars().count() > MAX_COMMAND_ID
}

/// The stored results of sealed commands a channel has sent and the device hasn't
/// acknowledged yet, and a count of the acknowledged ones.
#[derive(Default)]
struct SealedResults {
    in_flight: Arc<Mutex<std::collections::HashSet<String>>>,
    acked: Arc<tokio::sync::watch::Sender<u64>>,
}

/// Sends the stored results of the device's sealed commands that aren't on their way on
/// this channel already, for its enrollment only. Each one the device has is forgotten and
/// bumps `acked`: the store gives a page at a time, and the next comes once those are gone.
async fn send_sealed_results<I: ClientIo>(
    engine: &SharedEngine,
    client: &mut Client,
    io: &mut I,
    results: &SealedResults,
) -> anyhow::Result<()> {
    let Some(id) = client.paired_id.clone() else {
        return Ok(());
    };
    let page = {
        let e = lock(engine);
        if !client.authorized(&e) {
            bail!("the device was revoked");
        }
        e.sealed_results(&id)
    };
    // Those on their way already are left out now, before a send below can take in an
    // acknowledgement that forgets one.
    let page: Vec<_> = {
        let in_flight = results.in_flight.lock().unwrap_or_else(|e| e.into_inner());
        page.into_iter()
            .filter(|r| !in_flight.contains(&r.command_id))
            .collect()
    };
    for r in page {
        if !client.authorized(&lock(engine)) {
            bail!("the device was revoked");
        }
        let fresh = results
            .in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(r.command_id.clone());
        if !fresh {
            continue;
        }
        let (command_id, device_id) = (r.command_id.clone(), id.clone());
        let (engine, acked, in_flight) = (
            engine.clone(),
            results.acked.clone(),
            results.in_flight.clone(),
        );
        let done = move || {
            lock(&engine).sealed_result_sent(&device_id, &command_id);
            in_flight
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&command_id);
            acked.send_modify(|n| *n += 1);
        };
        io.send_then(&ServerMessage::Result(r), Box::new(done))
            .await?;
    }
    Ok(())
}

/// What a command needs before it can be answered, made without the engine lock.
enum Prepared {
    /// An `is_offlock_command`, run: its result.
    Result(CommandResult),
    /// What the engine is handed with the command.
    Reads {
        check: Option<BaseCheck>,
        launch: Option<Box<crate::launch::Reads>>,
    },
}

/// The slow part of `cmd`, which runs without the engine lock. An `is_offlock_command` is
/// started at once, and runs to its end even if this is dropped: its upload's record is
/// taken while it runs.
fn prepare(
    engine: &SharedEngine,
    client: &Client,
    cmd: &denrei_proto::Command,
    (received, clock_offset): (i64, i64),
) -> impl std::future::Future<Output = Prepared> + Send + 'static {
    let (engine, cmd, local) = (engine.clone(), cmd.clone(), client.paired_id.is_none());
    let (name, paired_id) = (client.name.clone(), client.paired_id.clone());
    let offlock = is_offlock_command(&cmd.op)
        && !too_long(&cmd.command_id)
        && !cmd.id.as_deref().is_some_and(too_long);
    let task = offlock.then(|| {
        let owner = client
            .paired_id
            .clone()
            .unwrap_or_else(|| format!("local:{}", client.name));
        tokio::spawn(offlock_command(engine.clone(), owner, local, cmd.clone()))
    });
    async move {
        if let Some(task) = task {
            return Prepared::Result(task.await.unwrap_or_else(|_| {
                let text = Text::command_unfinished();
                CommandResult::err(&cmd.command_id, "storage", text)
            }));
        }
        let check = base_check(&engine, &cmd).await;
        // A local client's launch command that will be refused reads nothing.
        let refused =
            local && is_launch_command(&cmd.op) && !lock(&engine).local_launches_allowed();
        let launch = if refused {
            None
        } else {
            catalog_reads(&engine, &cmd).await;
            let sender = (name.as_str(), paired_id.as_deref());
            command_reads(&engine, &cmd, received, Some(clock_offset), sender).await;
            launch_reads(&engine, &cmd).await.map(Box::new)
        };
        Prepared::Reads { check, launch }
    }
}

/// Answers `cmd` once its slow part is done: runs it, unless that was all of it. A device
/// revoked meanwhile gets no answer, and its command isn't run.
fn answer(
    engine: &SharedEngine,
    client: &mut Client,
    cmd: &denrei_proto::Command,
    (received, clock_offset): (i64, i64),
    prepared: Prepared,
) -> anyhow::Result<CommandResult> {
    let mut e = lock(engine);
    if !client.authorized(&e) {
        bail!("the device was revoked");
    }
    let (check, launch) = match prepared {
        Prepared::Result(mut r) => {
            r.id = cmd.id.clone();
            return Ok(r);
        }
        Prepared::Reads { check, launch } => (check, launch),
    };
    e.set_base_check(check);
    e.set_launch_reads(launch.map(|r| *r));
    e.set_command_clock(Some((received, clock_offset)));
    let result = if cmd.id.as_deref().is_some_and(too_long) {
        // Too long to echo back in a result that must fit one record.
        CommandResult::err(
            "",
            "bad_request",
            Text::plain("command ids are at most 64 characters"),
        )
    } else if too_long(&cmd.command_id) {
        CommandResult {
            id: cmd.id.clone(),
            ..CommandResult::err(
                "",
                "bad_request",
                Text::plain("command ids are at most 64 characters"),
            )
        }
    } else if let Some(id) = &client.paired_id {
        e.device_command(&client.name, id, cmd)
    } else if is_launch_command(&cmd.op) && !e.local_launches_allowed() {
        // Launches are a paired device's to ask for.
        CommandResult {
            id: cmd.id.clone(),
            ..CommandResult::err(
                &cmd.command_id,
                "not_allowed",
                Text::plain(
                    "launch commands come from paired devices (local clients need \
                 [launch] dev_local_clients = true)",
                ),
            )
        }
    } else {
        e.command(&client.name, cmd)
    };
    e.set_command_clock(None);
    Ok(result)
}

/// Runs the application protocol for one client: `hello`, the welcome and backlog, then
/// live events and commands (docs/spec/05-protocol.md#application-messages).
pub async fn serve_client<I: ClientIo>(
    engine: SharedEngine,
    mut client: Client,
    mut io: I,
) -> anyhow::Result<()> {
    let Some(first) = timeout(Duration::from_secs(30), io.recv())
        .await
        .context("no hello")??
    else {
        return Ok(());
    };
    let hello = match serde_json::from_str::<ClientMessage>(&first) {
        Ok(ClientMessage::Hello(h)) => h,
        _ => bail!("expected hello"),
    };
    // A device of revisions this daemon doesn't speak is told so, in place of `welcome`.
    let fit = denrei_proto::revision::fit(denrei_proto::Revisions::ours(), hello.revisions());
    if let Some(refused) = denrei_proto::Refused::of(fit) {
        {
            let mut e = lock(&engine);
            if !client.authorized(&e) {
                bail!("the device was revoked");
            }
            if let Some(id) = &client.paired_id {
                let too_old = if fit == denrei_proto::Fit::PeerTooOld {
                    crate::engine::TooOld::Device
                } else {
                    crate::engine::TooOld::Mac
                };
                e.note_outdated(id, too_old);
            }
        }
        tracing::info!(
            client = client.name,
            app = hello.app.version,
            rev = ?hello.rev,
            min_rev = ?hello.min_rev,
            "refused a client of revisions this daemon doesn't speak"
        );
        send_last(&mut io, &ServerMessage::Refused(refused)).await;
        return Ok(());
    }
    // The daemon's clock minus the device's: corrects `sent_at` of its commands.
    let clock_offset = if hello.clock > 0 {
        crate::launch::now_ms().saturating_sub(hello.clock)
    } else {
        0
    };
    let channel = lock(&engine).channel_opened();
    let guard = ClientGuard(engine.clone(), channel);
    let mut host_rx;
    // The discovery key this channel has: only a change is sent.
    let mut sent_key: Option<DiscoveryKey>;
    let (mut rx, mut partials, welcome, beside, bounds, mut cursors) = {
        let mut e = lock(&engine);
        // A device revoked since its handshake gets nothing, the new discovery key least of
        // all (its connection is being ended).
        if !client.authorized(&e) {
            bail!("the device was revoked");
        }
        let rx = e.subscribe();
        let partials = e.subscribe_side();
        host_rx = e.watch_host();
        host_rx.mark_unchanged();
        let (mut w, r, c) = e.welcome(&hello);
        if let Some(id) = &client.paired_id {
            let key = discovery_key(&mut e);
            w.host.discovery_epoch = key.as_ref().map(|k| k.epoch);
            w.host.discovery_key = key.as_ref().map(|k| k.key.clone());
            // A new grant on every welcome, so the device's never runs out while it uses it.
            w.host.grant = e.device_grant(id);
            w.host.enrollment = Some(client.enrolled_at);
            sent_key = key;
            e.clear_outdated(id);
        } else {
            sent_key = None;
        }
        let beside = e.side_history(&hello, &r);
        let bounds: Vec<(String, i64)> = r
            .into_iter()
            .map(|(sid, _)| {
                let upto = e.last_seq(&sid);
                (sid, upto)
            })
            .collect();
        (rx, partials, w, beside, bounds, c)
    };
    io.send(&ServerMessage::Welcome(welcome)).await?;
    // Before the replay, whose events are all later: a device takes a session's in order.
    for ev in beside {
        io.send(&ServerMessage::Event(ev)).await?;
    }
    for (sid, upto) in bounds {
        replay(
            &engine,
            &mut client,
            &mut io,
            &mut cursors,
            &sid,
            Some(upto),
        )
        .await?;
    }
    io.send(&ServerMessage::CaughtUp).await?;
    // Results of commands the device sent through the relay. Each is forgotten once the
    // device has it; one the channel loses goes to the next channel. Those stored while the
    // channel had no transport go out once it is resumed.
    // What waits for an agent to say what a task wrote, or to end one, is answered when it has:
    // the commands after it, a stop above all, don't wait behind it.
    let (late, mut answered) = tokio::sync::mpsc::unbounded_channel::<CommandResult>();
    let mut waiting = 0usize;
    let results = SealedResults::default();
    let mut more_results = results.acked.subscribe();
    let mut resumptions = io.resumptions();
    send_sealed_results(&engine, &mut client, &mut io, &results).await?;
    loop {
        tokio::select! {
            Some(Ok(())) = async {
                match resumptions.as_mut() {
                    Some(r) => Some(r.changed().await),
                    None => std::future::pending().await,
                }
            } => {
                send_sealed_results(&engine, &mut client, &mut io, &results).await?;
            }
            Ok(()) = more_results.changed() => {
                send_sealed_results(&engine, &mut client, &mut io, &results).await?;
            }
            Ok(()) = host_rx.changed(), if client.paired_id.is_some() => {
                let update = {
                    let mut e = lock(&engine);
                    if !client.authorized(&e) {
                        bail!("the device was revoked");
                    }
                    let now = discovery_key(&mut e);
                    let changed = now.clone().filter(|k| Some(k) != sent_key.as_ref());
                    sent_key = now;
                    changed.map(host_update)
                };
                if let Some(update) = update {
                    io.send(&ServerMessage::Host(update)).await?;
                }
            }
            ev = rx.recv() => {
                if !forward(ev, &engine, &mut client, &mut io, &mut cursors).await? {
                    return Ok(());
                }
            }
            // Answers to side questions as they are written: those missed don't matter, as
            // each has all of the answer so far.
            p = partials.recv() => {
                let Ok(p) = p else { continue };
                if !client.authorized(&lock(&engine)) {
                    bail!("the device was revoked");
                }
                io.send(&ServerMessage::SidePartial(p)).await?;
            }
            Some(result) = answered.recv() => {
                waiting -= 1;
                if !client.authorized(&lock(&engine)) {
                    bail!("the device was revoked");
                }
                io.send(&ServerMessage::Result(result)).await?;
            }
            line = io.recv() => {
                let Some(line) = line? else { return Ok(()) };
                if line.trim().is_empty() {
                    continue;
                }
                let received = crate::launch::now_ms();
                let reply = match serde_json::from_str::<ClientMessage>(&line) {
                    Ok(ClientMessage::Cmd(cmd)) => {
                        if !client.authorized(&lock(&engine)) {
                            bail!("the device was revoked");
                        }
                        let offlock = is_offlock_command(&cmd.op);
                        let slow = prepare(&engine, &client, &cmd, (received, clock_offset));
                        if crate::tasks::waits(&cmd.op) && waiting < MAX_BESIDE {
                            waiting += 1;
                            let late = late.clone();
                            tokio::spawn(async move {
                                if let Prepared::Result(mut r) = slow.await {
                                    r.id = cmd.id;
                                    let _ = late.send(r);
                                }
                            });
                            continue;
                        }
                        tokio::pin!(slow);
                        // The channel goes on meanwhile: records are taken in and
                        // acknowledged, and a resumption is taken up. The next commands wait
                        // in it.
                        let prepared = tokio::select! {
                            p = &mut slow => Ok(p),
                            over = io.idle() => Err(over),
                        };
                        let clock = (received, clock_offset);
                        match prepared {
                            Ok(p) => answer(&engine, &mut client, &cmd, clock, p)?,
                            Err(over) => {
                                // The channel is over. The command taken in still runs, if
                                // its sender may run it (an off-lock one does by itself).
                                drop(io);
                                drop(guard);
                                if !offlock {
                                    let p = slow.await;
                                    let _ = answer(&engine, &mut client, &cmd, clock, p)?;
                                }
                                return over;
                            }
                        }
                    }
                    Ok(ClientMessage::Hello(_)) => {
                        CommandResult::err("", "bad_request", Text::plain("hello was already sent"))
                    }
                    Ok(ClientMessage::UnpairedAck { .. }) => {
                        CommandResult::err("", "bad_request", Text::plain("nothing to acknowledge"))
                    }
                    Ok(ClientMessage::Unpaired {}) => match client.paired_id.clone() {
                        Some(id) => return unpaired(&engine, &mut client, &mut io, &id).await,
                        None => CommandResult::err("", "bad_request", Text::plain("only a paired device can unpair")),
                    },
                    Err(e) => match unreadable(&line, &e) {
                        Some(result) => result,
                        // A newer app's message type: nothing to answer.
                        None => {
                            tracing::debug!(client = client.name, "ignored a message of an unknown type");
                            continue;
                        }
                    },
                };
                // What the command did (a launch's first `launch.updated`) goes out
                // before its result.
                loop {
                    let ev = match rx.try_recv() {
                        Ok(ev) => Ok(ev),
                        Err(TryRecvError::Lagged(n)) => Err(RecvError::Lagged(n)),
                        Err(TryRecvError::Closed) => Err(RecvError::Closed),
                        Err(TryRecvError::Empty) => break,
                    };
                    if !forward(ev, &engine, &mut client, &mut io, &mut cursors).await? {
                        return Ok(());
                    }
                }
                io.send(&ServerMessage::Result(reply)).await?;
            }
        }
    }
}

/// How many commands about tasks a channel has under way beside its others; more wait in line.
const MAX_BESIDE: usize = 8;

/// How long the answer to a device's `unpaired` may take to be acknowledged before the
/// device's connections end.
const UNPAIRED_FLUSH: Duration = Duration::from_secs(3);

/// Sends the last message of a channel, and waits a moment (`UNPAIRED_FLUSH`) for the
/// client to have it before the channel ends.
async fn send_last<I: ClientIo>(io: &mut I, msg: &ServerMessage) {
    let (acked, ack) = tokio::sync::oneshot::channel::<()>();
    let _ = tokio::time::timeout(UNPAIRED_FLUSH, async {
        let sent = io
            .send_then(
                msg,
                Box::new(move || {
                    let _ = acked.send(());
                }),
            )
            .await;
        if sent.is_ok() {
            tokio::select! {
                _ = ack => {}
                _ = io.idle() => {}
            }
        }
    })
    .await;
}

/// The answer to a message from a client that doesn't parse: `None` for a type this daemon
/// doesn't know, which is ignored. A command is answered under its own ids when they can be
/// read: `unsupported` for an `op` this daemon doesn't know, `bad_request` otherwise
/// (docs/spec/05-protocol.md#versions-and-compatibility).
fn unreadable(line: &str, error: &serde_json::Error) -> Option<CommandResult> {
    let malformed = || {
        CommandResult::err(
            "",
            "bad_request",
            Text::plain(format!("cannot parse message: {error}")),
        )
    };
    let Ok(Value::Object(msg)) = serde_json::from_str::<Value>(line) else {
        return Some(malformed());
    };
    let t = match msg.get("t") {
        Some(Value::String(t)) => t.as_str(),
        _ => return Some(malformed()),
    };
    if !denrei_proto::CLIENT_TYPES.contains(&t) {
        return None;
    }
    if t != "cmd" {
        return Some(malformed());
    }
    let id_of = |key: &str| {
        msg.get(key)
            .and_then(Value::as_str)
            .filter(|v| !too_long(v))
            .map(str::to_owned)
    };
    let command_id = id_of("command_id").unwrap_or_default();
    let unknown_op = msg
        .get("op")
        .and_then(Value::as_str)
        .is_some_and(|op| !denrei_proto::CommandOp::is_known(op));
    let result = if unknown_op && !command_id.is_empty() {
        CommandResult::err(
            &command_id,
            denrei_proto::CODE_UNSUPPORTED,
            Text::unknown_command(),
        )
    } else {
        CommandResult::err(
            &command_id,
            "bad_request",
            Text::plain(format!("cannot parse message: {error}")),
        )
    };
    Some(CommandResult {
        id: id_of("id"),
        ..result
    })
}

/// The device unpairs itself on its channel: it is revoked at once, so nothing more of its
/// runs, and its connections end once the device has the answer (or after
/// `UNPAIRED_FLUSH`). The channel ends here.
async fn unpaired<I: ClientIo>(
    engine: &SharedEngine,
    client: &mut Client,
    io: &mut I,
    id: &str,
) -> anyhow::Result<()> {
    let enrollment = client.enrolled_at;
    {
        let mut e = lock(engine);
        if !client.authorized(&e) {
            bail!("the device was revoked");
        }
        e.unpaired_by_device(id, enrollment, false)?;
    }
    let (acked, ack) = tokio::sync::oneshot::channel::<()>();
    // One deadline for queueing the answer and for the device to acknowledge it.
    let _ = tokio::time::timeout(UNPAIRED_FLUSH, async {
        let sent = io
            .send_then(
                &ServerMessage::UnpairedAck { enrollment },
                Box::new(move || {
                    let _ = acked.send(());
                }),
            )
            .await;
        if sent.is_ok() {
            // Acknowledgements are taken in while the channel steps.
            tokio::select! {
                _ = ack => {}
                _ = io.idle() => {}
            }
        }
    })
    .await;
    // What the revoked enrollment has open ends; a pairing made meanwhile keeps its own.
    let e = lock(engine);
    if e.active_device(id).is_none() {
        e.cut_off(id);
    }
    Ok(())
}

/// Sends a live event on to the client, or catches up from the event log when the stream
/// fell behind. `false` once the stream is closed.
async fn forward<I: ClientIo>(
    ev: Result<denrei_proto::Event, RecvError>,
    engine: &SharedEngine,
    client: &mut Client,
    io: &mut I,
    cursors: &mut BTreeMap<String, i64>,
) -> anyhow::Result<bool> {
    match ev {
        Ok(ev) => {
            let cursor = cursors.entry(ev.s.clone()).or_insert(0);
            if ev.seq <= *cursor {
                return Ok(true);
            }
            *cursor = ev.seq;
            if !client.authorized(&lock(engine)) {
                bail!("the device was revoked");
            }
            io.send(&ServerMessage::Event(ev)).await?;
        }
        Err(RecvError::Lagged(_)) => {
            // Fell behind the live stream: catch up from the event log.
            let mut ids = lock(engine).session_ids();
            ids.push(String::new());
            for sid in ids {
                replay(engine, client, io, cursors, &sid, None).await?;
            }
        }
        Err(RecvError::Closed) => return Ok(false),
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::tests::{edit_approval, resolved, until};
    use crate::relay::tests::Fixture;

    /// A local client's commands run one at a time, in order, and one taken in runs
    /// although the client goes away while it reads.
    #[tokio::test]
    async fn a_local_clients_commands_run_in_order_and_to_the_end() {
        let tmp = tempfile::tempdir().unwrap();
        for gone in [false, true] {
            let fx = Fixture::new();
            let session = format!("local-{gone}");
            let (_wait, allow) = edit_approval(&fx, tmp.path(), &session);
            let held = HeldReads::new(&format!("base:claude:{session}:{}", allow["n"])).await;
            let (near, far) = UnixStream::pair().unwrap();
            let (rd, wr) = near.into_split();
            let task = tokio::spawn(client(fx.engine.clone(), "dev".into(), Lines::new(rd), wr));
            let (rd, mut wr) = far.into_split();
            let mut lines = Lines::new(rd);
            let hello = json!({"t": "hello", "app": {"version": "0"}, "clock": 0});
            write_json(&mut wr, &hello).await.unwrap();
            write_json(&mut wr, &allow).await.unwrap();
            let next = json!({"t": "cmd", "command_id": "next", "sent_at": 0,
                "op": "prompt.send", "s": "claude:none", "text": "x"});
            write_json(&mut wr, &next).await.unwrap();
            until("the check to start", || held.waiting()).await;
            assert_eq!(resolved(&fx, &session), None);
            if gone {
                drop((lines, wr));
                drop(held);
            } else {
                drop(held);
                let mut results = Vec::new();
                while results.len() < 2 {
                    let line = lines.next().await.unwrap().unwrap();
                    let m: Value = serde_json::from_str(&line).unwrap();
                    if m["t"] == "result" {
                        results.push(m["command_id"].as_str().unwrap().to_owned());
                    }
                }
                assert_eq!(results, ["allow", "next"]);
                drop((lines, wr));
            }
            let _ = task.await.unwrap();
            assert_eq!(resolved(&fx, &session).unwrap()["decision"], "allow");
        }
    }

    /// `launch.models` is a launch command: a local client is refused unless the config
    /// allows local launches, and reads nothing.
    /// `/compact` restarts the session the app launched, as a change of settings does: a
    /// local client needs the same permission for it. The reports don't.
    #[test]
    fn compact_is_a_launch_command() {
        let op = |name: &str| denrei_proto::CommandOp::SessionCommand {
            s: "claude:x".into(),
            name: name.into(),
            args: None,
        };
        assert!(is_launch_command(&op("compact")));
        assert!(!is_launch_command(&op("context")));
        assert!(!is_launch_command(&op("usage")));
    }

    #[tokio::test]
    async fn a_local_client_gets_no_models() {
        let fx = Fixture::new();
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = reads.clone();
        lock(&fx.engine).set_codex_models(Arc::new(crate::launch::models::Catalog::with_fetch(
            Arc::new(move || {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Box::pin(async { Ok(b"{\"models\": []}".to_vec()) })
            }),
        )));
        let (near, far) = UnixStream::pair().unwrap();
        let (rd, wr) = near.into_split();
        let task = tokio::spawn(client(fx.engine.clone(), "dev".into(), Lines::new(rd), wr));
        let (rd, mut wr) = far.into_split();
        let mut lines = Lines::new(rd);
        let hello = json!({"t": "hello", "app": {"version": "0"}, "clock": 0});
        write_json(&mut wr, &hello).await.unwrap();
        let ask = json!({"t": "cmd", "command_id": "m", "sent_at": 0, "op": "launch.models",
            "agent": "codex"});
        write_json(&mut wr, &ask).await.unwrap();
        loop {
            let line = lines.next().await.unwrap().unwrap();
            let m: Value = serde_json::from_str(&line).unwrap();
            if m["t"] == "result" {
                assert_eq!(m["code"], "not_allowed", "{m}");
                break;
            }
        }
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 0);
        drop((lines, wr));
        let _ = task.await;
    }

    #[tokio::test]
    async fn a_catalog_only_effort_reads_the_catalog_first() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        let fx = Fixture::new();
        let reads = Arc::new(AtomicUsize::new(0));
        let count = reads.clone();
        lock(&fx.engine).set_codex_models(Arc::new(crate::launch::models::Catalog::with_fetch(
            Arc::new(move || {
                count.fetch_add(1, SeqCst);
                let out = br#"{"models": [{"slug": "gpt-a", "visibility": "list",
                    "supported_reasoning_levels": ["low", "persistent"]}]}"#;
                Box::pin(async { Ok(out.to_vec()) })
            }),
        )));
        let cmd = |op: Value| {
            let mut c = json!({"command_id": "c", "sent_at": 0});
            c.as_object_mut()
                .unwrap()
                .extend(op.as_object().unwrap().clone());
            serde_json::from_value::<denrei_proto::Command>(c).unwrap()
        };
        let start = |agent: &str, effort: &str| {
            cmd(json!({"op": "launch.start", "agent": agent, "path": "/tmp", "effort": effort}))
        };
        // Nothing to read for a fixed level, another agent, or no effort.
        for c in [
            start("codex", "high"),
            start("claude", "persistent"),
            start("codex", "Bad"),
            cmd(json!({"op": "launch.settings", "s": "s"})),
        ] {
            catalog_reads(&fx.engine, &c).await;
        }
        assert_eq!(reads.load(SeqCst), 0);
        catalog_reads(&fx.engine, &start("codex", "persistent")).await;
        assert_eq!(reads.load(SeqCst), 1);
        assert_eq!(
            lock(&fx.engine).codex_models().efforts(Some("gpt-a")),
            ["low", "persistent"]
        );
        // Read once: the next one uses it.
        let settings = cmd(json!({"op": "launch.settings", "s": "s", "effort": "persistent"}));
        catalog_reads(&fx.engine, &settings).await;
        assert_eq!(reads.load(SeqCst), 1);
    }

    #[test]
    fn requests_that_enroll_or_act_for_devices_need_the_app() {
        let req = |v: Value| serde_json::from_value::<LocalRequest>(v).unwrap().access();
        let hook = json!({"type": "hook", "agent": "claude", "event": "Stop", "input": {}});
        assert_eq!(req(hook), Access::Any);
        for cmd in OPEN_CLI {
            assert_eq!(
                req(json!({"type": "cli", "cmd": cmd})),
                Access::Any,
                "{cmd}"
            );
        }
        // A command the daemon doesn't know (a later one, say) isn't open by default.
        assert_eq!(
            req(json!({"type": "cli", "cmd": "devices.add"})),
            Access::App
        );
        for cmd in ["status", "later"] {
            assert_eq!(req(json!({"type": "app", "cmd": cmd})), Access::App);
        }
        assert_eq!(req(json!({"type": "pair"})), Access::App);
        assert_eq!(
            req(json!({"type": "pair_confirm", "ok": true})),
            Access::App
        );
        #[cfg(feature = "dev-client")]
        assert_eq!(req(json!({"type": "client"})), Access::App);
        #[cfg(not(feature = "dev-client"))]
        assert!(serde_json::from_value::<LocalRequest>(json!({"type": "client"})).is_err());
    }

    /// `denrei resume`'s requests: the list, and a release that names a conversation the
    /// daemon runs (engine::tests::mac has the rest).
    #[tokio::test]
    async fn resume_requests_list_and_name_a_conversation() {
        let fx = Fixture::new();
        let LocalReply::Result { output, .. } =
            resume_cli(&fx.engine, "resume.list", &json!({}), None).await
        else {
            panic!("expected a result")
        };
        assert_eq!(output, Some(json!({"conversations": []})));
        for args in [json!({}), json!({"session": "claude:none"})] {
            let LocalReply::Result { output, .. } =
                resume_cli(&fx.engine, "resume.release", &args, None).await
            else {
                panic!("expected a result")
            };
            assert!(output.unwrap().get("error").is_some(), "{args}");
        }
    }

    /// A hand-off is kept for the process at the other end of the connection, which the
    /// socket names.
    #[tokio::test]
    async fn the_peer_of_a_connection_is_named_by_its_pid() {
        let (near, _far) = UnixStream::pair().unwrap();
        let pid = near.peer_cred().unwrap().pid();
        assert_eq!(pid, i32::try_from(std::process::id()).ok());
    }

    #[test]
    fn the_peer_is_checked_only_for_the_apps_requests_of_a_signed_daemon() {
        let required = PeerCheck::Required {
            requirement: "req".into(),
            app: "com.example.denrei".into(),
        };
        let never = |_: &str| -> Result<(), String> { panic!("no peer check expected") };
        // Unsigned: nothing is checked.
        for access in [Access::Any, Access::App] {
            assert_eq!(admit(&PeerCheck::Off, access, false, never), Ok(()));
        }
        // Signed: open requests pass unchecked; the others need the app.
        assert_eq!(admit(&required, Access::Any, false, never), Ok(()));
        let app = |r: &str| {
            assert_eq!(r, "req");
            Ok(())
        };
        assert_eq!(admit(&required, Access::App, false, app), Ok(()));
        let other = |_: &str| Err("not the app".to_owned());
        let err = admit(&required, Access::App, true, other).unwrap_err();
        assert!(
            err.starts_with("pairing is done from the Denrei for Mac"),
            "{err}"
        );
        let err = admit(&required, Access::App, false, other).unwrap_err();
        assert!(err.starts_with("this request is accepted only from Denrei for Mac"));
        // Signed without an app: refused, with the reason.
        let broken = PeerCheck::Unavailable("not in an app".into());
        assert_eq!(admit(&broken, Access::Any, false, never), Ok(()));
        let err = admit(&broken, Access::App, true, never).unwrap_err();
        assert!(err.ends_with("not in an app"), "{err}");
    }

    /// Over a real connection, with the peer looked up by its audit token: this test process
    /// is not an Apple-signed app, so a signed daemon refuses its pairing and app requests,
    /// and still answers its hooks and open commands.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_signed_daemon_refuses_other_programs() {
        async fn ask(fx: &Fixture, peers: PeerCheck, req: Value) -> Value {
            let services = Services {
                peers: Arc::new(peers),
                ..Services::default()
            };
            let (near, far) = UnixStream::pair().unwrap();
            let token = crate::codesign::peer_token(&near);
            let task = tokio::spawn(handle(near, token, fx.engine.clone(), services));
            let (rd, mut wr) = far.into_split();
            write_json(&mut wr, &req).await.unwrap();
            let line = Lines::new(rd).next().await.unwrap().unwrap();
            drop(wr);
            let _ = task.await;
            serde_json::from_str(&line).unwrap()
        }
        let fx = Fixture::new();
        let app = PeerCheck::Required {
            requirement: crate::codesign::requirement("ABCDE12345", "com.example.denrei").unwrap(),
            app: "com.example.denrei".into(),
        };
        let r = ask(&fx, app.clone(), json!({"type": "pair"})).await;
        assert_eq!(r["type"], "pair_done");
        assert_eq!(r["ok"], false);
        assert_eq!(
            r["message"],
            "pairing is done from the Denrei for Mac menu bar app in signed builds"
        );
        // Let through, a pairing without host keys ends at once, saying why by code.
        let r = ask(&fx, PeerCheck::Off, json!({"type": "pair"})).await;
        assert_eq!(r["type"], "pair_done");
        assert_eq!(r["message"], Text::no_host_keys().english());
        assert_eq!(r["detail"], json!({"code": "no_host_keys"}));
        for req in [
            json!({"type": "app", "cmd": "status"}),
            json!({"type": "cli", "cmd": "devices.add"}),
        ] {
            let r = ask(&fx, app.clone(), req).await;
            assert!(
                r["output"]["error"]
                    .as_str()
                    .unwrap()
                    .starts_with("this request is accepted only from Denrei for Mac"),
                "{r}"
            );
        }
        let r = ask(&fx, app.clone(), json!({"type": "cli", "cmd": "ping"})).await;
        assert_eq!(r["output"]["peers"]["check"], "app");
        let r = ask(
            &fx,
            app.clone(),
            json!({"type": "cli", "cmd": "devices.list"}),
        )
        .await;
        assert!(r["output"]["devices"].is_array(), "{r}");
        // A requirement this process does meet lets its requests through.
        #[cfg(target_os = "macos")]
        let any = PeerCheck::Required {
            requirement: "always".into(),
            app: "test".into(),
        };
        #[cfg(target_os = "macos")]
        {
            let r = ask(&fx, any, json!({"type": "app", "cmd": "status"})).await;
            assert!(r["output"]["version"].is_string(), "{r}");
        }
    }

    /// A hook an older `denrei hook` sends is answered at once with a result without output,
    /// whatever it carries: that client prints nothing for it. Nothing comes of it.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn hooks_are_answered_with_no_output() {
        let fx = Fixture::new();
        // The engine isn't asked: it could be held.
        let held = fx.engine.clone();
        let _held = held.lock().unwrap();
        for hook in [
            json!({"type": "hook", "agent": "claude", "event": "UserPromptExpansion",
                   "input": {"session_id": "s", "command_name": "denrei:on", "prompt": "/denrei:on"},
                   "plugin": "0.2.0"}),
            json!({"type": "hook", "agent": "codex", "event": "Stop", "input": {"session_id": "s"}}),
            json!({"type": "hook", "agent": "claude", "event": "PermissionRequest",
                   "input": {"session_id": "s", "tool_name": "Bash", "tool_input": {"command": "ls"}}}),
            json!({"type": "hook", "agent": 7, "event": null, "input": "x", "plugin": 9}),
            json!({"type": "hook"}),
        ] {
            let (near, far) = UnixStream::pair().unwrap();
            let token = crate::codesign::peer_token(&near);
            let task = tokio::spawn(handle(near, token, fx.engine.clone(), Services::default()));
            let (rd, mut wr) = far.into_split();
            write_json(&mut wr, &hook).await.unwrap();
            let line = Lines::new(rd).next().await.unwrap().unwrap();
            assert_eq!(line, r#"{"type":"result"}"#, "{hook}");
            task.await.unwrap().unwrap();
        }
    }

    /// `off` ends one session by its name, or every one when that is said; anything else is
    /// an error, and ends nothing.
    #[test]
    fn off_ends_what_it_names_or_all_when_told_to() {
        let mut e = Engine::new(
            crate::config::Config::default(),
            crate::store::Store::open_in_memory().unwrap(),
        )
        .unwrap();
        for id in ["a", "b", "c"] {
            crate::engine::tests::launched_as(&mut e, id);
        }
        let engine: SharedEngine = Arc::new(Mutex::new(e));
        let off = |args: Value| {
            let LocalReply::Result { output, .. } =
                cli(&engine, &Services::default(), "off", &args, &[])
            else {
                panic!("a result");
            };
            let left = lock(&engine).summaries().iter().filter(|s| s.rc).count();
            (output.unwrap(), left)
        };
        for args in [
            Value::Null,
            json!({}),
            // What denrei up to 0.1.4 sends for `denrei off`.
            json!({"session": null}),
            json!({"session": ""}),
            json!({"session": 1}),
            json!({"session": ["claude:a"]}),
            json!({"all": false}),
            json!({"all": "true"}),
            json!({"all": 1}),
            json!({"session": "a", "all": true}),
            json!({"session": 1, "all": true}),
            json!({"session": "a", "all": "no"}),
            json!([true]),
        ] {
            let (output, left) = off(args.clone());
            assert!(output["error"].is_string(), "{args}: {output}");
            assert_eq!(left, 3, "{args}");
        }
        assert_eq!(off(json!({"session": "z"})), (json!({"sessions": []}), 3));
        assert_eq!(
            off(json!({"session": "a"})),
            (json!({"sessions": ["claude:a"]}), 2)
        );
        let (output, left) = off(json!({"all": true}));
        assert_eq!(output["sessions"].as_array().unwrap().len(), 2);
        assert_eq!(left, 0);
    }

    /// The Mac app opens the ChatGPT app on the resident app-server: where its socket is, once it
    /// runs, or why there is none.
    #[tokio::test]
    async fn the_resident_codex_is_started_and_its_socket_told() {
        use std::os::unix::fs::PermissionsExt;
        let fx = Fixture::new();
        // A socket's path is short: not in the test's own temporary directory.
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let loc = crate::launch::Locations {
            home: dir.path().to_owned(),
            claude: dir.path().join("claude"),
            codex: dir.path().join("codex"),
        };
        let bin = dir.path().join("bin");
        std::fs::write(&bin, "#!/bin/sh\necho \"$*\" > \"$0.args\"\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let error = |reply: LocalReply| match reply {
            LocalReply::Result { output, .. } => output.unwrap()["error"].clone(),
            _ => panic!("a result"),
        };
        fx.engine.lock().unwrap().set_launch_locations(loc.clone());
        // (its own fake one: without one named, the user's is looked for)
        let bins = crate::launch::Bins {
            claude: None,
            codex: Some(bin),
            home: loc.home.clone(),
            claude_config: loc.claude.clone(),
        };
        fx.engine.lock().unwrap().set_launch_bins(bins);
        assert!(error(codex_resident(&fx.engine).await).is_string());
        let args = std::fs::read_to_string(dir.path().join("bin.args")).unwrap();
        assert_eq!(args.trim(), "app-server daemon start");
        let control = loc.codex.join("app-server-control");
        std::fs::create_dir_all(&control).unwrap();
        let socket = control.join("app-server-control.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let LocalReply::Result { output, .. } = codex_resident(&fx.engine).await else {
            panic!("a result");
        };
        assert_eq!(output.unwrap(), json!({"socket": socket.to_string_lossy()}));
    }

    /// `status` says which of denrei's plugins are still installed, for the CLI and the Mac
    /// app.
    #[tokio::test]
    async fn status_names_the_plugins_still_installed() {
        let fx = Fixture::new();
        let dir = tempfile::tempdir().unwrap();
        let loc = crate::launch::Locations {
            home: dir.path().to_owned(),
            claude: dir.path().join("claude"),
            codex: dir.path().join("codex"),
        };
        fx.engine.lock().unwrap().set_launch_locations(loc.clone());
        assert!(installed_plugins(&fx.engine, "status").await.is_empty());
        std::fs::create_dir_all(&loc.codex).unwrap();
        std::fs::write(
            loc.codex.join("config.toml"),
            "[plugins.\"denrei@denrei\"]\nenabled = true\n",
        )
        .unwrap();
        let plugins = installed_plugins(&fx.engine, "status").await;
        assert!(installed_plugins(&fx.engine, "ping").await.is_empty());
        let services = Services::default();
        let expected = json!([{"agent": "codex", "plugin": "denrei@denrei", "remove": [
            "codex plugin remove denrei@denrei"]}]);
        let LocalReply::Result { output, .. } = app(&fx.engine, &services, "status", &plugins)
        else {
            panic!("a result");
        };
        assert_eq!(output.unwrap()["installed_plugins"], expected);
        let LocalReply::Result { output, message } =
            cli(&fx.engine, &services, "status", &json!({}), &plugins)
        else {
            panic!("a result");
        };
        assert_eq!(output.unwrap()["installed_plugins"], expected);
        assert!(
            message
                .unwrap()
                .contains("Codex plugin: denrei@denrei is installed, but Denrei doesn't need it"),
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_read_that_hangs_holds_back_reads_of_its_file_but_not_others() {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let hung = tokio::spawn(bounded_read(
            "test:a".into(),
            Duration::from_millis(50),
            move || rx.recv().is_ok(),
        ));
        assert_eq!(hung.await.unwrap(), None, "timed out, still running");
        // The next read of that file doesn't start while it runs.
        let next = bounded_read("test:a".into(), Duration::from_millis(50), || true).await;
        assert_eq!(next, None);
        // Another file's does.
        let other = bounded_read("test:b".into(), Duration::from_millis(500), || true).await;
        assert_eq!(other, Some(true));
        // Once the hung read ends, its file can be read again.
        tx.send(()).unwrap();
        let mut again = None;
        for _ in 0..50 {
            again = bounded_read("test:a".into(), Duration::from_millis(100), || true).await;
            if again.is_some() {
                break;
            }
        }
        assert_eq!(again, Some(true));
    }
}
