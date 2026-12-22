//! Launches from devices (docs/spec/02-agent-adapters.md#launching-sessions-from-a-device):
//! candidates from the agents' own history, launch ids and markers, and the runner that
//! starts and stops the agents' commands off the engine lock.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use denrei_proto::Text;
use denrei_proto::{Agent, LaunchSettings};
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

pub mod agents;
pub mod codex;
pub mod git;
pub mod history;
pub mod models;
pub mod settings;
pub mod slash;

/// `n` random characters of lowercase base32, from the OS's random source.
pub(crate) fn random_chars(n: usize) -> String {
    use rand_core::RngCore;
    let mut bytes = vec![0u8; n];
    rand_core::OsRng.fill_bytes(&mut bytes);
    bytes
        .iter()
        .map(|b| ID_CHARS[(*b & 31) as usize] as char)
        .collect()
}

/// A new launch or wake id: 8 random characters of lowercase base32.
pub fn new_id() -> String {
    random_chars(8)
}

/// Characters of a launch's secret.
const SECRET_LEN: usize = 32;

/// A new launch secret: 32 random characters of lowercase base32 (160 bits). Its marker is
/// what binds the launch; it is never sent to devices or logged.
pub fn new_secret() -> String {
    random_chars(SECRET_LEN)
}

fn is_id(s: &str) -> bool {
    s.len() == 8 && s.bytes().all(|b| ID_CHARS.contains(&b))
}

fn is_secret(s: &str) -> bool {
    s.len() == SECRET_LEN && s.bytes().all(|b| ID_CHARS.contains(&b))
}

/// Whether `id` is a UUID in its usual form (lowercase or not): a session id the agent
/// gave its hooks, taken as a positional argument (or an option's value) only then, so it
/// can never read as a flag.
pub fn is_uuid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// Whether secrets `a` and `b` are equal, in a time that depends only on their lengths.
pub fn same_secret(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

/// What a marked prompt carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Marker {
    /// `[denrei <launch secret>]`: the first prompt of a launch.
    Launch(String),
    /// `[denrei-wake <wake id>]`: a Codex resume confirmation.
    Wake(String),
}

/// The marker a prompt starts with. A prompt that starts with either form, well formed or
/// not, is marked: `Some(None)` is a malformed marker.
pub fn marker(prompt: &str) -> Option<Option<Marker>> {
    let (rest, wake) = if let Some(r) = prompt.strip_prefix("[denrei-wake ") {
        (r, true)
    } else {
        (prompt.strip_prefix("[denrei ")?, false)
    };
    let id = rest
        .split_once(']')
        .map(|(id, _)| id)
        .filter(|id| if wake { is_id(id) } else { is_secret(id) });
    Some(id.map(|id| {
        if wake {
            Marker::Wake(id.to_owned())
        } else {
            Marker::Launch(id.to_owned())
        }
    }))
}

/// Whether a prompt is denrei's own (`[denrei <id>]` or `[denrei-wake <id>]`).
pub fn is_marked(prompt: &str) -> bool {
    marker(prompt).is_some()
}

/// The first prompt of launch `id`.
pub fn launch_prompt(secret: &str) -> String {
    format!("[denrei {secret}] denrei launch check. Do not use tools; reply only 'ready'.")
}

/// The message of wake `id`.
pub fn wake_prompt(id: &str) -> String {
    format!("[denrei-wake {id}] denrei resume check. Do not use tools; reply only 'ready'.")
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

/// Opens `path` if it is a regular file (not a link), without blocking on a FIFO or a
/// device: the check is on the opened file, so it can't be swapped in between.
fn open_regular(path: &Path) -> Option<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}

/// The first lines of a regular file.
fn head_lines(path: &Path) -> Vec<String> {
    let Some(file) = open_regular(path) else {
        return Vec::new();
    };
    BufReader::new(file.take(MAX_HEAD))
        .lines()
        .take(MAX_LINES)
        .map_while(Result::ok)
        .collect()
}

/// The `cwd` of the first record of a Claude transcript that has one, among its first
/// lines (read up to that record only).
fn claude_cwd(path: &Path) -> Option<String> {
    let file = open_regular(path)?;
    BufReader::new(file.take(MAX_HEAD))
        .lines()
        .take(MAX_LINES)
        .map_while(Result::ok)
        .find_map(|l| {
            let v: serde_json::Value = serde_json::from_str(&l).ok()?;
            v.get("cwd")?.as_str().map(str::to_owned)
        })
}

/// What is in directory `dir`: its directories, or its regular files, that are what they
/// are and not links to one (the kind is read without following a link). Listed from the
/// root of an agent's history down, it keeps the reads inside that root.
fn entries(dir: &Path, dirs: bool) -> Vec<PathBuf> {
    let Ok(list) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    list.flatten()
        .filter(|e| {
            e.file_type()
                .is_ok_and(|t| if dirs { t.is_dir() } else { t.is_file() })
        })
        .map(|e| e.path())
        .collect()
}

