//! Launches from devices (docs/spec/02-agent-adapters.md#launching-sessions-from-a-device):
//! candidates from the agents' own history, launch ids and markers, and the runner that
//! starts and stops the agents' commands off the engine lock.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rca_proto::Agent;
use serde::Serialize;
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;

/// How long a launch may take to be bound, and a wake to start its turn.
pub const BIND_TIMEOUT: Duration = Duration::from_secs(120);
pub const WAKE_TIMEOUT: Duration = Duration::from_secs(120);
/// Candidates per page of `launch.candidates`.
pub const PAGE: usize = 50;
/// How long reading an agent's history may take.
pub const HISTORY_TIMEOUT: Duration = Duration::from_secs(5);
/// Codex rollouts read for candidates, newest first.
const MAX_ROLLOUTS: usize = 2000;
/// How much of a history file is read for its directory.
const MAX_HEAD: u64 = 1024 * 1024;
const MAX_LINES: usize = 64;
/// How long one of the agent's own commands (`claude --bg`, `claude stop`, `codex queue`)
/// may take.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);

const ID_CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz234567";

/// A new launch or wake id: 8 random characters of lowercase base32.
pub fn new_id() -> String {
    use rand_core::RngCore;
    let mut bytes = [0u8; 8];
    rand_core::OsRng.fill_bytes(&mut bytes);
    bytes
        .iter()
        .map(|b| ID_CHARS[(*b & 31) as usize] as char)
        .collect()
}

fn is_id(s: &str) -> bool {
    s.len() == 8 && s.bytes().all(|b| ID_CHARS.contains(&b))
}

/// What a marked prompt carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Marker {
    /// `[rca <launch id>]`: the first prompt of a launch.
    Launch(String),
    /// `[rca-wake <wake id>]`: a Codex resume confirmation.
    Wake(String),
}

/// The marker a prompt starts with. A prompt that starts with either form, well formed or
/// not, is marked: `Some(None)` is a malformed marker.
pub fn marker(prompt: &str) -> Option<Option<Marker>> {
    let (rest, wake) = if let Some(r) = prompt.strip_prefix("[rca-wake ") {
        (r, true)
    } else {
        (prompt.strip_prefix("[rca ")?, false)
    };
    let id = rest
        .split_once(']')
        .map(|(id, _)| id)
        .filter(|id| is_id(id));
    Some(id.map(|id| {
        if wake {
            Marker::Wake(id.to_owned())
        } else {
            Marker::Launch(id.to_owned())
        }
    }))
}

/// Whether a prompt is rca's own (`[rca <id>]` or `[rca-wake <id>]`).
pub fn is_marked(prompt: &str) -> bool {
    marker(prompt).is_some()
}

/// The first prompt of launch `id`.
pub fn launch_prompt(id: &str) -> String {
    format!("[rca {id}] rca launch check. Do not use tools; reply only 'ready'.")
}

/// The message of wake `id`.
pub fn wake_prompt(id: &str) -> String {
    format!("[rca-wake {id}] rca resume check. Do not use tools; reply only 'ready'.")
}

/// A directory a device can launch in.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Candidate {
    pub name: String,
    pub path: String,
    pub last_used: i64,
    pub git: bool,
}

/// Where the agents keep their history, from the daemon's environment.
#[derive(Debug, Clone)]
pub struct Locations {
    pub home: PathBuf,
    /// `$CLAUDE_CONFIG_DIR`, or `~/.claude`.
    pub claude: PathBuf,
    /// `$CODEX_HOME`, or `~/.codex`.
    pub codex: PathBuf,
}

impl Locations {
    pub fn from_env() -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        let dir = |var: &str, default: &str| {
            std::env::var_os(var)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(default))
        };
        Self {
            claude: dir("CLAUDE_CONFIG_DIR", ".claude"),
            codex: dir("CODEX_HOME", ".codex"),
            home,
        }
    }
}

fn mtime_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// The first lines of a file, read without following it if it isn't a regular file.
fn head_lines(path: &Path) -> Vec<String> {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return Vec::new();
    };
    if !meta.is_file() {
        return Vec::new();
    }
    let Ok(file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    BufReader::new(file.take(MAX_HEAD))
        .lines()
        .take(MAX_LINES)
        .map_while(Result::ok)
        .collect()
}

