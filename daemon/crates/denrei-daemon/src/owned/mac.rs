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
    /// It was suspended in its terminal (Ctrl-Z): it takes no signal but one that can't be
    /// caught.
    Suspended,
    Unknown,
}

impl Doing {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Busy => "busy",
            Self::Waiting => "waiting",
            Self::Background => "background",
            Self::Suspended => "suspended",
            Self::Unknown => "unknown",
        }
    }
}

/// A process at the Mac that has a conversation: nothing of the daemon's runs it meanwhile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacHold {
    pub place: Place,
    pub doing: Doing,
    /// Since when (ms since the Unix epoch), if its record says.
    pub since: Option<i64>,
    /// It is also connected to the Claude app's Remote Control.
    pub remote: bool,
    /// A terminal's idle process has something scheduled (`/loop`), which it runs when it is due.
    pub scheduled: bool,
    /// The process, when the daemon may close it (`close_terminal`): Claude Code in a terminal,
    /// surely the one its record is of, and the only one with the conversation.
    pub process: Option<Process>,
}

impl MacHold {
    /// Names the process to devices, when the daemon may close it.
    pub fn name(&self) -> Option<String> {
        self.process.as_ref().map(Process::name)
    }
}

/// A process, by its pid and start time (as `crate::launch::proc_start` gives it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    pub start: String,
    /// The version of Claude Code its record names: what runs in it is checked by it.
    pub version: Option<String>,
}

impl Process {
    /// What devices name it by: nothing of the process can be told from it, and none can be
    /// made up. Good for this run of the daemon.
    fn name(&self) -> String {
        use hmac::{Hmac, KeyInit, Mac};
        use rand_core::Rng;
        static SECRET: std::sync::LazyLock<[u8; 32]> = std::sync::LazyLock::new(|| {
            let mut secret = [0; 32];
            denrei_proto::rng::OsRng.fill_bytes(&mut secret);
            secret
        });
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(&*SECRET).expect("any length is a key");
        mac.update(format!("{} {}", self.pid, self.start).as_bytes());
        data_encoding::BASE64URL_NOPAD.encode(&mac.finalize().into_bytes()[..16])
    }
}

#[cfg(test)]
impl MacHold {
    /// Claude Code in a terminal, waiting for its user.
    pub const TERMINAL: Self = Self {
        place: Place::Terminal,
        doing: Doing::Idle,
        since: None,
        remote: false,
        scheduled: false,
        process: None,
    };
    /// The desktop app, in a turn.
    pub const APP: Self = Self {
        place: Place::ClaudeApp,
        doing: Doing::Busy,
        since: None,
        remote: false,
        scheduled: false,
        process: None,
    };

    /// Claude Code in a terminal that the daemon may close, as process `pid`.
    pub fn closable(pid: u32, doing: Doing) -> Self {
        Self {
            doing,
            process: Some(Process {
                pid,
                start: "1.000000".into(),
                version: None,
            }),
            ..Self::TERMINAL
        }
    }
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
    let mut holders = 0;
    // (the command the daemon runs may be a wrapper, with Claude Code under it)
    let is_ours = |pid: u32| ours.iter().any(|o| *o == pid || runs_under(pid, *o));
    let about = |r: &&Live| r.conversation.as_deref().is_none_or(|c| c == conversation);
    for r in records.iter().filter(about).filter(|r| !is_ours(r.pid)) {
        match r.conversation.as_deref() {
            Some(c) if c == conversation => {
                if let Some(h) = r.hold() {
                    holders += 1;
                    if held.as_ref().is_none_or(|was| was.place < h.place) {
                        held = Some(h);
                    }
                }
            }
            Some(_) => {}
            None => unreadable = true,
        }
    }
    match held {
        Some(mut h) => {
            // Closing one of several leaves the others.
            h.process = h.process.filter(|_| holders == 1 && !unreadable);
            Seen::Held(h)
        }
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
    /// When the process started, as `ps` says it, in UTC (`Wed Dec 23 13:55:34 2026`).
    pub proc_start: Option<String>,
    pub version: Option<String>,
    /// Connected to Remote Control.
    pub remote: bool,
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
        // It ended since its record was read.
        if matches!(look(self.pid), Look::Gone) {
            return None;
        }
        let place = self.place();
        let mut doing = self.doing();
        // (its record has no status yet in the moment it starts)
        if place == Place::ClaudeApp && (doing == Doing::Idle || self.status.is_none()) {
            if !self.goes_on() {
                return None;
            }
            doing = Doing::Background;
        }
        let mut process = None;
        if place == Place::Terminal
            && let Look::Found(p) = look(self.pid)
        {
            if p.stopped {
                doing = Doing::Suspended;
            } else if self.is(&p) {
                process = Some(Process {
                    pid: self.pid,
                    start: p.start,
                    version: self.version.clone(),
                });
            }
        }
        Some(MacHold {
            place,
            doing,
            since: (self.status_at > 0).then_some(self.status_at),
            remote: self.remote,
            scheduled: place == Place::Terminal && doing == Doing::Idle && self.scheduled(),
            process,
        })
    }

