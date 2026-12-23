//! Who has a Claude Code conversation at the Mac
//! (docs/spec/02-agent-adapters.md#who-has-it-at-the-mac), from Claude Code's own records of
//! its sessions (`<claude>/sessions/<pid>.json`).
//!
//! A process of the Claude desktop app that is idle, with nothing it would go on with by
//! itself, holds nothing: the app reads what others wrote before its user's next message.
//! Any other process does.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::Value;

/// The most a session record is read of: they are a few hundred bytes.
const RECORD_MAX: u64 = 64 * 1024;

/// Where a process that has a conversation at the Mac belongs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Place {
    /// The Claude desktop app.
    ClaudeApp,
    /// Claude Code in a terminal.
    Terminal,
    /// Another program: an editor, the Agent SDK, `claude rc`.
    Other,
    /// Its record doesn't say.
    Unknown,
}

impl Place {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeApp => "claude_app",
            Self::Terminal => "terminal",
            Self::Other => "other",
            Self::Unknown => "unknown",
        }
    }
}

/// What it does there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Doing {
    Idle,
    /// A turn runs.
    Busy,
    /// A turn waits for the user (an approval, a question).
    Waiting,
    /// No turn runs, but something it started does, or is scheduled in it.
    Background,
    Unknown,
}

impl Doing {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Busy => "busy",
            Self::Waiting => "waiting",
            Self::Background => "background",
            Self::Unknown => "unknown",
        }
    }
}

/// A process at the Mac that has a conversation: nothing of the daemon's runs it meanwhile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MacHold {
    pub place: Place,
    pub doing: Doing,
}

#[cfg(test)]
impl MacHold {
    /// Claude Code in a terminal, waiting for its user.
    pub const TERMINAL: Self = Self {
        place: Place::Terminal,
        doing: Doing::Idle,
    };
    /// The desktop app, in a turn.
    pub const APP: Self = Self {
        place: Place::ClaudeApp,
        doing: Doing::Busy,
    };
}

/// Who has a conversation besides the daemon, as the records say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Seen {
    /// Nobody.
    Free,
    Held(MacHold),
    /// It can't be told: the records, or one of a live process, can't be read.
    Unreadable,
}

/// Who has conversation `conversation` besides the daemon's own processes (`ours`), as Claude
/// Code's records in `dir` say now.
pub fn held_elsewhere(dir: &Path, conversation: &str, ours: &[u32]) -> Seen {
    held_in(live_records(dir).as_deref(), conversation, ours)
}

/// `held_elsewhere`, from records read before (`None`: they couldn't be read). With several
/// processes, the one that is hardest to get past counts.
pub fn held_in(records: Option<&[Live]>, conversation: &str, ours: &[u32]) -> Seen {
    let Some(records) = records else {
        return Seen::Unreadable;
    };
    let mut unreadable = false;
    let mut held: Option<MacHold> = None;
    for r in records.iter().filter(|r| !ours.contains(&r.pid)) {
        match r.conversation.as_deref() {
            Some(c) if c == conversation => {
                if let Some(h) = r.hold()
                    && held.is_none_or(|was| was.place < h.place)
                {
                    held = Some(h);
                }
            }
            Some(_) => {}
            None => unreadable = true,
        }
    }
    match held {
        Some(h) => Seen::Held(h),
        None if unreadable => Seen::Unreadable,
        None => Seen::Free,
    }
}

/// A live process Claude Code has a record of.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Live {
    pub pid: u32,
    /// The conversation it has open; `None` when the record can't be read.
    pub conversation: Option<String>,
    /// `interactive`, or a background session's.
    pub kind: Option<String>,
    /// What started it: `cli` (a terminal), `claude-desktop`, `sdk-cli`.
    pub entrypoint: Option<String>,
    /// `idle`, `busy`, `waiting`, or `shell`: idle, while a command it started runs.
    pub status: Option<String>,
    /// When the status last changed, and when the process started (ms since the epoch).
    pub status_at: i64,
    pub started_at: i64,
    /// Claude Code's directory, where the conversation's transcript is.
    pub(crate) config: PathBuf,
}

impl Live {
    fn place(&self) -> Place {
        match self.entrypoint.as_deref() {
            Some("claude-desktop") => Place::ClaudeApp,
            // A background session (`claude --bg`) has no terminal of its own.
            Some("cli") if self.kind.as_deref() == Some("interactive") => Place::Terminal,
            Some(_) => Place::Other,
            None => Place::Unknown,
        }
    }

    fn doing(&self) -> Doing {
        match self.status.as_deref() {
            Some("idle") => Doing::Idle,
            Some("busy") => Doing::Busy,
            Some("waiting") => Doing::Waiting,
            Some("shell") => Doing::Background,
            _ => Doing::Unknown,
        }
    }

    /// How it holds its conversation, if it does. The desktop app starts a process as it
    /// shows a conversation, and one that is idle does nothing until the user writes in the
    /// app, which reads the conversation again first: it holds nothing, unless something it
    /// runs or has scheduled would have it go on by itself.
    pub fn hold(&self) -> Option<MacHold> {
        let place = self.place();
        let mut doing = self.doing();
        if place == Place::ClaudeApp && doing == Doing::Idle {
            if !self.goes_on() {
                return None;
            }
            doing = Doing::Background;
        }
        Some(MacHold { place, doing })
    }