/// The `cwd` of the first record of a Claude transcript that has one.
fn claude_cwd(path: &Path) -> Option<String> {
    head_lines(path).iter().find_map(|l| {
        let v: serde_json::Value = serde_json::from_str(l).ok()?;
        v.get("cwd")?.as_str().map(str::to_owned)
    })
}

/// The `cwd` of a Codex rollout's `session_meta`.
fn codex_cwd(path: &Path) -> Option<String> {
    head_lines(path).iter().find_map(|l| {
        let v: serde_json::Value = serde_json::from_str(l).ok()?;
        if v.get("type")?.as_str()? != "session_meta" {
            return None;
        }
        v.get("payload")?.get("cwd")?.as_str().map(str::to_owned)
    })
}

/// Claude: for each project, the directory of its newest transcript.
fn claude_history(loc: &Locations) -> Vec<(String, i64)> {
    let Ok(projects) = std::fs::read_dir(loc.claude.join("projects")) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for project in projects.flatten() {
        let Ok(files) = std::fs::read_dir(project.path()) else {
            continue;
        };
        let newest = files
            .flatten()
            .filter(|f| f.path().extension().is_some_and(|e| e == "jsonl"))
            .filter_map(|f| {
                let meta = f.metadata().ok()?;
                meta.is_file().then(|| (mtime_ms(&meta), f.path()))
            })
            .max();
        if let Some((at, path)) = newest
            && let Some(cwd) = claude_cwd(&path)
        {
            out.push((cwd, at));
        }
    }
    out
}

/// Codex: the directories of the newest rollouts.
fn codex_history(loc: &Locations) -> Vec<(String, i64)> {
    // sessions/YYYY/MM/DD/rollout-<time>-<id>.jsonl: names sort by time.
    fn sorted_dirs(dir: &Path) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
            .map(|d| d.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        v.sort();
        v.reverse();
        v
    }
    let mut files = Vec::new();
    'outer: for year in sorted_dirs(&loc.codex.join("sessions")) {
        for month in sorted_dirs(&year) {
            for day in sorted_dirs(&month) {
                for f in sorted_dirs(&day) {
                    if f.extension().is_some_and(|e| e == "jsonl") {
                        files.push(f);
                        if files.len() >= MAX_ROLLOUTS {
                            break 'outer;
                        }
                    }
                }
            }
        }
    }
    files
        .iter()
        .filter_map(|f| {
            let meta = std::fs::symlink_metadata(f).ok()?;
            Some((codex_cwd(f)?, mtime_ms(&meta)))
        })
        .collect()
}

/// Whether `dir` is in a Git work tree: a `.git` in it or above it.
pub fn in_git(dir: &Path) -> bool {
    dir.ancestors().any(|d| d.join(".git").exists())
}

/// The candidates of `agent`, newest first.
pub fn history(agent: Agent, loc: &Locations) -> Vec<Candidate> {
    let raw = match agent {
        Agent::Claude => claude_history(loc),
        Agent::Codex => codex_history(loc),
    };
    let mut newest: HashMap<String, i64> = HashMap::new();
    for (path, at) in raw {
        let e = newest.entry(path).or_insert(at);
        *e = (*e).max(at);
    }
    let codex_worktrees = loc.codex.join("worktrees");
    let mut out: Vec<Candidate> = newest
        .into_iter()
        .filter(|(path, _)| {
            let p = Path::new(path);
            p.is_absolute()
                && p != Path::new("/")
                && p != loc.home
                && !path.contains("/.claude/worktrees/")
                && !p.starts_with(&codex_worktrees)
                && std::fs::metadata(p).is_ok_and(|m| m.is_dir())
        })
        .map(|(path, last_used)| {
            let p = Path::new(&path);
            Candidate {
                name: p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.clone()),
                git: in_git(p),
                path,
                last_used,
            }
        })
        .collect();
    out.sort_by(|a, b| b.last_used.cmp(&a.last_used).then(a.path.cmp(&b.path)));
    out
}

/// One page of candidates: those whose path contains `query` (ignoring case), from
/// `cursor` on. Returns the page and the cursor of the next one.
pub fn page(
    all: &[Candidate],
    query: Option<&str>,
    cursor: Option<&str>,
) -> Option<(Vec<Candidate>, Option<String>)> {
    let start = match cursor {
        Some(c) => c.parse::<usize>().ok()?,
        None => 0,
    };
    let q = query.map(str::to_lowercase).filter(|q| !q.is_empty());
    let matching: Vec<&Candidate> = all
        .iter()
        .filter(|c| q.as_ref().is_none_or(|q| c.path.to_lowercase().contains(q)))
        .collect();
    let page: Vec<Candidate> = matching
        .iter()
        .skip(start)
        .take(PAGE)
        .map(|c| (*c).clone())
        .collect();
    let next = (start + PAGE < matching.len()).then(|| (start + PAGE).to_string());
    Some((page, next))
}