/// `entries` of `root`, the root of an agent's history (`projects`, `sessions`), when that
/// root is a directory and not a link to one (read without following a link). A root that
/// is a link may lead anywhere, so it holds nothing.
fn root_entries(root: &Path, dirs: bool) -> Vec<PathBuf> {
    match std::fs::symlink_metadata(root) {
        Ok(meta) if meta.is_dir() => entries(root, dirs),
        _ => Vec::new(),
    }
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

/// Claude: each project directory, with the directory of its newest transcript and when
/// that was written.
fn claude_projects(loc: &Locations) -> Vec<(PathBuf, String, i64)> {
    let mut out = Vec::new();
    for project in root_entries(&loc.claude.join("projects"), true) {
        let newest = entries(&project, false)
            .into_iter()
            .filter(|f| f.extension().is_some_and(|e| e == "jsonl"))
            .filter_map(|f| {
                let meta = std::fs::symlink_metadata(&f).ok()?;
                meta.is_file().then(|| (mtime_ms(&meta), f))
            })
            .max();
        if let Some((at, path)) = newest
            && let Some(cwd) = claude_cwd(&path)
        {
            out.push((project, cwd, at));
        }
    }
    out
}

/// Claude: for each project, the directory of its newest transcript.
fn claude_history(loc: &Locations) -> Vec<(String, i64)> {
    claude_projects(loc)
        .into_iter()
        .map(|(_, cwd, at)| (cwd, at))
        .collect()
}

/// Codex: the newest rollouts, at most `MAX_ROLLOUTS`, newest first.
fn codex_rollouts(loc: &Locations) -> Vec<PathBuf> {
    // sessions/YYYY/MM/DD/rollout-<time>-<id>.jsonl: names sort by time.
    fn sorted(mut v: Vec<PathBuf>) -> Vec<PathBuf> {
        v.sort();
        v.reverse();
        v
    }
    let mut files = Vec::new();
    'outer: for year in sorted(root_entries(&loc.codex.join("sessions"), true)) {
        for month in sorted(entries(&year, true)) {
            for day in sorted(entries(&month, true)) {
                for f in sorted(entries(&day, false)) {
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
}

/// Codex: the directories of the newest rollouts.
fn codex_history(loc: &Locations) -> Vec<(String, i64)> {
    codex_rollouts(loc)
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

/// The candidates of `agent`, newest first. Paths are resolved (links followed), and the
/// checks apply to where they lead.
pub fn history(agent: Agent, loc: &Locations) -> Vec<Candidate> {
    let raw = match agent {
        Agent::Claude => claude_history(loc),
        Agent::Codex => codex_history(loc),
    };
    let home = std::fs::canonicalize(&loc.home).unwrap_or_else(|_| loc.home.clone());
    let codex_worktrees = std::fs::canonicalize(&loc.codex)
        .unwrap_or_else(|_| loc.codex.clone())
        .join("worktrees");
    let mut resolved: HashMap<String, Option<String>> = HashMap::new();
    let mut newest: HashMap<String, i64> = HashMap::new();
    for (path, at) in raw {
        let real = resolved
            .entry(path.clone())
            .or_insert_with(|| {
                if !Path::new(&path).is_absolute() {
                    return None;
                }
                let r = std::fs::canonicalize(&path).ok()?;
                r.is_dir().then(|| r.to_str().map(str::to_owned))?
            })
            .clone();
        let Some(real) = real else {
            continue;
        };
        let e = newest.entry(real).or_insert(at);
        *e = (*e).max(at);
    }
    let mut out: Vec<Candidate> = newest
        .into_iter()
        .filter(|(path, _)| {
            let p = Path::new(path);
            p != Path::new("/")
                && p != home
                && !path.contains("/.claude/worktrees/")
                && !p.starts_with(&codex_worktrees)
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

/// The encoded size a page of candidates stays within (a result must fit one record).
const PAGE_BYTES: usize = 128 * 1024;

/// One page of candidates: those whose path contains `query` (ignoring case), from
/// `cursor` on, at most `PAGE` of them and `PAGE_BYTES` encoded (but at least one).
/// Returns the page and the cursor of the next one.
pub fn page(
    all: &[Candidate],
    query: Option<&str>,
    cursor: Option<&str>,
) -> Option<(Vec<Candidate>, Option<String>)> {
    let start = match cursor {
        Some(c) => c.parse::<usize>().ok().filter(|&n| n <= all.len())?,
        None => 0,
    };
    let q = query.map(str::to_lowercase).filter(|q| !q.is_empty());
    let matching: Vec<&Candidate> = all
        .iter()
        .filter(|c| q.as_ref().is_none_or(|q| c.path.to_lowercase().contains(q)))
        .collect();
    let mut page = Vec::new();
    let mut bytes = 0;
    for c in matching.iter().skip(start).take(PAGE) {
        let size = serde_json::to_vec(c).map_or(0, |v| v.len()) + 1;
        if !page.is_empty() && bytes + size > PAGE_BYTES {
            break;
        }
        bytes += size;
        page.push((*c).clone());
    }
    let end = start + page.len();
    let next = (end < matching.len()).then(|| end.to_string());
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
    /// Codex: the `sandbox_mode` `config.toml` sets (`""`: set, but not to a string).
    pub sandbox_mode: Option<String>,
    /// `launch.start`: the repository's Git directory for the resolved path.
    pub git_dir: Option<PathBuf>,
    /// `launch.candidates`: the page asked for, made off the lock too (`None` inside: not a
    /// cursor of these candidates).
    pub page: Option<Option<(Vec<Candidate>, Option<String>)>>,
    /// `launch.start` with `resume`: the directory the conversation goes on in, or why it
    /// can't.
    pub resume: Option<Result<String, Text>>,
    /// Claude Code, for `resume`: the conversation's title as its transcript has it.
    pub resume_title: Option<String>,
    /// `launch.start` with `resume` whose path isn't a candidate: the candidate it stands
    /// for, the path being a worktree an agent made of that candidate's repository.
    pub resume_candidate: Option<String>,
    /// `launch.history`: the page asked for (`None` inside: not a cursor of this list), or
    /// why it couldn't be read.
    pub conversations: Option<Result<Option<HistoryPage>, Text>>,
    /// Claude Code, for `resume` and `launch.history`: what `claude agents --json --all`
    /// printed (`None` inside: it couldn't be read).
    pub agents: Option<Option<Vec<u8>>>,
    /// `launch.history`: the worktrees agents made of the directory's repository, whose
    /// conversations are listed with the directory's (`history::agent_worktrees`).
    pub worktrees: Vec<String>,
    /// Claude Code, read right after `agents`: its background service is known gone
    /// (`claude_service_gone`), so no background process runs.
    pub service_gone: bool,
}

/// A page of past conversations, and the cursor of the next.
pub type HistoryPage = (Vec<history::Past>, Option<String>);

impl Reads {
    /// The candidate the command's path is, where it leads: the path itself, or for a
    /// resume, the candidate whose agent-made worktree it is (`resume_candidate`).
    pub fn candidate(&self) -> Option<&Candidate> {
        let real = self.resolved.as_ref()?.as_ref().ok()?;
        let all = self.candidates.as_ref()?;
        all.iter().find(|c| &c.path == real).or_else(|| {
            let stands_for = self.resume_candidate.as_ref()?;
            all.iter().find(|c| &c.path == stands_for)
        })
    }

    /// Makes the page `query` and `cursor` ask for.
    pub fn paged(mut self, query: Option<&str>, cursor: Option<&str>) -> Self {
        self.page = self
            .candidates
            .as_deref()
            .map(|all| page(all, query, cursor));
        self
    }
}

/// The repository's Git directory for a directory in a work tree: the `.git` directory
/// above it; the directory a `.git` file names (`gitdir: <path>`, a repository made with
/// `--separate-git-dir`); or for a linked worktree, whose `.git` file names
/// `<repository's Git directory>/worktrees/<name>`, the repository's, once that names the
/// worktree back (its `gitdir` file). `None` outside Git, or when it can't be read.
fn common_git_dir(dir: &Path) -> Option<PathBuf> {
    let read = |p: &Path| {
        let mut text = String::new();
        open_regular(p)?.take(4096).read_to_string(&mut text).ok()?;
        Some(text)
    };
    for d in dir.ancestors() {
        let git = d.join(".git");
        let Ok(meta) = std::fs::symlink_metadata(&git) else {
            continue;
        };
        if meta.is_dir() {
            return git.canonicalize().ok();
        }
        let named = read(&git)?;
        let named = named
            .lines()
            .next()?
            .strip_prefix("gitdir:")?
            .trim()
            .to_owned();
        let gitdir = d.join(named).canonicalize().ok()?;
        // Without a `commondir`, the repository's own Git directory (`--separate-git-dir`).
        let Some(common) = read(&gitdir.join("commondir")) else {
            return Some(gitdir);
        };
        // A linked worktree the repository knows: its record, under the common directory's
        // `worktrees/`, names this `.git` file (paths in it may be relative to the record).
        let common = gitdir
            .join(common.lines().next()?.trim())
            .canonicalize()
            .ok()?;
        if gitdir.parent()? != common.join("worktrees") {
            return None;
        }
        let back = read(&gitdir.join("gitdir"))?;
        let back = gitdir
            .join(back.lines().next()?.trim())
            .canonicalize()
            .ok()?;
        if back != git.canonicalize().ok()? {
            return None;
        }
        return Some(common);
    }
    None
}

/// The root of the linked worktree directory `dir` is in: the nearest directory at or
/// above it that has a `.git`, when that `.git` is a file naming a worktree record of a
/// repository (`<common>/worktrees/<name>`, with a `commondir`) whose `gitdir` names that
/// `.git` back. `None` for the main work tree, a directory merely below one, a repository
/// made with `--separate-git-dir`, or outside Git.
pub fn linked_worktree_root(dir: &Path) -> Option<PathBuf> {
    for d in dir.ancestors() {
        let git = d.join(".git");
        let Ok(meta) = std::fs::symlink_metadata(&git) else {
            continue;
        };
        if !meta.is_file() {
            return None;
        }
        let mut text = String::new();
        open_regular(&git)?
            .take(4096)
            .read_to_string(&mut text)
            .ok()?;
        let named = text
            .lines()
            .next()?
            .strip_prefix("gitdir:")?
            .trim()
            .to_owned();
        let record = d.join(named).canonicalize().ok()?;
        open_regular(&record.join("commondir"))?;
        // `common_git_dir` checks the record and that it names this `.git` back.
        common_git_dir(d)?;
        return Some(d.to_owned());
    }
    None
}

/// Whether directory `cwd` is in a work tree of the repository directory `dir` is in.
pub fn worktree_of(cwd: &Path, dir: &Path) -> bool {
    matches!((common_git_dir(cwd), common_git_dir(dir)), (Some(a), Some(b)) if a == b)
}

/// Where a session asking to bind a launch runs, read off the engine lock.
#[derive(Debug, Clone)]
pub struct BindDir {
    /// The hook's `cwd`, as given.
    pub given: String,
    /// It resolved; `None` when it can't be.
    pub real: Option<PathBuf>,
    /// The repository's Git directory for it (`common_git_dir`).
    pub git: Option<PathBuf>,
}

/// Reads where a session in `cwd` runs. Blocking.
pub fn bind_dir(cwd: &str) -> BindDir {
    let real = std::fs::canonicalize(cwd).ok();
    let git = real.as_deref().and_then(common_git_dir);
    BindDir {
        given: cwd.to_owned(),
        real,
        git,
    }
}

/// The real path of directory `p`.
pub fn resolve_dir(p: &str) -> Result<String, String> {
    match std::fs::canonicalize(p) {
        Ok(r) if r.is_dir() => r
            .to_str()
            .map(str::to_owned)
            .ok_or_else(|| "the directory's path isn't UTF-8".to_owned()),
        Ok(_) => Err("not a directory".to_owned()),
        Err(_) => Err("the directory no longer exists".to_owned()),
    }
}

/// What a directory is, beyond its path: its device and inode.
pub type DirId = (u64, u64);

/// The identity of directory `cwd` while it is still there under that path as it is (no
/// link on the way). A restart checks that it is the same right before each step, so a
/// directory replaced under the same path is told too.
pub fn dir_identity(cwd: &str) -> Option<DirId> {
    use std::os::unix::fs::MetadataExt;
    if resolve_dir(cwd).as_deref() != Ok(cwd) {
        return None;
    }
    let m = std::fs::metadata(cwd).ok()?;
    Some((m.dev(), m.ino()))
}

/// Reads what `launch.candidates` or `launch.start` (for `path`) needs. Blocking.
pub fn read(agent: Agent, path: Option<&str>, loc: &Locations) -> Reads {
    let candidates = Some(history(agent, loc));
    let resolved = path.map(resolve_dir);
    // Only a start needs Codex's config.
    let sandbox_mode = (agent == Agent::Codex && path.is_some())
        .then(|| open_regular(&loc.codex.join("config.toml")))
        .flatten()
        .and_then(|f| {
            let mut text = String::new();
            f.take(1 << 20).read_to_string(&mut text).ok()?;
            text.parse::<toml::Table>().ok()
        })
        .and_then(|t| {
            t.get("sandbox_mode")
                .map(|v| v.as_str().unwrap_or_default().to_owned())
        });
    let git_dir = resolved
        .as_ref()
        .and_then(|r| r.as_deref().ok())
        .and_then(|p| common_git_dir(Path::new(p)));
    Reads {
        agent,
        candidates,
        resolved,
        sandbox_mode,
        git_dir,
        page: None,
        resume: None,
        resume_title: None,
        resume_candidate: None,
        conversations: None,
        agents: None,
        worktrees: Vec::new(),
        service_gone: false,
    }
}

impl Reads {
    /// What `launch.start` with `resume` (the conversation's id), or Claude Code's
    /// `launch.history` (its `cursor`), reads besides, in the directory named (resolved).
    /// Blocking.
    pub fn with_history(
        mut self,
        resume: Option<&str>,
        history: Option<Option<&str>>,
        loc: &Locations,
    ) -> Self {
        let Some(Ok(dir)) = self.resolved.clone() else {
            return self;
        };
        if let Some(id) = resume {
            let candidates = self.candidates.as_deref().unwrap_or_default();
            if !candidates.iter().any(|c| c.path == dir) {
                self.resume_candidate = history::worktree_candidate(&dir, candidates, loc);
            }
            let recorded = match self.agent {
                Agent::Claude => history::claude_transcript(loc, id).map(|path| {
                    self.resume_title = history::claude_title(&path);
                    claude_cwd(&path)
                }),
                Agent::Codex => history::codex_conversation_cwd(loc, id),
            };
            self.resume = Some(match recorded {
                None => Err(Text::resume_not_found()),
                Some(None) => Err(Text::resume_other_dir()),
                Some(Some(cwd)) => history::resume_dir(&cwd, &dir, loc),
            });
        }
        if let Some(cursor) = history {
            self.worktrees = history::agent_worktrees(&dir, loc);
            if self.agent == Agent::Claude {
                self.conversations =
                    Some(Ok(history::claude_page(loc, &dir, &self.worktrees, cursor)));
            }
        }
        self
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
        /// The marker's secret (not shown in `Debug`).
        secret: Secret,
        agent: Agent,
        cwd: String,
        worktree: bool,
        /// Codex: add `-s workspace-write`.
        sandbox_flag: bool,
        /// The device's model, effort and mode, checked.
        settings: LaunchSettings,
        /// The thread it continues.
        resume: Option<String>,
    },
    /// Stops the `exec` process launch `id` started.
    Stop { id: String },
    /// Codex: wakes the thread of launch `id`. With `settings`, the wake's turn switches the
    /// thread to them (`codex exec resume --remote`), as an `exec` of the launch.
    Wake {
        id: String,
        wake: String,
        thread: String,
        cwd: String,
        settings: Option<LaunchSettings>,
    },
    /// What built-in `name` of `agent` says, for session `sid` (`session.command`
    /// `command_id`, with `args`): Claude Code's `/context` and `/btw` of the session
    /// `resume` names, on a fork of it in `cwd`, and its `/usage`; `/diff` in `cwd`; Codex's
    /// `/review` of what changed in `cwd`.
    CommandReport {
        sid: String,
        command_id: String,
        agent: Agent,
        name: String,
        resume: Option<String>,
        cwd: String,
        args: String,
    },
    /// Codex: `/compact` of launch `id`'s thread `thread` (its session in `cwd`), as
    /// `token`; reported with `codex_compacted`.
    CodexCompact {
        id: String,
        token: String,
        thread: String,
        cwd: String,
    },
    /// After a restart: terminates `exec` processes these launches left, then carries out
    /// `then` (the wakes that need the threads free).
    KillLeftovers {
        launches: Vec<Leftover>,
        then: Vec<Action>,
    },
    /// Launch `id` is over: its timers end.
    Forget { id: String },
}

/// A launch secret, kept out of `Debug` output.
#[derive(Clone, PartialEq)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// What identifies a running `exec`: its pid, its start time and its executable.
#[derive(Debug, Clone, PartialEq)]
pub struct ExecIdentity {
    pub pid: i64,
    pub start: String,
    pub exe: String,
}

/// A Codex launch whose `exec` may have outlived the daemon: the `exec` as it was started.
#[derive(Debug, Clone, PartialEq)]
pub struct Leftover {
    pub id: String,
    pub secret: Secret,
    pub exec: ExecIdentity,
}

/// What the runner reports back.
pub trait Report: Send + Sync + 'static {
    /// Whether launch `id` is still to be started (it may have been ended meanwhile).
    fn wanted(&self, id: &str) -> bool;
    /// Whether wake `wake` of launch `id` is still the one in flight.
    fn wake_wanted(&self, id: &str, wake: &str) -> bool;
    /// `claude --bg` succeeded (with its short id), or `exec` started (with its identity).
    fn started(&self, id: &str, exec: Option<ExecIdentity>);
    /// Codex: `exec` turned out to run another executable (it replaced itself).
    fn exec_settled(&self, id: &str, exec: ExecIdentity);
    /// The agent's command failed before the launch was bound, or couldn't be started.
    fn start_failed(&self, id: &str, reason: Text);
    /// Codex: `exec` exited.
    fn exec_exited(&self, id: &str, reason: Option<Text>);
    /// What launch `id` started was stopped (or is gone).
    fn stopped(&self, id: &str);
    fn bind_timeout(&self, id: &str);
    fn wake_failed(&self, id: &str, wake: &str, reason: Text);
    /// Codex: settings wake `wake` of launch `id` set the permission mode, model and effort
    /// on the thread, before its `exec`: should that fail, the thread keeps them.
    fn settings_taken(&self, id: &str, wake: &str);
    /// Codex: settings wake `wake` of launch `id` is about to send the thread its permission
    /// mode. Until `settings_taken` or `mode_not_taken`, the mode Codex runs is unknown.
    fn mode_sending(&self, id: &str, wake: &str);
    /// Codex: the mode of settings wake `wake` wasn't taken (Codex refused it, or it was
    /// never sent).
    fn mode_not_taken(&self, id: &str, wake: &str);
    /// The wake's timeout: returns when to check again, if its turn may still be starting.
    fn wake_timeout(&self, id: &str, wake: &str) -> Option<Duration>;
    /// What launch `id` started couldn't be stopped (it is still to do).
    fn stop_failed(&self, id: &str, reason: Text);
    /// What built-in `name` of `session.command` `command_id` said for session `sid`, or why
    /// it said nothing.
    fn command_output(
        &self,
        sid: &str,
        command_id: &str,
        name: &str,
        args: &str,
        result: Result<slash::Output, Text>,
    );
    /// Whether `/compact` `token` of Codex launch `id` is still the one under way.
    fn codex_compact_wanted(&self, id: &str, token: &str) -> bool;
    /// `/compact` `token` of Codex launch `id` ended: compacted, or why not.
    fn codex_compacted(&self, id: &str, token: &str, result: Result<(), Text>);
}

/// The agents' commands, from the config or found where they are usually installed.
#[derive(Debug, Clone)]
pub struct Bins {
    pub claude: Option<PathBuf>,
    pub codex: Option<PathBuf>,
    pub home: PathBuf,
    /// Claude Code's configuration directory (`Locations::claude`).
    pub claude_config: PathBuf,
}

impl Bins {
    /// What `claude agents --json --all` prints (`None`: no `claude`, or it failed), for
    /// the conversations `launch.history` lists and the one `launch.start` resumes. It
    /// needs no terminal and starts nothing.
    pub async fn claude_agents(&self) -> Option<Vec<u8>> {
        let bin = self.get(Agent::Claude)?;
        models::run_in_place(&bin, &["agents", "--json", "--all"], agents::TIMEOUT)
            .await
            .inspect_err(|e| tracing::info!(error = %e, "claude agents failed"))
            .ok()
    }

    /// Whether Claude Code's background service is known gone (`claude_service_gone`).
    pub fn claude_service_gone(&self) -> bool {
        claude_service_gone(&self.claude_config)
    }

    /// Codex's threads in `dir` (`launch.history`); `None`: Codex rejected the cursor.
    pub async fn codex_threads(
        &self,
        dir: &str,
        worktrees: &[String],
        cursor: Option<&str>,
    ) -> Result<Option<HistoryPage>, Text> {
        let Some(bin) = self.get(Agent::Codex) else {
            return Err(Text::command_not_found("codex"));
        };
        history::codex_threads(&bin, dir, worktrees, cursor).await
    }

    /// Agent `agent`'s command: the configured one, or where it is usually installed.
    pub fn get(&self, agent: Agent) -> Option<PathBuf> {
        let configured = match agent {
            Agent::Claude => self.claude.as_deref(),
            Agent::Codex => self.codex.as_deref(),
        };
        find_bin(agent, configured, &self.home)
    }
}

/// The agents' commands (and `ps`) that run at once; the others wait for a place.
const MAX_COMMANDS: usize = 8;
static COMMAND_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(MAX_COMMANDS);
/// Output kept of each stream of a command: the start of its standard output (where
/// `claude --bg` names its session), the end of its error output (where the reason is).
const MAX_OUTPUT: usize = 64 * 1024;

/// Reads `r` to its end, keeping at most `MAX_OUTPUT` bytes: the first ones, or the last.
async fn read_capped(mut r: impl tokio::io::AsyncRead + Unpin, keep_end: bool) -> Vec<u8> {
    let mut kept = Vec::new();
    let mut buf = [0u8; 8192];
    while let Ok(n) = r.read(&mut buf).await {
        if n == 0 {
            break;
        }
        if keep_end {
            kept.extend_from_slice(&buf[..n]);
            if kept.len() > MAX_OUTPUT {
                kept.drain(..kept.len() - MAX_OUTPUT);
            }
        } else if kept.len() < MAX_OUTPUT {
            let room = MAX_OUTPUT - kept.len();
            kept.extend_from_slice(&buf[..n.min(room)]);
        }
    }
    kept
}

/// Runs a command to its end within `COMMAND_TIMEOUT`, once one of `MAX_COMMANDS` places
/// is free (waiting at most as long): (success, stdout, stderr).
async fn run_command(cmd: tokio::process::Command) -> std::io::Result<(bool, String, String)> {
    let _slot = place().await?;
    run_unthrottled(cmd).await
}

/// One of `MAX_COMMANDS` places, waiting at most `COMMAND_TIMEOUT` for it.
async fn place() -> std::io::Result<tokio::sync::SemaphorePermit<'static>> {
    match tokio::time::timeout(COMMAND_TIMEOUT, COMMAND_SLOTS.acquire()).await {
        Ok(Ok(slot)) => Ok(slot),
        Ok(Err(_)) => Err(std::io::Error::other("closed")),
        Err(_) => Err(std::io::Error::other("too many commands were running")),
    }
}

async fn run_unthrottled(
    mut cmd: tokio::process::Command,
) -> std::io::Result<(bool, String, String)> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    crate::paths::user_umask(&mut cmd);
    let mut child = cmd.spawn()?;
    let (out, err) = (child.stdout.take(), child.stderr.take());
    let run = async {
        let out = async {
            match out {
                Some(o) => read_capped(o, false).await,
                None => Vec::new(),
            }
        };
        let err = async {
            match err {
                Some(e) => read_capped(e, true).await,
                None => Vec::new(),
            }
        };
        let (out, err, status) = tokio::join!(out, err, child.wait());
        status.map(|st| (st.success(), out, err))
    };
    match tokio::time::timeout(COMMAND_TIMEOUT, run).await {
        Ok(r) => {
            let (ok, out, err) = r?;
            Ok((
                ok,
                String::from_utf8_lossy(&out).into_owned(),
                String::from_utf8_lossy(&err).into_owned(),
            ))
        }
        Err(_) => Err(std::io::Error::other("it took too long")),
    }
}

/// How long an `exec` asked to stop has before it is killed.
const STOP_GRACE: Duration = Duration::from_secs(10);

/// The runner: carries out actions off the engine lock, each in its own task, so a slow
/// command doesn't hold up the others.
#[derive(Clone)]
pub struct Runner {
    bins: Arc<Bins>,
    report: Arc<dyn Report>,
    /// Running `exec` processes by launch id: asking one to stop goes through the task that
    /// owns the child, so a pid is never signalled after it was reaped.
    execs: Arc<Mutex<HashMap<String, Arc<tokio::sync::Notify>>>>,
    /// The timers of each launch, ended when it is over (`Forget`).
    timers: Arc<Mutex<HashMap<String, Vec<tokio::task::AbortHandle>>>>,
}

impl Runner {
    pub fn new(bins: Bins, report: Arc<dyn Report>) -> Self {
        Self {
            bins: Arc::new(bins),
            report,
            execs: Arc::default(),
            timers: Arc::default(),
        }
    }

    /// Runs `f` after `after`, as a timer of launch `id`.
    fn timer(
        &self,
        id: &str,
        after: Duration,
        f: impl std::future::Future<Output = ()> + Send + 'static,
    ) {
        let task = tokio::spawn(async move {
            tokio::time::sleep(after).await;
            f.await;
        });
        let mut timers = self.timers.lock().unwrap_or_else(|e| e.into_inner());
        let list = timers.entry(id.to_owned()).or_default();
        list.retain(|t| !t.is_finished());
        list.push(task.abort_handle());
    }

    pub async fn run(self, mut rx: mpsc::UnboundedReceiver<Action>) {
        while let Some(a) = rx.recv().await {
            let me = self.clone();
            tokio::spawn(async move { me.act(a).await });
        }
    }

    async fn act(&self, a: Action) {
        match a {
            Action::Start {
                id,
                secret,
                agent,
                cwd,
                worktree,
                sandbox_flag,
                settings,
                resume,
            } => {
                let report = self.report.clone();
                let timer = id.clone();
                self.timer(&id, BIND_TIMEOUT, async move {
                    report.bind_timeout(&timer);
                });
                if !self.report.wanted(&id) {
                    // Ended before it started: nothing to stop.
                    self.report.stopped(&id);
                    return;
                }
                // The directory checked is the one started in.
                if resolve_dir(&cwd).as_deref() != Ok(cwd.as_str()) {
                    self.report.start_failed(&id, Text::directory_moved());
                    return;
                }
                let Some(bin) = self.bins.get(agent) else {
                    self.report
                        .start_failed(&id, Text::command_not_found(agent.as_str()));
                    return;
                };
                match (agent, resume) {
                    // The daemon runs Claude Code's conversations itself (`crate::owned`).
                    (Agent::Claude, _) => self.report.start_failed(&id, Text::it_failed()),
                    (Agent::Codex, None) => {
                        let mut cmd = tokio::process::Command::new(&bin);
                        cmd.args(["exec", "--skip-git-repo-check"]);
                        if worktree {
                            cmd.arg("--worktree");
                        }
                        if sandbox_flag {
                            cmd.args(["-s", "workspace-write"]);
                        }
                        cmd.args(settings::codex_args(&settings))
                            .args(settings::codex_mode_args(&settings))
                            .arg("-C")
                            .arg(&cwd)
                            .arg(launch_prompt(&secret.0));
                        self.run_exec(&id, &secret.0, cmd, &cwd, None).await
                    }
                    // A thread denrei's wakes may have resumed on Codex's local app-server
                    // is held there: the launch's turn runs there too, as a settings wake's.
                    (Agent::Codex, Some(thread)) => {
                        let report = self.report.clone();
                        let lid = id.clone();
                        let cancel = move || !report.wanted(&lid);
                        if let Err(why) = codex::ready_to_resume(&bin, &cwd, &thread, &cancel).await
                        {
                            self.report.start_failed(&id, why);
                            return;
                        }
                        if settings.mode.is_some()
                            && let Err(f) =
                                codex::apply_mode(&bin, &cwd, &thread, &settings, &cancel, &|| {})
                                    .await
                        {
                            self.report.start_failed(&id, f.why);
                            return;
                        }
                        let mut cmd = tokio::process::Command::new(&bin);
                        cmd.args([
                            "exec",
                            "resume",
                            "--remote",
                            "unix://",
                            "--skip-git-repo-check",
                        ])
                        .args(settings::codex_args(&settings))
                        .arg(&thread)
                        .arg(launch_prompt(&secret.0));
                        self.run_exec(&id, &secret.0, cmd, &cwd, None).await
                    }
                }
            }
            Action::Stop { id } => {
                let stop = self
                    .execs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&id)
                    .cloned();
                // Without an entry, whatever confirms the exit is elsewhere: the task of an
                // `exec` that just ended, an `exec` about to start (its start is checked
                // again), or the cleanup of one left from before a restart.
                if let Some(stop) = stop {
                    stop.notify_one();
                }
            }
            Action::Wake {
                id,
                wake,
                thread,
                cwd,
                settings,
            } => self.wake(id, wake, thread, cwd, settings).await,
            Action::CommandReport {
                sid,
                command_id,
                agent,
                name,
                resume,
                cwd,
                args,
            } => {
                let result = self
                    .command_report(agent, &name, resume.as_deref(), &cwd, &args)
                    .await;
                if let Err(why) = &result {
                    tracing::warn!(sid, name, %why, "a built-in command failed");
                }
                self.report
                    .command_output(&sid, &command_id, &name, &args, result);
            }
            Action::CodexCompact {
                id,
                token,
                thread,
                cwd,
            } => {
                let result = match self.bins.get(Agent::Codex) {
                    Some(bin) => {
                        let report = self.report.clone();
                        let (lid, tok) = (id.clone(), token.clone());
                        let cancel = move || !report.codex_compact_wanted(&lid, &tok);
                        codex::compact(&bin, &cwd, &thread, &cancel).await
                    }
                    None => Err(Text::command_not_found("codex")),
                };
                if let Err(why) = &result {
                    tracing::warn!(launch = %id, %why, "a Codex compaction failed");
                }
                self.report.codex_compacted(&id, &token, result);
            }
            Action::KillLeftovers { launches, then } => {
                let results = kill_leftovers(&launches).await;
                let mut failed = Vec::new();
                for (id, result) in results {
                    match result {
                        Ok(()) => self.report.stopped(&id),
                        Err(why) => {
                            self.report.stop_failed(&id, why);
                            failed.push(id);
                        }
                    }
                }
                for a in then {
                    match &a {
                        // An earlier exec still holds the thread: no wake for it now.
                        Action::Wake { id, wake, .. } if failed.contains(id) => {
                            self.report.wake_failed(id, wake, Text::old_exec_running());
                        }
                        Action::Wake {
                            id,
                            wake,
                            thread,
                            cwd,
                            settings,
                        } => {
                            let me = self.clone();
                            let (id, wake, thread, cwd, settings) = (
                                id.clone(),
                                wake.clone(),
                                thread.clone(),
                                cwd.clone(),
                                settings.clone(),
                            );
                            tokio::spawn(
                                async move { me.wake(id, wake, thread, cwd, settings).await },
                            );
                        }
                        _ => {}
                    }
                }
            }
            Action::Forget { id } => {
                let timers = self
                    .timers
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id);
                for t in timers.into_iter().flatten() {
                    t.abort();
                }
            }
        }
    }

    async fn wake(
        &self,
        id: String,
        wake: String,
        thread: String,
        cwd: String,
        settings: Option<LaunchSettings>,
    ) {
        let report = self.report.clone();
        let (timer, timer_wake) = (id.clone(), wake.clone());
        self.timer(&id, Duration::ZERO, async move {
            let mut wait = WAKE_TIMEOUT;
            loop {
                tokio::time::sleep(wait).await;
                match report.wake_timeout(&timer, &timer_wake) {
                    Some(next) => wait = next.max(Duration::from_secs(1)),
                    None => break,
                }
            }
        });
        // A settings wake's `exec` counts as running from when it is asked for: one that
        // never starts is reported, so it doesn't.
        let withdrawn = |me: &Self| {
            if settings.is_some() {
                me.report.wake_failed(&id, &wake, Text::wake_withdrawn());
            }
        };
        if !self.report.wake_wanted(&id, &wake) {
            withdrawn(self);
            return;
        }
        let Some(bin) = self.bins.get(Agent::Codex) else {
            self.report
                .wake_failed(&id, &wake, Text::command_not_found("codex"));
            return;
        };
        let mut start = tokio::process::Command::new(&bin);
        start
            .args(["app-server", "daemon", "start"])
            .current_dir(&cwd);
        match run_command(start).await {
            Ok((true, _, _)) => {}
            Ok((false, _, err)) => {
                let why = last_line(&err)
                    .map(Text::plain)
                    .unwrap_or_else(Text::it_failed);
                self.report
                    .wake_failed(&id, &wake, Text::app_server_failed(&why));
                return;
            }
            Err(e) => {
                self.report.wake_failed(
                    &id,
                    &wake,
                    Text::app_server_failed(&Text::plain(e.to_string())),
                );
                return;
            }
        }
        if !self.report.wake_wanted(&id, &wake) {
            withdrawn(self);
            return;
        }
        // New settings: the wake's turn runs through `exec resume` on the local app-server,
        // whose explicit model and effort the thread keeps for its later turns. The `exec`
        // exits once that turn ends (its `Stop` returns at once, as in the exec phase).
        if let Some(settings) = &settings {
            if !is_uuid(&thread) {
                self.report.wake_failed(&id, &wake, Text::thread_not_uuid());
                return;
            }
            // A permission mode goes to the thread on the local app-server first: `exec
            // resume --remote` takes no override but the model and effort.
            if settings.mode.is_some() {
                let report = self.report.clone();
                let (lid, w) = (id.clone(), wake.clone());
                let cancel = move || !report.wake_wanted(&lid, &w);
                let report = self.report.clone();
                let (lid, w) = (id.clone(), wake.clone());
                let on_send = move || report.mode_sending(&lid, &w);
                let applied =
                    codex::apply_mode(&bin, &cwd, &thread, settings, &cancel, &on_send).await;
                if let Err(f) = applied {
                    if !f.maybe_applied {
                        self.report.mode_not_taken(&id, &wake);
                    }
                    if !self.report.wake_wanted(&id, &wake) {
                        withdrawn(self);
                        return;
                    }
                    self.report.wake_failed(&id, &wake, f.why);
                    return;
                }
                self.report.settings_taken(&id, &wake);
                if !self.report.wake_wanted(&id, &wake) {
                    withdrawn(self);
                    return;
                }
            }
            let mut exec = tokio::process::Command::new(&bin);
            exec.args([
                "exec",
                "resume",
                "--remote",
                "unix://",
                "--skip-git-repo-check",
            ])
            .args(settings::codex_args(settings))
            .arg(&thread)
            .arg(wake_prompt(&wake));
            self.run_exec(&id, "", exec, &cwd, Some(&wake)).await;
            return;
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
            Ok((true, out, err)) if !format!("{out}\n{err}").contains("could not resume") => {}
            Ok((_, out, err)) => {
                let why = last_line(&err)
                    .or_else(|| last_line(&out))
                    .map(Text::plain)
                    .unwrap_or_else(Text::queue_failed);
                self.report.wake_failed(&id, &wake, why);
            }
            Err(e) => self
                .report
                .wake_failed(&id, &wake, Text::plain(format!("codex queue: {e}"))),
        }
    }

    /// `ConfirmGone`: the session of an ended Claude launch is still open. All in one of the
    /// runner's places: the engine checks again that the session could be closed (no hook of
    /// it since the launch ended, rc off) and starts a check that any hook ends; nothing is
    /// done if `claude agents` shows the session may run (open in a terminal, a turn running,
    /// or a background entry while the background service runs) or can't be read; otherwise
    /// it is stopped, as End did, and once that is known the engine may close it.
    /// What built-in `name` of `agent` says (`Action::CommandReport`).
    async fn command_report(
        &self,
        agent: Agent,
        name: &str,
        resume: Option<&str>,
        cwd: &str,
        args: &str,
    ) -> Result<slash::Output, Text> {
        if name == "diff" {
            return git::diff(cwd).await;
        }
        let Some(bin) = self.bins.get(agent) else {
            return Err(Text::command_not_found(agent.as_str()));
        };
        let text = match (agent, name) {
            (Agent::Claude, "btw") => {
                slash::claude_ask(&bin, resume.unwrap_or_default(), cwd, args).await
            }
            (Agent::Claude, _) => slash::claude_report(&bin, name, resume, cwd).await,
            (Agent::Codex, "review") => codex::review(&bin, cwd, args).await,
            (Agent::Codex, _) => Err(Text::command_not_offered()),
        };
        text.map(slash::Output::markdown)
    }

    /// Runs a Codex `exec` of launch `id` to its end: the launch's own (`wake` is `None`:
    /// its identity is stored for a restart's cleanup), or a wake's that switches the
    /// thread's settings (it only connects to the local app-server, and isn't stored).
    async fn run_exec(
        &self,
        id: &str,
        secret: &str,
        mut cmd: tokio::process::Command,
        cwd: &str,
        wake: Option<&str>,
    ) {
        // Its own process group, so a stop reaches what it started too.
        cmd.current_dir(cwd)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        crate::paths::user_umask(&mut cmd);
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                match wake {
                    Some(w) => self.report.wake_failed(
                        id,
                        w,
                        Text::plain(format!("codex exec resume: {e}")),
                    ),
                    None => self
                        .report
                        .start_failed(id, Text::plain(format!("codex exec: {e}"))),
                }
                return;
            }
        };
        let stop = Arc::new(tokio::sync::Notify::new());
        self.execs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.to_owned(), stop.clone());
        // What a restart's cleanup checks before it signals anything: stored at once, before
        // the `exec` can bind, and again if it changes as the `exec` settles. A wake's
        // `exec` holds no thread of its own: nothing is stored for it.
        let identity = wake
            .is_none()
            .then(|| child.id().and_then(|pid| exec_identity(pid as i32)))
            .flatten();
        if wake.is_none() {
            self.report.started(id, identity.clone());
        }
        // Watched through its first second: each change is stored.
        if let Some(mut seen) = identity {
            for _ in 0..10 {
                tokio::time::sleep(Duration::from_millis(100)).await;
                match exec_identity(seen.pid as i32) {
                    Some(now) if now != seen && now.start == seen.start => {
                        self.report.exec_settled(id, now.clone());
                        seen = now;
                    }
                    Some(_) => {}
                    None => break,
                }
            }
        }
        // Keep only the end of the error output, for the reason.
        let stderr = child.stderr.take().map(|mut err| {
            tokio::spawn(async move {
                let mut tail = Vec::new();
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
                tail
            })
        });
        // The group's id is the child's pid; the group lives on while the child isn't
        // reaped (only this task waits for it).
        let group = child.id().map(|pid| pid as libc::pid_t);
        let signal_group = |sig: libc::c_int| {
            if let Some(g) = group {
                unsafe { libc::kill(-g, sig) };
            }
        };
        let mut status = tokio::select! {
            st = child.wait() => Some(st),
            () = stop.notified() => None,
        };
        // No stop reaches this task from here on; one that came as `exec` ended still ends
        // what it started.
        self.execs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
        let stopping = status.is_none()
            || tokio::time::timeout(Duration::ZERO, stop.notified())
                .await
                .is_ok();
        if stopping {
            signal_group(libc::SIGTERM);
            let deadline = tokio::time::Instant::now() + STOP_GRACE;
            if status.is_none() {
                status = Some(
                    match tokio::time::timeout_at(deadline, child.wait()).await {
                        Ok(st) => st,
                        Err(_) => {
                            tracing::warn!(launch = %id, "codex exec didn't stop; killing it");
                            signal_group(libc::SIGKILL);
                            let _ = child.start_kill();
                            child.wait().await
                        }
                    },
                );
            }
            // The rest of its group, until the same deadline.
            if let Some(g) = group {
                while unsafe { libc::kill(-g, 0) } == 0 {
                    if tokio::time::Instant::now() >= deadline {
                        tracing::warn!(launch = %id, "what codex exec started didn't stop; killing it");
                        signal_group(libc::SIGKILL);
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
        let status = status.expect("waited for");
        // A process `exec` left behind may hold its error output open: don't wait for it.
        let tail = match stderr {
            Some(h) => {
                let abort = h.abort_handle();
                match tokio::time::timeout(Duration::from_secs(2), h).await {
                    Ok(t) => t.unwrap_or_default(),
                    Err(_) => {
                        abort.abort();
                        Vec::new()
                    }
                }
            }
            None => Vec::new(),
        };
        let ok = status.as_ref().is_ok_and(|s| s.success());
        let reason = (!ok).then(|| {
            let why = last_line(&String::from_utf8_lossy(&tail))
                .map(Text::plain)
                .unwrap_or_else(Text::exec_ended);
            without_secret(why, secret)
        });
        self.report.exec_exited(id, reason);
        // Gone: nothing is left to stop.
        self.report.stopped(id);
    }
}

/// Whether Claude Code's background service is known not to run, so no background session
/// does: its roster (`daemon/roster.json` in Claude Code's configuration directory
/// `config`) names a supervisor process that no longer exists. Claude Code retires an
/// idle background session by itself, and its supervisor then exits; `claude stop` of a
/// session retired that way fails ("couldn't confirm ... was stopped"). A process with the
/// supervisor's pid that started after the roster was last written (`updatedAt`) is another
/// one that took the pid. A roster that can't be read, names no supervisor, or names one
/// that runs (or can't be told: a process of another user, or, off macOS, any process with
/// its pid) says nothing.
fn claude_service_gone(config: &Path) -> bool {
    use std::os::unix::fs::OpenOptionsExt;
    let Ok(f) = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(config.join("daemon").join("roster.json"))
    else {
        return false;
    };
    if !f.metadata().is_ok_and(|m| m.is_file()) {
        return false;
    }
    let mut text = Vec::new();
    if f.take(64 * 1024).read_to_end(&mut text).is_err() {
        return false;
    }
    let Ok(roster) = serde_json::from_slice::<serde_json::Value>(&text) else {
        return false;
    };
    let Some(pid) = roster
        .get("supervisorPid")
        .and_then(serde_json::Value::as_i64)
        .and_then(|p| i32::try_from(p).ok())
        .filter(|p| *p > 1)
    else {
        return false;
    };
    // Signal 0 only checks: no such process (not one this user may not signal).
    let r = unsafe { libc::kill(pid, 0) };
    if r != 0 {
        return std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
    }
    roster
        .get("updatedAt")
        .and_then(serde_json::Value::as_i64)
        .is_some_and(|at| started_after(pid, at))
}

/// Whether process `pid` started more than a second after `at` (milliseconds since the
/// epoch). Only macOS gives the start time as a clock time here.
#[cfg(target_os = "macos")]
fn started_after(pid: i32, at: i64) -> bool {
    let Some(start) = proc_info(pid) else {
        return false;
    };
    let Some(secs) = start
        .start
        .split_once('.')
        .and_then(|(s, _)| s.parse::<i64>().ok())
    else {
        return false;
    };
    secs.saturating_mul(1000) > at.saturating_add(1000)
}

#[cfg(not(target_os = "macos"))]
fn started_after(_: i32, _: i64) -> bool {
    false
}

/// A process as the system describes it: its start time, executable and process group.
#[derive(Debug, Clone, PartialEq)]
struct ProcInfo {
    start: String,
    exe: String,
    pgid: i32,
}

#[cfg(target_os = "macos")]
fn proc_info(pid: i32) -> Option<ProcInfo> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let n = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    if n != size {
        return None;
    }
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let len = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if len <= 0 {
        return None;
    }
    buf.truncate(len as usize);
    Some(ProcInfo {
        start: format!("{}.{:06}", info.pbi_start_tvsec, info.pbi_start_tvusec),
        exe: String::from_utf8(buf).ok()?,
        pgid: info.pbi_pgid as i32,
    })
}

#[cfg(not(target_os = "macos"))]
fn proc_info(pid: i32) -> Option<ProcInfo> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // After the command name: state, ppid, pgrp, … and the start time, 22nd overall.
    let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    Some(ProcInfo {
        start: fields.get(19)?.to_string(),
        exe: exe.to_str()?.to_owned(),
        pgid: fields.get(2)?.parse().ok()?,
    })
}

/// The identity of the `exec` the runner just started.
fn exec_identity(pid: i32) -> Option<ExecIdentity> {
    let p = proc_info(pid)?;
    Some(ExecIdentity {
        pid: i64::from(pid),
        start: p.start,
        exe: p.exe,
    })
}

/// Its identity once its executable has settled (a wrapper script, or `/bin/sh`, replaces
/// itself with what it runs).
#[cfg(test)]
async fn settled_identity(pid: i32) -> Option<ExecIdentity> {
    let mut seen = proc_info(pid)?;
    for _ in 0..10 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let now = proc_info(pid)?;
        if now == seen {
            break;
        }
        seen = now;
    }
    Some(ExecIdentity {
        pid: i64::from(pid),
        start: seen.start,
        exe: seen.exe,
    })
}

/// `text` (an agent's error output) without the launch's secret, should it echo its prompt.
/// A text of denrei's own has no secret in it.
fn without_secret(text: Text, secret: &str) -> Text {
    if secret.is_empty() || text.detail().is_some() {
        text
    } else {
        Text::plain(text.english().replace(secret, "…"))
    }
}

/// The command line of process `pid`. Not held back by the agents' commands, so cleanup
/// isn't queued behind them.
async fn command_line(pid: i32) -> Option<String> {
    let mut ps = tokio::process::Command::new("/bin/ps");
    ps.args(["-ww", "-o", "command=", "-p", &pid.to_string()]);
    match run_unthrottled(ps).await {
        Ok((true, out, _)) => Some(out.trim_end().to_owned()),
        _ => None,
    }
}

/// What a restart's cleanup finds of a leftover `exec`.
#[derive(Debug, PartialEq)]
enum Check {
    /// It is gone (its pid is free or another process's, and no group of it remains).
    Gone,
    /// It runs, and is the launch's: same pid, start time and executable, and the
    /// launch's marker in its command line. `group`: it leads its process group.
    Ours { group: bool },
    /// It can't be told: not signalled.
    Unknown(Text),
}

async fn check_leftover(l: &Leftover) -> Check {
    let Ok(pid) = i32::try_from(l.exec.pid) else {
        return Check::Unknown(Text::bad_pid());
    };
    if pid <= 1 {
        return Check::Unknown(Text::bad_pid());
    }
    match proc_info(pid) {
        // The start time names one process: another one with the pid means the exec
        // ended, and its group with it (a pid isn't reused while its group exists).
        Some(p) if p.start != l.exec.start => Check::Gone,
        Some(p) if p.exe != l.exec.exe => Check::Unknown(Text::exec_replaced()),
        Some(p) => match command_line(pid).await {
            Some(c) if c.contains(&format!("[denrei {}]", l.secret.0)) => Check::Ours {
                group: p.pgid == pid,
            },
            Some(_) => Check::Unknown(Text::exec_unrecognized()),
            None => Check::Unknown(Text::no_process_list()),
        },
        None if group_alive(pid) => Check::Unknown(Text::exec_orphans()),
        None => Check::Gone,
    }
}

fn group_alive(pgid: i32) -> bool {
    (unsafe { libc::kill(-pgid, 0) }) == 0
}

/// When process `pid` started, as `proc_info` gives it: with the pid, it names one process.
pub(crate) fn proc_start(pid: u32) -> Option<String> {
    let pid = i32::try_from(pid).ok().filter(|p| *p > 1)?;
    proc_info(pid).map(|p| p.start)
}

/// What is known of process `pid` right now.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Lookup {
    /// No process has the pid.
    Gone,
    /// A process has it: when it started (as `proc_info` gives it).
    Found { start: String },
    /// It couldn't be looked up (another user's, say): nothing is known.
    Unknown,
}