    /// Whether the idle process may start a turn by itself, as the transcript tells
    /// (`Work`). One that can't be read in time may.
    fn goes_on(&self) -> bool {
        let Some(conversation) = &self.conversation else {
            return true;
        };
        let key = (self.pid, self.started_at, conversation.clone());
        let mut all = WORK.lock().unwrap_or_else(|e| e.into_inner());
        if !all.contains_key(&key) {
            all.retain(|(pid, ..), _| pid_alive(*pid));
        }
        let work = all.entry(key).or_default();
        let read = work.read(self, Instant::now() + WORK_WAIT);
        !read || work.under_way(self.status_at, crate::util::now_ms())
    }
}

/// How long a look may read a transcript for what a process has under way. A long one is
/// read on at the next look.
const WORK_WAIT: Duration = Duration::from_millis(500);

/// What was read of each idle desktop process's transcript: by its pid, start and
/// conversation.
type Works = HashMap<(u32, i64, String), Work>;
static WORK: std::sync::LazyLock<Mutex<Works>> = std::sync::LazyLock::new(Default::default);

/// How long after its time a schedule still counts as to come: Claude Code starts one up to
/// half a minute late, and later still when the Mac slept.
const SCHEDULE_GRACE: i64 = 5 * 60 * 1000;

/// What an idle process has that would have it start a turn, as its conversation's transcript
/// says, read on from `offset` at each look.
#[derive(Debug, Default)]
struct Work {
    path: Option<PathBuf>,
    offset: u64,
    /// The background commands and monitors it runs, and until when (`None`: until one is
    /// said to have ended).
    tasks: HashMap<String, Option<i64>>,
    /// The prompts scheduled (`CronCreate`): when each comes, and when it lapses.
    schedules: HashMap<String, Schedule>,
    /// When the latest `ScheduleWakeup` comes.
    wakeup: i64,
}

#[derive(Debug)]
struct Schedule {
    once: bool,
    at: i64,
    until: Option<i64>,
}

impl Work {
    /// Reads the transcript of `live`'s conversation to its end; `false`: not by `until`, or
    /// not at all.
    fn read(&mut self, live: &Live, until: Instant) -> bool {
        let Some(conversation) = &live.conversation else {
            return false;
        };
        if self.path.is_none() {
            self.path = transcript_of(&live.config, conversation);
        }
        // Nothing was said yet in a new conversation.
        let Some(path) = &self.path else {
            return true;
        };
        let Some(mut f) = open_file(path) else {
            return false;
        };
        let Ok(len) = f.metadata().map(|m| m.len()) else {
            return false;
        };
        if len < self.offset {
            // Rewritten: read from its start again.
            *self = Self {
                path: self.path.take(),
                ..Self::default()
            };
        }
        if f.seek(SeekFrom::Start(self.offset)).is_err() {
            return false;
        }
        let mut lines = std::io::BufReader::with_capacity(1 << 18, f);
        let mut line = Vec::new();
        loop {
            line.clear();
            match lines.read_until(b'\n', &mut line) {
                Ok(0) => return true,
                // Still being written: read at the next look.
                Ok(_) if line.last() != Some(&b'\n') => return true,
                Ok(n) => {
                    self.line(&line, live.started_at);
                    self.offset += n as u64;
                }
                Err(_) => return false,
            }
            if Instant::now() >= until {
                return self.offset >= len;
            }
        }
    }