/// What a launch command needs read off the engine lock.
#[derive(Debug, Clone)]
pub struct Reads {
    pub agent: Agent,
    /// The agent's candidates; `None` when reading took too long.
    pub candidates: Option<Vec<Candidate>>,
    /// `launch.start`: the named path, resolved, if it is a directory.
    pub resolved: Option<Result<String, String>>,
    /// Codex: whether `config.toml` sets `sandbox_mode`.
    pub sandbox_set: bool,
}

/// Reads what `launch.candidates` or `launch.start` (for `path`) needs. Blocking.
pub fn read(agent: Agent, path: Option<&str>, loc: &Locations) -> Reads {
    let candidates = Some(history(agent, loc));
    let resolved = path.map(|p| match std::fs::canonicalize(p) {
        Ok(r) if r.is_dir() => r
            .to_str()
            .map(str::to_owned)
            .ok_or_else(|| "the directory's path isn't UTF-8".to_owned()),
        Ok(_) => Err("not a directory".to_owned()),
        Err(_) => Err("the directory no longer exists".to_owned()),
    });
    let sandbox_set = agent == Agent::Codex
        && std::fs::read_to_string(loc.codex.join("config.toml"))
            .ok()
            .and_then(|t| t.parse::<toml::Table>().ok())
            .is_some_and(|t| t.contains_key("sandbox_mode"));
    Reads {
        agent,
        candidates,
        resolved,
        sandbox_set,
    }
}

/// The agent's command: the configured one, or the first found in the usual places.
pub fn find_bin(agent: Agent, configured: Option<&Path>, home: &Path) -> Option<PathBuf> {
    if let Some(p) = configured {
        return Some(p.to_owned());
    }
    let name = agent.as_str();
    let mut dirs = vec![
        home.join(".local/bin"),
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ];
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path).filter(|d| d.is_absolute()));
    }
    dirs.into_iter().map(|d| d.join(name)).find(|p| {
        std::fs::metadata(p).is_ok_and(|m| {
            use std::os::unix::fs::PermissionsExt;
            m.is_file() && m.permissions().mode() & 0o111 != 0
        })
    })
}

/// The short id in `claude --bg` output (`backgrounded · <short id>`).
pub fn short_id(stdout: &str) -> Option<String> {
    stdout.lines().find_map(|l| {
        let rest = l.trim().strip_prefix("backgrounded")?;
        let id = rest.trim_start_matches(|c: char| !c.is_ascii_alphanumeric());
        let id: String = id
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();
        (!id.is_empty() && id.len() <= 64).then_some(id)
    })
}

/// The last non-empty line of a command's error output, for a failure reason.
pub fn last_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .map(|l| l.chars().take(300).collect())
}

fn first_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| l.chars().take(300).collect())
}

/// Something the runner does for the engine, after the engine's state is stored.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Starts the agent for launch `id`.
    Start {
        id: String,
        agent: Agent,
        cwd: String,
        worktree: bool,
        /// Codex: add `-s workspace-write`.
        sandbox_flag: bool,
    },
    /// Stops what launch `id` started: `claude stop <short id>`, or the `exec` process.
    Stop {
        id: String,
        agent: Agent,
        short_id: Option<String>,
    },
    /// Codex: wakes the thread of launch `id`.
    Wake {
        id: String,
        wake: String,
        thread: String,
        cwd: String,
    },
    /// After a restart: terminates `exec` processes left with these launch ids' markers.
    KillLeftovers { ids: Vec<String> },
}

/// What the runner reports back.
pub trait Report: Send + Sync + 'static {
    /// `claude --bg` succeeded (with its short id), or `exec` started (with its pid).
    fn started(&self, id: &str, short_id: Option<String>, pid: Option<i64>);
    /// The agent's command failed before the launch was bound, or couldn't be started.
    fn start_failed(&self, id: &str, reason: String);
    /// Codex: `exec` exited.
    fn exec_exited(&self, id: &str, reason: Option<String>);
    fn bind_timeout(&self, id: &str);
    fn wake_failed(&self, id: &str, wake: &str, reason: String);
    fn wake_timeout(&self, id: &str, wake: &str);
}