    /// Whether process `p`, which has the record's pid, is surely the one that wrote the
    /// record: it is the user's own Claude Code in a terminal (`Looked::is_claude`) and started
    /// in the second the record says. A record that outlived its process names a pid that may be
    /// anyone's, within that second too.
    fn is(&self, p: &Looked) -> bool {
        p.is_claude(self.version.as_deref())
            && self
                .proc_start
                .as_deref()
                .and_then(utc_seconds)
                .is_some_and(|at| {
                    p.start
                        .split_once('.')
                        .is_some_and(|(s, _)| s == at.to_string())
                })
    }

    /// Whether the idle process may start a turn by itself, as the transcript tells
    /// (`Work`). One that can't be read in time may.
    fn goes_on(&self) -> bool {
        self.work(|w| w.under_way(self.status_at, crate::util::now_ms()))
            .unwrap_or(true)
    }

    /// Whether the idle process has something scheduled, as far as its transcript was read.
    fn scheduled(&self) -> bool {
        self.work(|w| w.scheduled(self.status_at, crate::util::now_ms()))
            .unwrap_or(false)
    }

    /// What `of` says of the process's work; `None` when its transcript can't be read in time.
    fn work(&self, of: impl FnOnce(&Work) -> bool) -> Option<bool> {
        let conversation = self.conversation.as_ref()?;
        let key = (self.pid, self.started_at, conversation.clone());
        let mut all = WORK.lock().unwrap_or_else(|e| e.into_inner());
        if !all.contains_key(&key) {
            all.retain(|(pid, ..), _| pid_alive(*pid));
        }
        let work = all.entry(key).or_default();
        work.read(self, Instant::now() + WORK_WAIT)
            .then(|| of(work))
    }
}

/// How long a look may read a transcript for what a process has under way. A long one is
/// read on at the next look.
const WORK_WAIT: Duration = Duration::from_millis(500);