    /// Takes in one line. What was written after the process started by another process (the
    /// daemon's own, say) is that one's. Commands end with their process; schedules are taken
    /// over by the next one that opens the conversation.
    fn line(&mut self, line: &[u8], started_at: i64) {
        if !TELLING.is_match(line) {
            return;
        }
        // A notification of a task that ended, wherever it is kept; one of a monitor's lines
        // has no status.
        let text = String::from_utf8_lossy(line);
        if text.contains("<task-id>") && text.contains("<status>") {
            self.tasks
                .retain(|id, _| !text.contains(&format!("<task-id>{id}</task-id>")));
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        let at = v
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(ms_of)
            .unwrap_or(started_at);
        let before = at < started_at;
        let own = v.get("entrypoint").and_then(Value::as_str) == Some("claude-desktop");
        let Some(r) = v.get("toolUseResult").filter(|_| before || own) else {
            return;
        };
        let text = |k: &str| r.get(k).and_then(Value::as_str).map(str::to_owned);
        let number = |k: &str| r.get(k).and_then(Value::as_i64);
        if !before {
            if let Some(id) = text("backgroundTaskId") {
                self.tasks.insert(id, None);
            }
            if let (Some(id), Some(time)) = (text("taskId"), number("timeoutMs")) {
                let for_good = r.get("persistent").and_then(Value::as_bool) == Some(true);
                self.tasks.insert(id, (!for_good).then_some(at + time));
            }
            // Stopped by the agent.
            if let Some(id) = text("task_id") {
                self.tasks.remove(&id);
            }
        }
        if let Some(at) = number("scheduledFor") {
            self.wakeup = self.wakeup.max(at);
        }
        if let Some(id) = text("id") {
            match number("nextFireAt") {
                Some(next) => {
                    let schedule = Schedule {
                        once: r.get("recurring").and_then(Value::as_bool) == Some(false),
                        at: next,
                        until: number("maxAgeMs").map(|age| at + age),
                    };
                    self.schedules.insert(id, schedule);
                }
                // `CronDelete` answers with the id alone.
                None => {
                    self.schedules.remove(&id);
                }
            }
        }
    }

    /// Whether anything is still to come at `now`. `idle_since`: when the process last went
    /// idle; what was due before that has come.
    fn under_way(&self, idle_since: i64, now: i64) -> bool {
        let to_come = |at: i64| at > idle_since && now < at + SCHEDULE_GRACE;
        self.tasks
            .values()
            .any(|until| until.is_none_or(|at| now < at + SCHEDULE_GRACE))
            || self.schedules.values().any(|s| {
                if s.once {
                    to_come(s.at)
                } else {
                    s.until.is_none_or(|until| now < until)
                }
            })
            || to_come(self.wakeup)
    }
}

/// The lines `Work::line` looks into: of the megabytes a transcript may have, a few.
static TELLING: std::sync::LazyLock<regex::bytes::Regex> = std::sync::LazyLock::new(|| {
    regex::bytes::Regex::new(
        r#""backgroundTaskId"|"taskId"|<task-id>|"task_id"|"nextFireAt"|"scheduledFor"|"toolUseResult":\{"id""#,
    )
    .expect("a fixed pattern")
});

/// An RFC 3339 time as ms since the epoch.
fn ms_of(time: &str) -> Option<i64> {
    let at = humantime::parse_rfc3339(time).ok()?;
    let since = at.duration_since(std::time::UNIX_EPOCH).ok()?;
    i64::try_from(since.as_millis()).ok()
}

/// The transcript of `conversation` under Claude Code's directory `config`.
fn transcript_of(config: &Path, conversation: &str) -> Option<PathBuf> {
    crate::launch::history::claude_transcript(
        &crate::launch::Locations {
            claude: config.to_owned(),
            codex: PathBuf::new(),
            home: PathBuf::new(),
        },
        conversation,
    )
}

/// Opens `path` to read: a regular file (never followed through a link, nor a pipe waited
/// on).
fn open_file(path: &Path) -> Option<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    f.metadata().ok()?.is_file().then_some(f)
}

/// Reads session record `path`, of at most `RECORD_MAX` bytes, holding JSON.
fn read_record(path: &Path) -> Option<Value> {
    let f = open_file(path)?;
    if f.metadata().ok()?.len() > RECORD_MAX {
        return None;
    }
    let mut bytes = Vec::new();
    f.take(RECORD_MAX).read_to_end(&mut bytes).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// The live processes Claude Code lists in `dir`, with the conversation each has open
/// (`None` if its record can't be read). `None` when `dir` can't be read, or one of its
/// records names no process (one that isn't there lists none).
pub fn live_records(dir: &Path) -> Option<Vec<Live>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(Vec::new()),
        Err(_) => return None,
    };
    let config = dir.parent().unwrap_or(dir);
    let mut out = Vec::new();
    for e in entries {
        let path = e.ok()?.path();
        if path.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let named = path
            .file_stem()
            .and_then(|n| n.to_str())
            .and_then(|n| n.parse::<u32>().ok());
        let record = read_record(&path).unwrap_or(Value::Null);
        // A record that says nothing of whose it is may be anyone's.
        let pid = record
            .get("pid")
            .and_then(Value::as_u64)
            .and_then(|p| u32::try_from(p).ok())
            .or(named)?;
        if !pid_alive(pid) {
            continue;
        }
        let text = |k: &str| record.get(k).and_then(Value::as_str).map(str::to_owned);
        let time = |k: &str| record.get(k).and_then(Value::as_i64).unwrap_or(0);
        out.push(Live {
            pid,
            conversation: text("sessionId"),
            kind: text("kind"),
            entrypoint: text("entrypoint"),
            status: text("status"),
            status_at: time("statusUpdatedAt"),
            started_at: time("startedAt"),
            config: config.to_owned(),
        });
    }
    Some(out)
}

/// The processes of the desktop app that hold nothing, idle as they are, among `records`,
/// and that have one of `conversations`: `claude agents` lists them as any other.
pub fn idle_apps(records: &[Live], conversations: &HashSet<String>) -> Vec<u32> {
    records
        .iter()
        .filter(|r| {
            r.conversation
                .as_ref()
                .is_some_and(|c| conversations.contains(&c.to_ascii_lowercase()))
        })
        .filter(|r| r.hold().is_none())
        .map(|r| r.pid)
        .collect()
}

fn pid_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    // Signal 0 checks only: EPERM means it lives, as another user's.
    let r = unsafe { libc::kill(pid, 0) };
    r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(test)]
mod tests;