/// The agents' commands, from the config.
#[derive(Debug, Clone)]
pub struct Bins {
    pub claude: Option<PathBuf>,
    pub codex: Option<PathBuf>,
    pub home: PathBuf,
}

impl Bins {
    fn get(&self, agent: Agent) -> Option<PathBuf> {
        let configured = match agent {
            Agent::Claude => self.claude.as_deref(),
            Agent::Codex => self.codex.as_deref(),
        };
        find_bin(agent, configured, &self.home)
    }
}

/// Runs a command to its end within `COMMAND_TIMEOUT`: (success, stdout, stderr).
async fn run_command(mut cmd: tokio::process::Command) -> std::io::Result<(bool, String, String)> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = cmd.spawn()?;
    match tokio::time::timeout(COMMAND_TIMEOUT, child.wait_with_output()).await {
        Ok(out) => {
            let out = out?;
            Ok((
                out.status.success(),
                String::from_utf8_lossy(&out.stdout).into_owned(),
                String::from_utf8_lossy(&out.stderr).into_owned(),
            ))
        }
        Err(_) => Err(std::io::Error::other("it took too long")),
    }
}

/// The runner: carries out actions one after another, off the engine lock.
pub struct Runner {
    bins: Bins,
    report: Arc<dyn Report>,
    /// Running `exec` processes, by launch id.
    execs: Arc<Mutex<HashMap<String, u32>>>,
}

impl Runner {
    pub fn new(bins: Bins, report: Arc<dyn Report>) -> Self {
        Self {
            bins,
            report,
            execs: Arc::default(),
        }
    }

    pub async fn run(self, mut rx: mpsc::UnboundedReceiver<Action>) {
        while let Some(a) = rx.recv().await {
            self.act(a).await;
        }
    }