/// What was read of each idle process's transcript: by its pid, start and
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
            let Ok(path) = transcript_of(&live.config, conversation) else {
                return false;
            };
            self.path = path;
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
                    self.line(&line, live.started_at, live.entrypoint.as_deref());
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
    fn line(&mut self, line: &[u8], started_at: i64, entrypoint: Option<&str>) {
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
        let own = v.get("entrypoint").and_then(Value::as_str) == entrypoint;
        let Some(r) = v.get("toolUseResult").filter(|_| before || own) else {
            return;
        };
        let text = |k: &str| r.get(k).and_then(Value::as_str).map(str::to_owned);
        // (a schedule's next time has a fraction)
        let number = |k: &str| {
            let v = r.get(k)?;
            v.as_i64().or_else(|| v.as_f64().map(|n| n as i64))
        };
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
        self.tasks
            .values()
            .any(|until| until.is_none_or(|at| now < at + SCHEDULE_GRACE))
            || self.scheduled(idle_since, now)
    }

    /// Whether anything is scheduled to come, as in `under_way`.
    fn scheduled(&self, idle_since: i64, now: i64) -> bool {
        let to_come = |at: i64| at > idle_since && now < at + SCHEDULE_GRACE;
        self.schedules.values().any(|s| {
            if s.once {
                to_come(s.at)
            } else {
                s.until.is_none_or(|until| now < until)
            }
        }) || to_come(self.wakeup)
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

/// The transcript of `conversation` under Claude Code's directory `config`, if it has one yet.
/// `Err`: it can't be told.
fn transcript_of(config: &Path, conversation: &str) -> std::io::Result<Option<PathBuf>> {
    let projects = match std::fs::read_dir(config.join("projects")) {
        Ok(p) => p,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !crate::launch::is_uuid(conversation) {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    for project in projects {
        let path = project?.path().join(format!("{conversation}.jsonl"));
        match std::fs::symlink_metadata(&path) {
            Ok(_) => return Ok(Some(path)),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => return Err(e),
            Err(_) => {}
        }
    }
    Ok(None)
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
    let mut out = Vec::new();
    for e in entries {
        let path = e.ok()?.path();
        if path.extension().is_some_and(|x| x == "json") {
            out.extend(live_record(&path, dir)?);
        }
    }
    Some(out)
}

/// The process session record `path` (in `dir`) is of, while it lives. `None`: it names no
/// process, so it may be anyone's.
fn live_record(path: &Path, dir: &Path) -> Option<Option<Live>> {
    let named = path
        .file_stem()
        .and_then(|n| n.to_str())
        .and_then(|n| n.parse::<u32>().ok());
    let record = read_record(path).unwrap_or(Value::Null);
    let pid = record
        .get("pid")
        .and_then(Value::as_u64)
        .and_then(|p| u32::try_from(p).ok())
        .or(named)?;
    if !pid_alive(pid) {
        return Some(None);
    }
    let text = |k: &str| record.get(k).and_then(Value::as_str).map(str::to_owned);
    let time = |k: &str| record.get(k).and_then(Value::as_i64).unwrap_or(0);
    Some(Some(Live {
        pid,
        conversation: text("sessionId"),
        kind: text("kind"),
        entrypoint: text("entrypoint"),
        status: text("status"),
        status_at: time("statusUpdatedAt"),
        started_at: time("startedAt"),
        proc_start: text("procStart"),
        version: text("version"),
        remote: text("bridgeSessionId").is_some(),
        config: dir.parent().unwrap_or(dir).to_owned(),
    }))
}

/// How closing a terminal's Claude Code went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Closing {
    /// It is gone, and nothing at the Mac has the conversation.
    Closed,
    /// Nothing had it: nothing was signalled.
    Free,
    /// Nothing was signalled: what has the conversation isn't that process, or isn't idle and
    /// isn't to be interrupted, or can't be closed.
    Kept(MacHold),
    /// It was closed, and something at the Mac has the conversation again.
    Reopened(MacHold),
    /// It is gone, and whether something else has the conversation can't be read now.
    ClosedUnread,
    /// It took the signal and is still there.
    NotEnded,
    /// The session records can't be read.
    Unreadable,
    /// It is no longer to be closed: nothing was signalled.
    Withdrawn,
}

/// How long a terminal's Claude Code has to go after `SIGTERM`: it takes under a second.
const CLOSE_WAIT: Duration = Duration::from_secs(5);

/// Closes the Claude Code in a terminal that has `conversation` open, if it is still the
/// process a device was shown (`hold`, `MacHold::name`): with `SIGTERM`, to that process alone,
/// never its group. What runs in it ends with it, so one that isn't idle is closed only with
/// `interrupt`. Everything is read anew right before the signal: the record, and the process
/// it names. In doubt, nothing is signalled, and nobody's process is ever killed (`SIGKILL`).
/// `ours`: the daemon's own processes, as they are after each read of the records: one may start
/// for the conversation as soon as the terminal's is gone. `stands`: whether it is still to be
/// closed, asked last.
pub async fn close_terminal(
    dir: PathBuf,
    conversation: String,
    hold: String,
    interrupt: bool,
    ours: impl Fn() -> Vec<u32> + Clone + Send + 'static,
    stands: impl FnOnce() -> bool + Send + 'static,
) -> Closing {
    let first = {
        let (dir, conversation, ours) = (dir.clone(), conversation.clone(), ours.clone());
        // One step, so that nothing comes between what is read and the signal.
        tokio::task::spawn_blocking(move || {
            let records = live_records(&dir);
            let h = match held_in(records.as_deref(), &conversation, &ours()) {
                Seen::Held(h) => h,
                Seen::Free => return Err(Closing::Free),
                Seen::Unreadable => return Err(Closing::Unreadable),
            };
            let allowed = |doing| interrupt || doing == Doing::Idle;
            let p = match h.process.clone() {
                Some(p) if p.name() == hold && allowed(h.doing) => p,
                _ => return Err(Closing::Kept(h)),
            };
            // Its own record once more, last: a turn may have begun while the others were read,
            // or the terminal have gone to another conversation (`/clear`).
            let path = dir.join(format!("{}.json", p.pid));
            let now = live_record(&path, &dir).flatten();
            let same = now.filter(|r| r.conversation.as_deref() == Some(conversation.as_str()));
            match same.and_then(|r| r.hold()) {
                Some(n) if n.process.as_ref() == Some(&p) && allowed(n.doing) => {
                    if !stands() {
                        Err(Closing::Withdrawn)
                    } else if signal(&p) {
                        Ok(p)
                    } else {
                        Err(Closing::Kept(n))
                    }
                }
                Some(n) => Err(Closing::Kept(n)),
                None => Err(Closing::Kept(MacHold { process: None, ..h })),
            }
        })
        .await
    };
    let p = match first {
        Ok(Ok(p)) => p,
        Ok(Err(how)) => return how,
        Err(_) => return Closing::Unreadable,
    };
    tracing::info!(pid = p.pid, "closing Claude Code at the Mac for a device");
    let end = Instant::now() + CLOSE_WAIT;
    while there(&p) {
        if Instant::now() >= end {
            tracing::warn!(pid = p.pid, "it didn't close");
            return Closing::NotEnded;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    for _ in 0..3 {
        let (dir, conversation, ours) = (dir.clone(), conversation.clone(), ours.clone());
        let read = tokio::task::spawn_blocking(move || {
            let records = live_records(&dir);
            held_in(records.as_deref(), &conversation, &ours())
        });
        match read.await {
            Ok(Seen::Free) => return Closing::Closed,
            Ok(Seen::Held(h)) => return Closing::Reopened(h),
            _ => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
    Closing::ClosedUnread
}

/// Sends `SIGTERM` to process `p`, looked up once more right before, what runs in it included.
/// `false`: it isn't that process any more, isn't Claude Code in a terminal, or can't be told; it is suspended; or it runs the daemon, or is run by it.
fn signal(p: &Process) -> bool {
    let me = std::process::id();
    let Ok(pid) = libc::pid_t::try_from(p.pid) else {
        return false;
    };
    if pid <= 1 || p.pid == me || runs_under(me, p.pid) || runs_under(p.pid, me) {
        return false;
    }
    match look(p.pid) {
        Look::Found(l) if l.start == p.start && !l.stopped && l.is_claude(p.version.as_deref()) => unsafe {
            libc::kill(pid, libc::SIGTERM) == 0
        },
        _ => false,
    }
}

/// Whether process `p` still runs. One that can't be looked up may.
fn there(p: &Process) -> bool {
    match look(p.pid) {
        Look::Found(l) => l.start == p.start,
        Look::Gone => false,
        Look::Unknown => true,
    }
}

/// Whether process `pid` runs under process `above`: as its child, or a child's child.
fn runs_under(pid: u32, above: u32) -> bool {
    let mut p = pid;
    for _ in 0..64 {
        match crate::launch::proc_parent(p) {
            Some(parent) if parent == above => return true,
            Some(parent) if parent > 1 && parent != p => p = parent,
            _ => return false,
        }
    }
    false
}

/// A process as the system has it right now.
struct Looked {
    /// When it started, as `crate::launch::proc_start` gives it.
    start: String,
    uid: u32,
    /// Suspended (`SIGSTOP`, `SIGTSTP`).
    stopped: bool,
    /// It has a controlling terminal.
    terminal: bool,
    /// The program it runs (`None`: it can't be told).
    program: Option<PathBuf>,
}

impl Looked {
    /// Whether it is Claude Code of version `version`, run by this user in a terminal.
    fn is_claude(&self, version: Option<&str>) -> bool {
        self.uid == unsafe { libc::getuid() }
            && self.terminal
            && self.program.as_deref().is_some_and(|p| claudes(p, version))
    }
}

/// Whether program `path` is Claude Code's, of version `version`: a file named `claude`, or one
/// its installer keeps by version, `…/claude/versions/<version>`. One that Node.js or another
/// program runs can't be told by its path, and isn't.
fn claudes(path: &Path, version: Option<&str>) -> bool {
    fn name(p: Option<&Path>) -> Option<&str> {
        p?.file_name()?.to_str()
    }
    let versions = path.parent();
    name(Some(path)) == Some("claude")
        || (version.is_some_and(|v| name(Some(path)) == Some(v))
            && name(versions) == Some("versions")
            && name(versions.and_then(Path::parent)) == Some("claude"))
}

enum Look {
    Found(Looked),
    /// No process has the pid, or one that has exited and isn't reaped.
    Gone,
    Unknown,
}

#[cfg(target_os = "macos")]
fn look(pid: u32) -> Look {
    // `SSTOP` of <sys/proc.h>.
    const SSTOP: u32 = 4;
    let Some(pid) = i32::try_from(pid).ok().filter(|p| *p > 1) else {
        return Look::Unknown;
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
        return Look::Found(Looked {
            start: format!("{}.{:06}", info.pbi_start_tvsec, info.pbi_start_tvusec),
            uid: info.pbi_uid,
            stopped: info.pbi_status == SSTOP,
            // `NODEV` of <sys/param.h>.
            terminal: info.e_tdev != u32::MAX,
            program: program(pid),
        });
    }
    match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::ESRCH) => Look::Gone,
        _ => Look::Unknown,
    }
}

/// The program process `pid` runs.
#[cfg(target_os = "macos")]
fn program(pid: i32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let mut path = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let size = path.len() as u32;
    let n = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), size) };
    path.truncate(usize::try_from(n).ok().filter(|n| *n > 0)?);
    Some(std::ffi::OsString::from_vec(path).into())
}

/// Only macOS gives a start time that a session record's can be compared with.
#[cfg(not(target_os = "macos"))]
fn look(_: u32) -> Look {
    Look::Unknown
}

/// A time as `ps -o lstart` writes it, in UTC (`Wed Dec 23 13:55:34 2026`), in seconds since the
/// epoch.
fn utc_seconds(text: &str) -> Option<i64> {
    let words: Vec<&str> = text.split_whitespace().collect();
    let [_, month, day, time, year] = words[..] else {
        return None;
    };
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month = MONTHS.iter().position(|m| *m == month)? + 1;
    let day: u32 = day.parse().ok()?;
    let year: u32 = year.parse().ok()?;
    ms_of(&format!("{year:04}-{month:02}-{day:02}T{time}Z")).map(|ms| ms / 1000)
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
