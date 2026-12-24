//! Launches from devices (docs/spec/02-agent-adapters.md#launching-sessions-from-a-device):
//! candidates from the agents' own history, launch ids and markers, and the runner that
//! starts and stops the agents' commands off the engine lock.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use denrei_proto::Agent;
use denrei_proto::Text;
use serde::Serialize;
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;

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
pub mod app_log;
pub mod codex;
pub mod git;
pub mod history;
pub mod models;
pub mod settings;
pub mod slash;
pub mod writers;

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

fn is_id(s: &str) -> bool {
    s.len() == 8 && s.bytes().all(|b| ID_CHARS.contains(&b))
}

/// Characters of a launch's secret in a marker.
const SECRET_LEN: usize = 32;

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
    /// Claude Code, for `resume`: that transcript.
    pub resume_transcript: Option<PathBuf>,
    /// `launch.start` with `resume` whose path isn't a candidate: the candidate it stands
    /// for, the path being a worktree an agent made of that candidate's repository.
    pub resume_candidate: Option<String>,
    /// `launch.history`: the page asked for (`None` inside: not a cursor of this list), or
    /// why it couldn't be read.
    pub conversations: Option<Result<Option<HistoryPage>, Text>>,
    /// Claude Code, for `resume` and `launch.history`: which conversations are in use, as
    /// `claude agents --json --all` says (`None` inside: it couldn't be read).
    pub agents: Option<Option<agents::Roster>>,
    /// `launch.history`: the worktrees agents made of the directory's repository, whose
    /// conversations are listed with the directory's (`history::agent_worktrees`).
    pub worktrees: Vec<String>,
    /// Codex, for `resume` and `launch.history`: the conversations another Codex than the one
    /// denrei shares has open (`writers`). A hint: Codex decides as one is resumed.
    pub elsewhere: std::collections::HashMap<String, writers::Elsewhere>,
    /// `launch.start`: what the directories it may run in are (the resolved path, and the
    /// directory a resume goes on in), as read with the rest.
    pub dirs: Vec<DirMark>,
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
    /// What directory `cwd` was when it was read, if it was.
    pub fn dir_of(&self, cwd: &str) -> Option<DirMark> {
        self.dirs.iter().find(|d| d.path == cwd).cloned()
    }

    fn mark(&mut self, cwd: &str) {
        self.dirs.extend(DirMark::of(cwd));
    }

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
pub fn common_git_dir(dir: &Path) -> Option<PathBuf> {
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

/// Whether directory `cwd` is in a work tree of the repository directory `dir` is in.
pub fn worktree_of(cwd: &Path, dir: &Path) -> bool {
    matches!((common_git_dir(cwd), common_git_dir(dir)), (Some(a), Some(b)) if a == b)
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

/// What a directory is, beyond its path: its inode, and the device it was on.
///
/// The inode alone tells two apart: APFS never gives a number out again. A device's number is
/// given as it is mounted, so it may be another after a restart of the Mac, for the same directory.
#[derive(Debug, Clone, Copy, Eq)]
pub struct DirId {
    pub dev: u64,
    pub ino: u64,
}

impl PartialEq for DirId {
    fn eq(&self, other: &Self) -> bool {
        self.ino == other.ino
    }
}

/// The directory a launch runs in, as the launch keeps it: every later open of its
/// conversation (after it was let go of, or a restart) runs only if the directory at `path` is
/// still this one (`dir_identity`), not another checkout put in its place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirMark {
    pub id: DirId,
    pub path: String,
}

impl DirMark {
    /// The mark of directory `cwd` as it is now.
    pub fn of(cwd: &str) -> Option<Self> {
        Some(Self {
            id: dir_identity(cwd)?,
            path: cwd.to_owned(),
        })
    }

    /// The mark of directory `cwd` as it is now, if a conversation that runs there may be
    /// opened in it: it is the one `known` marks. One nothing is known of yet (a launch of an
    /// earlier version's) may be any.
    pub fn still(cwd: &str, known: Option<&Self>) -> Option<Self> {
        let now = Self::of(cwd)?;
        known
            .is_none_or(|k| k.path != cwd || k.id == now.id)
            .then_some(now)
    }

    /// Whether directory `cwd` is the one marked, as it is now.
    pub fn holds(&self, cwd: &str) -> bool {
        self.path == cwd && dir_identity(cwd) == Some(self.id)
    }
}

/// The identity of directory `cwd` while it is still there under that path as it is (no
/// link on the way). A restart checks that it is the same right before each step, so a
/// directory replaced under the same path is told too.
pub fn dir_identity(cwd: &str) -> Option<DirId> {
    use std::os::unix::fs::MetadataExt;
    if resolve_dir(cwd).as_deref() != Ok(cwd) {
        return None;
    }
    let m = std::fs::metadata(cwd).ok()?;
    Some(DirId {
        dev: m.dev(),
        ino: m.ino(),
    })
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
    let mut reads = Reads {
        agent,
        candidates,
        resolved,
        sandbox_mode,
        git_dir,
        page: None,
        resume: None,
        resume_title: None,
        resume_transcript: None,
        resume_candidate: None,
        conversations: None,
        agents: None,
        worktrees: Vec::new(),
        elsewhere: Default::default(),
        dirs: Vec::new(),
    };
    if let Some(Ok(p)) = reads.resolved.clone() {
        reads.mark(&p);
    }
    reads
}

impl Reads {
    /// What `launch.start` with `resume` (the conversation's id), or Claude Code's
    /// `launch.history` (its `cursor`), reads besides, in the directory named (resolved).
    /// Blocking; the history stops at `until`.
    pub fn with_history(
        mut self,
        resume: Option<&str>,
        history: Option<Option<&str>>,
        loc: &Locations,
        until: std::time::Instant,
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
                    self.resume_title = history::claude_title(&path, &dir);
                    let cwd = claude_cwd(&path);
                    self.resume_transcript = Some(path);
                    cwd
                }),
                Agent::Codex => history::codex_conversation_cwd(loc, id),
            };
            self.resume = Some(match recorded {
                None if self.agent == Agent::Codex && history::codex_archived(loc, id) => {
                    Err(Text::codex_archived())
                }
                None => Err(Text::resume_not_found()),
                Some(None) => Err(Text::resume_other_dir()),
                Some(Some(cwd)) => history::resume_dir(&cwd, &dir, loc),
            });
            if let Some(Ok(d)) = self.resume.clone() {
                self.mark(&d);
            }
        }
        if let Some(cursor) = history {
            self.worktrees = history::agent_worktrees(&dir, loc);
            if self.agent == Agent::Claude {
                self.conversations = Some(Ok(history::claude_page(
                    loc,
                    &dir,
                    &self.worktrees,
                    cursor,
                    until,
                )));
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
    /// What built-in `name` of `agent` says, for session `sid` (`session.command`
    /// `command_id`, with `args`): Claude Code's `/context` of the session
    /// `resume` names, on a fork of it in `cwd`, and its `/usage`; `/diff` in `cwd`; Codex's
    /// `/review` of what changed in `cwd`.
    CommandReport {
        sid: String,
        command_id: String,
        agent: Agent,
        name: String,
        resume: Option<String>,
        cwd: String,
        /// With `resume`: what `cwd` is, if it is known.
        dir: Option<DirMark>,
        args: String,
    },
}

/// What the runner reports back.
pub trait Report: Send + Sync + 'static {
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
    /// What `claude agents --json --all` prints (`None`: no `claude`, it failed, or it
    /// printed something else), for the conversations `launch.history` lists and the one
    /// `launch.start` resumes. It needs no terminal and starts nothing.
    pub async fn claude_agents(&self) -> Option<agents::Roster> {
        let bin = self.get(Agent::Claude)?;
        let out = models::run_in_place(&bin, &["agents", "--json", "--all"], agents::TIMEOUT)
            .await
            .inspect_err(|e| tracing::info!(error = %e, "claude agents failed"))
            .ok()?;
        // Read right after it: whether the background service is known gone, so that no
        // background process runs. The output may be megabytes long.
        let config = self.claude_config.clone();
        tokio::task::spawn_blocking(move || agents::Roster::new(&out, claude_service_gone(&config)))
            .await
            .ok()?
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

/// The runner: carries out actions off the engine lock, each in its own task, so a slow
/// command doesn't hold up the others.
#[derive(Clone)]
pub struct Runner {
    bins: Arc<Bins>,
    report: Arc<dyn Report>,
}

impl Runner {
    pub fn new(bins: Bins, report: Arc<dyn Report>) -> Self {
        Self {
            bins: Arc::new(bins),
            report,
        }
    }

    pub async fn run(self, mut rx: mpsc::UnboundedReceiver<Action>) {
        while let Some(a) = rx.recv().await {
            let me = self.clone();
            tokio::spawn(async move { me.act(a).await });
        }
    }

    async fn act(&self, a: Action) {
        match a {
            Action::CommandReport {
                sid,
                command_id,
                agent,
                name,
                resume,
                cwd,
                dir,
                args,
            } => {
                let place = (cwd.as_str(), dir.as_ref());
                let result = self
                    .command_report(agent, &name, resume.as_deref(), place, &args)
                    .await;
                if let Err(why) = &result {
                    tracing::warn!(sid, name, %why, "a built-in command failed");
                }
                self.report
                    .command_output(&sid, &command_id, &name, &args, result);
            }
        }
    }

    /// What built-in `name` of `agent` says (`Action::CommandReport`).
    async fn command_report(
        &self,
        agent: Agent,
        name: &str,
        resume: Option<&str>,
        (cwd, dir): (&str, Option<&DirMark>),
        args: &str,
    ) -> Result<slash::Output, Text> {
        if name == "diff" {
            return git::diff(cwd).await;
        }
        let Some(bin) = self.bins.get(agent) else {
            return Err(Text::command_not_found(agent.as_str()));
        };
        let text = match (agent, name) {
            (Agent::Claude, _) => slash::claude_report(&bin, name, resume, cwd, dir).await,
            (Agent::Codex, "review") => codex::review(&bin, cwd, args).await,
            (Agent::Codex, _) => Err(Text::command_not_offered()),
        };
        text.map(slash::Output::markdown)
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

/// The parent of process `pid`, when it can be read.
#[cfg(target_os = "macos")]
pub(crate) fn proc_parent(pid: u32) -> Option<u32> {
    let pid = i32::try_from(pid).ok().filter(|p| *p > 1)?;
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
    (n == size).then_some(info.pbi_ppid)
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn proc_parent(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    fields.get(1)?.parse().ok()
}

/// When process `pid` started, as `proc_info` gives it: with the pid, it names one process.
pub(crate) fn proc_start(pid: u32) -> Option<String> {
    let pid = i32::try_from(pid).ok().filter(|p| *p > 1)?;
    proc_info(pid).map(|p| p.start)
}

/// When process `pid` started, as `proc_start`, and its executable.
fn proc_start_and_exe(pid: u32) -> Option<(String, String)> {
    let pid = i32::try_from(pid).ok().filter(|p| *p > 1)?;
    proc_info(pid).map(|p| (p.start, p.exe))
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
        let secret = "a".repeat(SECRET_LEN);
        assert_eq!(
            marker(&format!("[denrei {secret}] go")),
            Some(Some(Marker::Launch(secret)))
        );
        // A launch marker carries the secret, not an id.
        assert_eq!(marker(&format!("[denrei {id}] go")), Some(None));
        assert_eq!(
            marker(&format!("[denrei-wake {id}] go on")),
            Some(Some(Marker::Wake(id)))
        );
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
    fn a_directory_is_known_by_more_than_its_path() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap().join("d");
        std::fs::create_dir(&dir).unwrap();
        let path = dir.to_str().unwrap();
        let first = dir_identity(path).unwrap();
        assert_eq!(dir_identity(path), Some(first));
        // The disk has another number after a restart of the Mac.
        let remounted = DirId {
            dev: first.dev + 1,
            ..first
        };
        assert_eq!(dir_identity(path), Some(remounted));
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
}