    async fn act(&self, a: Action) {
        match a {
            Action::Start {
                id,
                agent,
                cwd,
                worktree,
                sandbox_flag,
            } => {
                let report = self.report.clone();
                let timer = id.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(BIND_TIMEOUT).await;
                    report.bind_timeout(&timer);
                });
                let Some(bin) = self.bins.get(agent) else {
                    self.report
                        .start_failed(&id, format!("the {} command wasn't found", agent.as_str()));
                    return;
                };
                match agent {
                    Agent::Claude => self.start_claude(&id, &bin, &cwd, worktree).await,
                    Agent::Codex => self.start_codex(&id, &bin, &cwd, worktree, sandbox_flag),
                }
            }
            Action::Stop {
                id,
                agent,
                short_id,
            } => match agent {
                Agent::Claude => {
                    let (Some(short), Some(bin)) = (short_id, self.bins.get(agent)) else {
                        return;
                    };
                    let mut cmd = tokio::process::Command::new(bin);
                    cmd.args(["stop", &short]);
                    match run_command(cmd).await {
                        Ok((true, _, _)) => tracing::info!(launch = %id, "claude stop ran"),
                        Ok((false, _, err)) => {
                            tracing::warn!(launch = %id, error = %err.trim(), "claude stop failed")
                        }
                        Err(e) => tracing::warn!(launch = %id, error = %e, "claude stop failed"),
                    }
                }
                Agent::Codex => {
                    let pid = self
                        .execs
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&id)
                        .copied();
                    if let Some(pid) = pid {
                        // Ours and still running: the waiting task removes it at its exit.
                        unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
                    }
                }
            },
            Action::Wake {
                id,
                wake,
                thread,
                cwd,
            } => {
                let report = self.report.clone();
                let (timer, timer_wake) = (id.clone(), wake.clone());
                tokio::spawn(async move {
                    tokio::time::sleep(WAKE_TIMEOUT).await;
                    report.wake_timeout(&timer, &timer_wake);
                });
                let Some(bin) = self.bins.get(Agent::Codex) else {
                    self.report
                        .wake_failed(&id, &wake, "the codex command wasn't found".into());
                    return;
                };
                let mut start = tokio::process::Command::new(&bin);
                start
                    .args(["app-server", "daemon", "start"])
                    .current_dir(&cwd);
                match run_command(start).await {
                    Ok((true, _, _)) => {}
                    Ok((false, _, err)) => {
                        let why = last_line(&err).unwrap_or_else(|| "it failed".into());
                        self.report.wake_failed(
                            &id,
                            &wake,
                            format!("Codex's local app-server didn't start: {why}"),
                        );
                        return;
                    }
                    Err(e) => {
                        self.report.wake_failed(
                            &id,
                            &wake,
                            format!("Codex's local app-server didn't start: {e}"),
                        );
                        return;
                    }
                }
                let mut queue = tokio::process::Command::new(&bin);
                queue
                    .args([
                        "queue",
                        "--thread",
                        &thread,
                        "--message",
                        &wake_prompt(&wake),
                        "--resume",
                    ])
                    .current_dir(&cwd);
                match run_command(queue).await {
                    Ok((true, out, err))
                        if !format!("{out}\n{err}").contains("could not resume") => {}
                    Ok((_, out, err)) => {
                        let why = last_line(&err)
                            .or_else(|| last_line(&out))
                            .unwrap_or_else(|| "codex queue failed".into());
                        self.report.wake_failed(&id, &wake, why);
                    }
                    Err(e) => self
                        .report
                        .wake_failed(&id, &wake, format!("codex queue: {e}")),
                }
            }
            Action::KillLeftovers { ids } => kill_leftovers(&ids).await,
        }
    }

    async fn start_claude(&self, id: &str, bin: &Path, cwd: &str, worktree: bool) {
        let mut cmd = tokio::process::Command::new(bin);
        cmd.arg("--bg");
        if worktree {
            cmd.arg("--worktree");
        }
        cmd.arg(launch_prompt(id)).current_dir(cwd);
        match run_command(cmd).await {
            Ok((true, out, _)) => self.report.started(id, short_id(&out), None),
            Ok((false, out, err)) => {
                let why = first_line(&err)
                    .or_else(|| first_line(&out))
                    .unwrap_or_else(|| "claude --bg failed".into());
                self.report.start_failed(id, why);
            }
            Err(e) => self.report.start_failed(id, format!("claude --bg: {e}")),
        }
    }

    fn start_codex(&self, id: &str, bin: &Path, cwd: &str, worktree: bool, sandbox_flag: bool) {
        let mut cmd = tokio::process::Command::new(bin);
        cmd.args(["exec", "--skip-git-repo-check"]);
        if worktree {
            cmd.arg("--worktree");
        }
        if sandbox_flag {
            cmd.args(["-s", "workspace-write"]);
        }
        cmd.arg("-C")
            .arg(cwd)
            .arg(launch_prompt(id))
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                self.report.start_failed(id, format!("codex exec: {e}"));
                return;
            }
        };
        let pid = child.id();
        if let Some(pid) = pid {
            self.execs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id.to_owned(), pid);
        }
        self.report.started(id, None, pid.map(i64::from));
        let (report, execs, id) = (self.report.clone(), self.execs.clone(), id.to_owned());
        tokio::spawn(async move {
            // Keep only the end of the error output, for the reason.
            let mut tail = Vec::new();
            if let Some(mut err) = child.stderr.take() {
                let mut buf = [0u8; 8192];
                while let Ok(n) = err.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    tail.extend_from_slice(&buf[..n]);
                    if tail.len() > 16 * 1024 {
                        tail.drain(..tail.len() - 16 * 1024);
                    }
                }
            }
            let status = child.wait().await;
            execs.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
            let ok = status.as_ref().is_ok_and(|s| s.success());
            let reason = (!ok).then(|| {
                last_line(&String::from_utf8_lossy(&tail))
                    .unwrap_or_else(|| "codex exec ended".into())
            });
            report.exec_exited(&id, reason);
        });
    }
}