/// Looks process `pid` up, telling a pid no process has from one that can't be read.
#[cfg(target_os = "macos")]
pub(crate) fn proc_lookup(pid: u32) -> Lookup {
    let Some(pid) = i32::try_from(pid).ok().filter(|p| *p > 1) else {
        return Lookup::Unknown;
    };
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let n = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    if n == size {
        return Lookup::Found {
            start: format!("{}.{:06}", info.pbi_start_tvsec, info.pbi_start_tvusec),
        };
    }
    let errno = std::io::Error::last_os_error().raw_os_error();
    // Checked with signal 0 too: ESRCH there is sure.
    let none = unsafe { libc::kill(pid, 0) } != 0
        && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
    if errno == Some(libc::ESRCH) && none {
        Lookup::Gone
    } else {
        Lookup::Unknown
    }
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn proc_lookup(pid: u32) -> Lookup {
    let Some(pid) = i32::try_from(pid).ok().filter(|p| *p > 1) else {
        return Lookup::Unknown;
    };
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => {
            let fields: Vec<&str> = match stat.rsplit_once(')') {
                Some((_, rest)) => rest.split_whitespace().collect(),
                None => return Lookup::Unknown,
            };
            match fields.get(19) {
                Some(start) => Lookup::Found {
                    start: start.to_string(),
                },
                None => Lookup::Unknown,
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Lookup::Gone,
        Err(_) => Lookup::Unknown,
    }
}

/// What is left of a leftover found as ours: its process (the same one: pid, start time
/// and executable), only its group (no process has the pid, so the group can only be the
/// one it led), or nothing.
#[derive(Debug, PartialEq)]
enum Left {
    Process,
    Group,
    Nothing,
}

fn left_of(l: &Leftover, group: bool) -> Left {
    let pid = l.exec.pid as i32;
    match proc_info(pid) {
        Some(p) if p.start == l.exec.start && p.exe == l.exec.exe => Left::Process,
        // Another process has the pid now: the exec and its group are gone.
        Some(_) => Left::Nothing,
        None if group && group_alive(pid) => Left::Group,
        None => Left::Nothing,
    }
}

/// Signals what is left of leftover `l`, checked right before (no wait in between).
fn signal_left(l: &Leftover, group: bool, sig: libc::c_int) -> Left {
    let pid = l.exec.pid as i32;
    let left = left_of(l, group);
    match left {
        Left::Process => unsafe {
            libc::kill(if group { -pid } else { pid }, sig);
        },
        Left::Group => unsafe {
            libc::kill(-pid, sig);
        },
        Left::Nothing => {}
    }
    left
}

/// Terminates the `exec` processes `launches` left (with the groups they lead): `SIGTERM`,
/// then `SIGKILL` after `STOP_GRACE`. Only a process verified as the launch's is signalled.
/// Returns, per launch, whether it is gone, or why not.
async fn kill_leftovers(launches: &[Leftover]) -> Vec<(String, Result<(), Text>)> {
    let mut out = Vec::new();
    let mut ours = Vec::new();
    for l in launches {
        match check_leftover(l).await {
            Check::Gone => out.push((l.id.clone(), Ok(()))),
            Check::Unknown(why) => out.push((l.id.clone(), Err(why))),
            Check::Ours { group } => {
                tracing::info!(
                    pid = l.exec.pid,
                    "ending an exec left from before the restart"
                );
                // Checked again at the signal: the command line was read with a wait.
                if signal_left(l, group, libc::SIGTERM) == Left::Nothing {
                    out.push((l.id.clone(), Ok(())));
                } else {
                    ours.push((l, group));
                }
            }
        }
    }
    let deadline = tokio::time::Instant::now() + STOP_GRACE;
    while !ours.is_empty() {
        tokio::time::sleep(Duration::from_millis(200)).await;
        // Once seen gone it is done, and never signalled again.
        ours.retain(|(l, group)| {
            let runs = left_of(l, *group) != Left::Nothing;
            if !runs {
                out.push((l.id.clone(), Ok(())));
            }
            runs
        });
        if tokio::time::Instant::now() >= deadline {
            for (l, group) in &ours {
                tracing::warn!(pid = l.exec.pid, "a leftover exec didn't stop; killing it");
                signal_left(l, *group, libc::SIGKILL);
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
            for (l, group) in ours.drain(..) {
                let r = if left_of(l, group) != Left::Nothing {
                    Err(Text::exec_still_running())
                } else {
                    Ok(())
                };
                out.push((l.id.clone(), r));
            }
        }
    }
    out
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
        let secret = new_secret();
        assert_eq!(
            marker(&launch_prompt(&secret)),
            Some(Some(Marker::Launch(secret)))
        );
        // A launch marker carries the secret, not an id.
        assert_eq!(marker(&launch_prompt(&id)), Some(None));
        assert_eq!(marker(&wake_prompt(&id)), Some(Some(Marker::Wake(id))));
        assert_eq!(marker("[denrei nope] x"), Some(None));
        assert_eq!(marker("[denrei-wake ABCDEFGH] x"), Some(None));
        assert_eq!(marker("hello [denrei abcdefgh]"), None);
        assert!(!is_marked("[denreix abcdefgh]"));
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
        // A path that leads to the home directory is the home directory; a FIFO is skipped.
        std::os::unix::fs::symlink(&loc.home, root.join("to-home")).unwrap();
        write(
            &loc.claude.join("projects/f/6.jsonl"),
            &line(&root.join("to-home")),
        );
        std::fs::create_dir_all(loc.claude.join("projects/g")).unwrap();
        let fifo = std::ffi::CString::new(loc.claude.join("projects/g/7.jsonl").to_str().unwrap())
            .unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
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
        assert_eq!(r.sandbox_mode, None);
        write(
            &loc.codex.join("config.toml"),
            "sandbox_mode = \"read-only\"\n",
        );
        assert_eq!(
            read(Agent::Codex, Some(plain.to_str().unwrap()), &loc).sandbox_mode,
            Some("read-only".to_owned())
        );
        // Listing candidates doesn't read the config.
        assert_eq!(read(Agent::Codex, None, &loc).sandbox_mode, None);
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
        assert!(page(&all, None, Some(&usize::MAX.to_string())).is_none());
        assert!(page(&all, None, Some("x")).is_none());
        // Long paths that need escaping: a page stays within its size, with a cursor.
        let long: Vec<Candidate> = (0..50)
            .map(|i| Candidate {
                name: format!("d{i}"),
                path: format!("/{}{i}", "\u{1}".repeat(1000)),
                last_used: 1000 - i,
                git: false,
            })
            .collect();
        let (p, next) = page(&long, None, None).unwrap();
        assert!(p.len() < 50 && serde_json::to_vec(&p).unwrap().len() <= PAGE_BYTES);
        assert_eq!(next, Some(p.len().to_string()));
    }

    #[test]
    fn worktrees_of_a_repository() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join(".git/worktrees/w1")).unwrap();
        std::fs::create_dir_all(root.join("other/.git")).unwrap();
        let wt = root.join("wt/w1");
        std::fs::create_dir_all(wt.join("src")).unwrap();
        let gitdir = repo.join(".git/worktrees/w1");
        std::fs::write(wt.join(".git"), format!("gitdir: {}\n", gitdir.display())).unwrap();
        std::fs::write(gitdir.join("commondir"), "../..\n").unwrap();
        // Not one the repository knows until its record names this `.git` file.
        assert!(!worktree_of(&wt.join("src"), &repo));
        std::fs::write(
            gitdir.join("gitdir"),
            format!("{}\n", wt.join(".git").display()),
        )
        .unwrap();
        assert!(worktree_of(&wt.join("src"), &repo));
        // Paths relative to the record (`git worktree add --relative-paths`).
        std::fs::write(gitdir.join("gitdir"), "../../../../wt/w1/.git\n").unwrap();
        assert!(worktree_of(&wt.join("src"), &repo));
        assert!(!worktree_of(&wt, &root.join("other")));
        assert!(!worktree_of(&root.join("other"), &repo));
        // A record naming another `.git` file: not this worktree.
        let stray = root.join("stray");
        std::fs::create_dir_all(&stray).unwrap();
        std::fs::write(
            stray.join(".git"),
            format!("gitdir: {}\n", gitdir.display()),
        )
        .unwrap();
        assert!(!worktree_of(&stray, &repo));
        // A repository whose Git directory is elsewhere (`--separate-git-dir`).
        let store = root.join("data/worktrees/store.git");
        std::fs::create_dir_all(&store).unwrap();
        let sep = root.join("sep");
        std::fs::create_dir_all(sep.join("src")).unwrap();
        std::fs::write(sep.join(".git"), format!("gitdir: {}\n", store.display())).unwrap();
        assert!(worktree_of(&sep.join("src"), &sep));
        assert!(!worktree_of(&sep, &repo));
    }

    #[test]
    fn reasons_leave_out_the_secret() {
        let secret = new_secret();
        let text = format!("claude: bad prompt {}", launch_prompt(&secret));
        let out = without_secret(Text::plain(text), &secret);
        assert!(!out.english().contains(&secret));
        assert!(out.english().starts_with("claude: bad prompt"));
        assert_eq!(without_secret(Text::plain("x"), ""), Text::plain("x"));
        // denrei's own words are kept as they are.
        assert_eq!(
            without_secret(Text::bg_failed(), "failed"),
            Text::bg_failed()
        );
    }

    #[tokio::test]
    async fn leftovers_are_signalled_only_when_verified() {
        use std::os::unix::process::CommandExt;
        let secret = new_secret();
        // Waits on its input, which stays open, with the marker in its command line.
        let mut child = std::process::Command::new("/bin/cat")
            .args(["-", &launch_prompt(&secret)])
            .stdin(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        let input = child.stdin.take();
        let reaper = std::thread::spawn(move || child.wait());
        let exec = settled_identity(pid).await.unwrap();
        let l = |secret: &str, exec: ExecIdentity| Leftover {
            id: "abcdefgh".into(),
            secret: Secret(secret.into()),
            exec,
        };
        // Another launch's secret, or another start time, isn't this process.
        assert!(matches!(
            check_leftover(&l(&new_secret(), exec.clone())).await,
            Check::Unknown(_)
        ));
        let other = ExecIdentity {
            start: "1.000000".into(),
            ..exec.clone()
        };
        assert_eq!(check_leftover(&l(&secret, other)).await, Check::Gone);
        let ours = l(&secret, exec);
        assert_eq!(check_leftover(&ours).await, Check::Ours { group: true });
        let results = kill_leftovers(std::slice::from_ref(&ours)).await;
        assert_eq!(results, vec![("abcdefgh".to_owned(), Ok(()))]);
        reaper.join().unwrap().unwrap();
        drop(input);
        assert_eq!(check_leftover(&ours).await, Check::Gone);
    }

    #[test]
    fn secrets_compare_whole() {
        let a = new_secret();
        assert!(is_secret(&a) && same_secret(&a, &a.clone()));
        assert!(!same_secret(&a, &new_secret()));
        assert!(!same_secret(&a, &a[..31]));
    }

    /// Records what the runner reports; everything is still wanted.
    #[derive(Default)]
    struct Seen {
        log: Mutex<Vec<String>>,
    }

    impl Seen {
        fn push(&self, s: String) {
            self.log.lock().unwrap().push(s);
        }
        fn all(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }
    }

    impl Report for Seen {
        fn wanted(&self, _: &str) -> bool {
            true
        }
        fn wake_wanted(&self, _: &str, _: &str) -> bool {
            true
        }
        fn started(&self, _: &str, exec: Option<ExecIdentity>) {
            self.push(format!("started {}", exec.is_some()));
        }
        fn exec_settled(&self, _: &str, _: ExecIdentity) {}
        fn start_failed(&self, _: &str, reason: Text) {
            self.push(format!("start_failed {reason}"));
        }
        fn exec_exited(&self, _: &str, reason: Option<Text>) {
            self.push(format!("exec_exited {reason:?}"));
        }
        fn stopped(&self, _: &str) {
            self.push("stopped".into());
        }
        fn bind_timeout(&self, _: &str) {}
        fn wake_failed(&self, _: &str, _: &str, reason: Text) {
            self.push(format!("wake_failed {reason}"));
        }
        fn settings_taken(&self, _: &str, _: &str) {
            self.push("settings_taken".into());
        }
        fn mode_sending(&self, _: &str, _: &str) {
            self.push("mode_sending".into());
        }
        fn mode_not_taken(&self, _: &str, _: &str) {
            self.push("mode_not_taken".into());
        }
        fn wake_timeout(&self, _: &str, _: &str) -> Option<Duration> {
            None
        }
        fn stop_failed(&self, _: &str, _: Text) {}
        fn command_output(
            &self,
            sid: &str,
            command_id: &str,
            name: &str,
            _: &str,
            result: Result<slash::Output, Text>,
        ) {
            let result = result.map(|o| o.text).map_err(|t| t.to_string());
            self.push(format!("output {sid} {command_id} {name} {result:?}"));
        }
        fn codex_compact_wanted(&self, _: &str, _: &str) -> bool {
            true
        }
        fn codex_compacted(&self, _: &str, _: &str, result: Result<(), Text>) {
            self.push(format!(
                "codex_compacted {:?}",
                result.map_err(|t| t.to_string())
            ));
        }
    }

    /// A fake agent that logs its arguments, one per line and a blank line after each run,
    /// and answers `--bg` with the short id in `$SHORT_FILE`.
    fn fake_agent(dir: &Path, name: &str) -> (PathBuf, PathBuf) {
        let log = dir.join(format!("{name}.log"));
        let short = dir.join("short");
        let bin = dir.join(name);
        std::fs::write(
            &bin,
            format!(
                "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\" >> '{log}'; done\necho >> '{log}'\n\
                 if [ \"$1\" = --bg ]; then echo \"backgrounded · $(cat '{short}')\"; fi\n\
                 if [ \"$1\" = agents ]; then cat '{agents}'; fi\n\
                 if [ \"$1\" = -p ] && [ -f '{print}' ]; then cat '{print}'; fi\nexit 0\n",
                log = log.display(),
                short = short.display(),
                agents = dir.join("agents.json").display(),
                print = dir.join("p.out").display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        (bin, log)
    }

    fn runs(log: &Path) -> Vec<Vec<String>> {
        std::fs::read_to_string(log)
            .unwrap_or_default()
            .split("\n\n")
            .filter(|r| !r.is_empty())
            .map(|r| r.lines().map(str::to_owned).collect())
            .collect()
    }

    fn runner(dir: &Path, claude: Option<PathBuf>, codex: Option<PathBuf>) -> (Runner, Arc<Seen>) {
        let seen = Arc::new(Seen::default());
        let bins = Bins {
            claude,
            codex,
            home: dir.to_owned(),
            claude_config: dir.join("claude-config"),
        };
        (Runner::new(bins, seen.clone()), seen)
    }

    #[test]
    fn a_directory_is_known_by_more_than_its_path() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap().join("d");
        std::fs::create_dir(&dir).unwrap();
        let path = dir.to_str().unwrap();
        let first = dir_identity(path).unwrap();
        assert_eq!(dir_identity(path), Some(first));
        std::fs::rename(&dir, dir.with_extension("old")).unwrap();
        assert_eq!(dir_identity(path), None);
        std::fs::create_dir(&dir).unwrap();
        assert_ne!(dir_identity(path), Some(first));
    }

    /// A pid no process has now: one of a child that exited.
    fn dead_pid() -> u32 {
        let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        pid
    }

    /// Claude Code's roster naming `supervisor`, written now.
    fn roster(dir: &Path, supervisor: Option<u32>) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        roster_at(dir, supervisor, now as i64);
    }

    fn roster_at(dir: &Path, supervisor: Option<u32>, updated_at: i64) {
        let at = dir.join("claude-config").join("daemon");
        std::fs::create_dir_all(&at).unwrap();
        let pid = supervisor.map_or("null".to_owned(), |p| p.to_string());
        std::fs::write(
            at.join("roster.json"),
            format!(
                r#"{{"proto":1,"supervisorPid":{pid},"updatedAt":{updated_at},"workers":{{}}}}"#
            ),
        )
        .unwrap();
    }

    #[test]
    fn only_a_supervisor_that_is_gone_says_the_service_isnt_running() {
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("claude-config");
        // No roster, or one that names no supervisor: can't be told.
        assert!(!claude_service_gone(&config));
        roster(tmp.path(), None);
        assert!(!claude_service_gone(&config));
        // One that runs (this one).
        roster(tmp.path(), Some(std::process::id()));
        assert!(!claude_service_gone(&config));
        roster(tmp.path(), Some(dead_pid()));
        assert!(claude_service_gone(&config));
        // A process that started after the roster was written took the supervisor's pid.
        roster_at(tmp.path(), Some(std::process::id()), 1);
        assert_eq!(claude_service_gone(&config), cfg!(target_os = "macos"));
        std::fs::write(
            config.join("daemon").join("roster.json"),
            "{\"supervisorPid\":",
        )
        .unwrap();
        assert!(!claude_service_gone(&config));
    }

    #[tokio::test]
    async fn codex_gets_its_settings_at_launch_and_in_a_settings_wake() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let (bin, log) = fake_agent(&dir, "codex");
        let (r, seen) = runner(&dir, None, Some(bin));
        let cwd = dir.to_str().unwrap().to_owned();
        let secret = new_secret();
        let settings = LaunchSettings {
            model: Some("gpt-5.2-codex".into()),
            effort: Some("xhigh".into()),
            mode: None,
        };
        r.act(Action::Start {
            id: "abcdefgh".into(),
            secret: Secret(secret.clone()),
            agent: Agent::Codex,
            cwd: cwd.clone(),
            worktree: false,
            sandbox_flag: true,
            settings: settings.clone(),
            resume: None,
        })
        .await;
        let prompt = launch_prompt(&secret);
        assert_eq!(
            runs(&log),
            [vec![
                "exec",
                "--skip-git-repo-check",
                "-s",
                "workspace-write",
                "-m",
                "gpt-5.2-codex",
                "-c",
                "model_reasoning_effort=\"xhigh\"",
                "-C",
                cwd.as_str(),
                prompt.as_str()
            ]]
        );
        assert_eq!(seen.all(), ["started true", "exec_exited None", "stopped"]);
        std::fs::remove_file(&log).unwrap();
        let (r, seen) = runner(&dir, None, Some(dir.join("codex")));
        let thread = "01a27876-ba84-7133-bdc9-e83b6569ac35";
        r.wake(
            "abcdefgh".into(),
            "wwwwwwww".into(),
            thread.into(),
            cwd.clone(),
            Some(settings),
        )
        .await;
        let wake = wake_prompt("wwwwwwww");
        assert_eq!(
            runs(&log),
            [
                vec!["app-server", "daemon", "start"],
                vec![
                    "exec",
                    "resume",
                    "--remote",
                    "unix://",
                    "--skip-git-repo-check",
                    "-m",
                    "gpt-5.2-codex",
                    "-c",
                    "model_reasoning_effort=\"xhigh\"",
                    thread,
                    wake.as_str()
                ]
            ]
        );
        // A wake's exec isn't stored as the launch's.
        assert_eq!(seen.all(), ["exec_exited None", "stopped"]);
    }

    #[tokio::test]
    async fn codex_gets_its_permission_mode_at_launch() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let (bin, log) = fake_agent(&dir, "codex");
        let cwd = dir.to_str().unwrap().to_owned();
        for (mode, flags) in [
            // `--approve-for-me` sets its own sandbox: no `-s` with it.
            ("auto", vec!["--approve-for-me"]),
            (
                "manual",
                vec![
                    "-s",
                    "workspace-write",
                    "-c",
                    "approval_policy=\"on-request\"",
                    "-c",
                    "approvals_reviewer=\"user\"",
                ],
            ),
        ] {
            let (r, _seen) = runner(&dir, None, Some(bin.clone()));
            let secret = new_secret();
            let settings = LaunchSettings {
                mode: Some(mode.into()),
                ..LaunchSettings::default()
            };
            r.act(Action::Start {
                id: "abcdefgh".into(),
                secret: Secret(secret.clone()),
                agent: Agent::Codex,
                cwd: cwd.clone(),
                worktree: false,
                // A config's full access doesn't keep a chosen mode from its sandbox.
                sandbox_flag: settings::codex_sandbox_flag(&settings, Some("danger-full-access")),
                settings,
                resume: None,
            })
            .await;
            let prompt = launch_prompt(&secret);
            let mut want = vec!["exec", "--skip-git-repo-check"];
            want.extend(flags);
            want.extend(["-C", cwd.as_str(), prompt.as_str()]);
            assert_eq!(runs(&log), [want], "{mode}");
            std::fs::remove_file(&log).unwrap();
        }
    }
}