/// Terminates processes whose command line runs `exec` with the marker of one of `ids`.
async fn kill_leftovers(ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    let mut ps = tokio::process::Command::new("/bin/ps");
    ps.args(["-axww", "-o", "pid=,command="]);
    let Ok((true, out, _)) = run_command(ps).await else {
        tracing::warn!("cannot list processes to end leftover launches");
        return;
    };
    let me = std::process::id();
    for line in out.lines() {
        let line = line.trim_start();
        let Some((pid, command)) = line.split_once(' ') else {
            continue;
        };
        let Ok(pid) = pid.parse::<u32>() else {
            continue;
        };
        if pid == me || !command.contains(" exec ") {
            continue;
        }
        if ids
            .iter()
            .any(|id| command.contains(&format!("[rca {id}]")))
        {
            tracing::info!(pid, "ending an exec left from before the restart");
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
        }
    }
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markers() {
        let id = new_id();
        assert!(is_id(&id));
        assert_eq!(
            marker(&launch_prompt(&id)),
            Some(Some(Marker::Launch(id.clone())))
        );
        assert_eq!(marker(&wake_prompt(&id)), Some(Some(Marker::Wake(id))));
        assert_eq!(marker("[rca nope] x"), Some(None));
        assert_eq!(marker("[rca-wake ABCDEFGH] x"), Some(None));
        assert_eq!(marker("hello [rca abcdefgh]"), None);
        assert!(!is_marked("[rcax abcdefgh]"));
    }

    #[test]
    fn short_ids_from_bg_output() {
        let out = "backgrounded · b3372839\n  claude agents             list sessions\n  claude attach b3372839    open in this terminal\n";
        assert_eq!(short_id(out).as_deref(), Some("b3372839"));
        assert_eq!(short_id("nothing here"), None);
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn candidates_from_both_histories() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let loc = Locations {
            home: root.join("home"),
            claude: root.join("claude"),
            codex: root.join("codex"),
        };
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let plain = root.join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::create_dir_all(&loc.home).unwrap();
        let wt = repo.join(".claude/worktrees/x");
        std::fs::create_dir_all(&wt).unwrap();
        let line = |cwd: &Path| {
            format!(
                "{{\"type\":\"user\",\"cwd\":{:?}}}\n",
                cwd.to_str().unwrap()
            )
        };
        write(
            &loc.claude.join("projects/a/1.jsonl"),
            &format!("{{\"type\":\"summary\"}}\n{}", line(&repo)),
        );
        write(&loc.claude.join("projects/b/2.jsonl"), &line(&plain));
        write(&loc.claude.join("projects/c/3.jsonl"), &line(&wt));
        write(
            &loc.claude.join("projects/d/4.jsonl"),
            &line(&root.join("gone")),
        );
        write(&loc.claude.join("projects/e/5.jsonl"), &line(&loc.home));
        let c = history(Agent::Claude, &loc);
        let paths: Vec<&str> = c.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(paths.len(), 2, "{paths:?}");
        assert!(
            c.iter()
                .any(|c| c.path == repo.to_str().unwrap() && c.git && c.name == "repo")
        );
        assert!(
            c.iter()
                .any(|c| c.path == plain.to_str().unwrap() && !c.git)
        );

        let meta = |cwd: &Path| {
            format!(
                "{{\"type\":\"session_meta\",\"payload\":{{\"cwd\":{:?}}}}}\n",
                cwd.to_str().unwrap()
            )
        };
        write(
            &loc.codex.join("sessions/2026/12/14/rollout-a.jsonl"),
            &meta(&plain),
        );
        write(
            &loc.codex.join("sessions/2026/12/15/rollout-b.jsonl"),
            &meta(&repo),
        );
        write(
            &loc.codex.join("sessions/2026/12/15/rollout-c.jsonl"),
            &meta(&loc.codex.join("worktrees/1/repo")),
        );
        let c = history(Agent::Codex, &loc);
        assert_eq!(c.len(), 2);
        let (p, next) = page(&c, Some("PLAIN"), None).unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(next, None);
        assert!(page(&c, None, Some("x")).is_none());

        let r = read(Agent::Codex, Some(plain.to_str().unwrap()), &loc);
        assert_eq!(r.resolved, Some(Ok(plain.to_str().unwrap().to_owned())));
        assert!(!r.sandbox_set);
        write(
            &loc.codex.join("config.toml"),
            "sandbox_mode = \"read-only\"\n",
        );
        assert!(read(Agent::Codex, None, &loc).sandbox_set);
        assert!(
            read(Agent::Codex, Some("/no/such/dir"), &loc)
                .resolved
                .unwrap()
                .is_err()
        );
    }

    #[test]
    fn pages_of_fifty() {
        let all: Vec<Candidate> = (0..120)
            .map(|i| Candidate {
                name: format!("d{i}"),
                path: format!("/d{i}"),
                last_used: 1000 - i,
                git: false,
            })
            .collect();
        let (p, next) = page(&all, None, None).unwrap();
        assert_eq!((p.len(), next.as_deref()), (50, Some("50")));
        let (p, next) = page(&all, None, Some("100")).unwrap();
        assert_eq!((p.len(), next), (20, None));
    }
}
