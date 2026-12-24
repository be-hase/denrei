//! What runs in the background of a session, for a device to look at and to end
//! (docs/spec/02-agent-adapters.md#background-tasks-on-a-device): the commands about it that
//! wait for the agent, and what a task wrote made fit to show.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

use denrei_proto::{CommandOp, CommandResult, TaskInfo, TaskLog, TaskOutput, TasksList, Text};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use crate::control::SharedEngine;
use crate::owned::codex::Connector;
use crate::redact::{REDACTED, Redactor};
use crate::task_log::{self, Log, Page};

/// The most of a task's output a device is shown: its end.
pub const SHOWN: usize = 8 * 1024;
/// The most of it read: enough that a cut leaves the start of few secrets behind.
pub const READ: usize = 64 * 1024;
/// How long the agent has to say what a task wrote.
const OUTPUT_WAIT: Duration = Duration::from_secs(3);
/// How long the agent has for a page of a subagent's log: a connection to Codex may have to be
/// made for it.
const LOG_WAIT: Duration = Duration::from_secs(10);
/// How long the tasks a device stopped have to end.
const STOP_WAIT: Duration = Duration::from_secs(3);
/// How much of a subagent's transcript is read, from its end.
const TRANSCRIPT: u64 = 512 * 1024;
/// How much of a list goes out whole; a record takes 256 KiB.
const LISTED: usize = 96 * 1024;
/// How many of a subagent's tool calls are shown.
const CALLS: usize = 10;

/// What a command about a session's tasks asks of the driver that runs the agent.
#[derive(Debug)]
pub enum TaskAsk {
    /// What task `id` wrote. Dropped unanswered: it can't be told.
    Output {
        id: String,
        answer: oneshot::Sender<Raw>,
    },
    /// Page `page` of the log of subagent `id`, whether it `runs` or has ended. Dropped
    /// unanswered: it can't be told.
    Log {
        id: String,
        page: Page,
        runs: bool,
        answer: oneshot::Sender<Log>,
    },
    /// End these; answered once none of them runs.
    Stop {
        ids: Vec<String>,
        /// Also what the Mac started, or may have: the user means that one.
        mac: bool,
        answer: oneshot::Sender<()>,
    },
    /// Cancel every wakeup the agent set for itself, once no turn runs.
    CancelWakeups,
}

/// How a device reaches the driver.
pub type Door = mpsc::UnboundedSender<TaskAsk>;

/// Output as the agent gave it: its end, if `cut`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Raw {
    pub text: String,
    pub cut: bool,
}

/// How a background task ended.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ended {
    /// `done`, `failed` or `stopped`.
    pub state: &'static str,
    pub exit: Option<i64>,
    /// What it wrote, if that came with its end.
    pub output: Option<Raw>,
}

/// Where a task's output is.
pub enum Plan {
    /// It was kept as the task ended.
    Kept(TaskOutput),
    /// The driver has it.
    Ask(Door),
    /// A Claude Code subagent's transcript.
    Transcript(PathBuf),
}

/// Where a subagent's log is.
pub enum LogPlan {
    /// A Claude Code subagent's transcript, and where it is with those of the others.
    Transcript(PathBuf, crate::owned::agents::Place),
    /// Codex has it: asked through the driver, or on a connection of its own from this
    /// directory.
    Codex(Option<Door>, std::sync::Arc<dyn Connector>, String),
}

fn lock(e: &SharedEngine) -> std::sync::MutexGuard<'_, crate::engine::Engine> {
    e.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether `op` is one of the commands `command` runs.
pub fn is_command(op: &CommandOp) -> bool {
    matches!(
        op,
        CommandOp::TasksList { .. }
            | CommandOp::TaskOutput { .. }
            | CommandOp::TaskLog { .. }
            | CommandOp::TaskStop { .. }
    )
}

/// Whether `op` waits for the agent.
pub fn waits(op: &CommandOp) -> bool {
    matches!(
        op,
        CommandOp::TaskOutput { .. } | CommandOp::TaskLog { .. } | CommandOp::TaskStop { .. }
    )
}

/// Runs a command about a session's tasks, off the engine's lock.
pub async fn command(engine: &SharedEngine, id: &str, op: &CommandOp) -> CommandResult {
    let named = |mut r: CommandResult| {
        id.clone_into(&mut r.command_id);
        r
    };
    let data = |v: Result<Value, serde_json::Error>| {
        let mut r = CommandResult::ok(id, None);
        r.data = v.ok();
        r
    };
    match op {
        CommandOp::TasksList { s } => {
            let (tasks, files) = {
                let e = lock(engine);
                let files = e.agents_place(s).map(|p| (p, e.redactor().clone()));
                match e.tasks_list(s) {
                    Ok(tasks) => (tasks, files),
                    Err(r) => return named(r),
                }
            };
            let read = move || match files {
                Some((place, redactor)) => {
                    let files = place.all(crate::store::TASKS_KEPT, &redactor);
                    crate::owned::agents::joined(tasks, files, crate::store::TASKS_KEPT)
                }
                None => tasks,
            };
            match tokio::task::spawn_blocking(read).await {
                Ok(tasks) => data(serde_json::to_value(TasksList {
                    tasks: fitted(tasks),
                })),
                Err(_) => CommandResult::err(id, "unavailable", Text::task_unread()),
            }
        }
        CommandOp::TaskOutput { s, task } => {
            let plan = lock(engine).task_output_plan(s, task);
            let (plan, state) = match plan {
                Ok(p) => p,
                Err(r) => {
                    // A command of a process at the Mac.
                    let place = lock(engine).agents_place(s);
                    let task = task.clone();
                    let read = move || {
                        let place = place?;
                        crate::owned::commands::output(&place.log, place.since, &task)
                    };
                    let redactor = lock(engine).redactor().clone();
                    return match tokio::task::spawn_blocking(read).await.ok().flatten() {
                        Some((Some(raw), state)) => data(serde_json::to_value(TaskOutput {
                            state: state.into(),
                            ..show(&redactor, &raw)
                        })),
                        Some((None, _)) => CommandResult::err(id, "no_output", Text::task_unread()),
                        None => named(r),
                    };
                }
            };
            let shown = match plan {
                Plan::Kept(o) => Some(o),
                Plan::Transcript(path) => agent_output(engine, &path).await,
                Plan::Ask(door) => {
                    let (answer, rx) = oneshot::channel();
                    let ask = TaskAsk::Output {
                        id: task.clone(),
                        answer,
                    };
                    let raw = match door.send(ask) {
                        Ok(()) => tokio::time::timeout(OUTPUT_WAIT, rx)
                            .await
                            .ok()
                            .and_then(Result::ok),
                        Err(_) => None,
                    };
                    raw.map(|raw| show(&lock(engine).redactor().clone(), &raw))
                }
            };
            match shown {
                Some(o) => data(serde_json::to_value(TaskOutput { state, ..o })),
                None => CommandResult::err(id, "unavailable", Text::task_unread()),
            }
        }
        CommandOp::TaskLog {
            s,
            task,
            after,
            before,
        } => {
            let (plan, state) = match lock(engine).task_log_plan(s, task) {
                Ok(p) => p,
                Err(r) => return named(r),
            };
            let state = match &plan {
                LogPlan::Transcript(_, place) if state.as_deref() != Some("running") => {
                    let (place, task) = (place.clone(), task.clone());
                    let redactor = lock(engine).redactor().clone();
                    let read = move || place.one(&task, &redactor);
                    let file = tokio::task::spawn_blocking(read).await.ok().flatten();
                    let file = file.map(|t| t.state);
                    // It goes on at the Mac, after what the daemon kept of it.
                    match file.as_deref() {
                        Some("running") => file,
                        _ => state.or(file),
                    }
                }
                _ => state,
            };
            let Some(state) = state else {
                return CommandResult::err(id, "not_found", Text::task_unknown());
            };
            let page = Page::new(after.as_deref(), before.as_deref());
            let read = read_log(engine, plan, task, page, state == "running");
            match tokio::time::timeout(LOG_WAIT, read).await.ok().flatten() {
                Some(log) => data(serde_json::to_value(TaskLog {
                    items: log.items,
                    earlier: log.earlier,
                    gap: log.gap,
                    state,
                })),
                None => CommandResult::err(id, "unavailable", Text::task_unread()),
            }
        }
        CommandOp::TaskStop { s, task, mac } => {
            let (door, ids) = match lock(engine).task_stop_plan(id, s, task.as_deref(), *mac) {
                Ok(p) => p,
                Err(r) => return named(r),
            };
            let (answer, rx) = oneshot::channel();
            let asked = door
                .send(TaskAsk::Stop {
                    ids,
                    mac: *mac && task.is_some(),
                    answer,
                })
                .is_ok();
            // The driver gone: the process went meanwhile, or the connection did.
            let ended = asked && matches!(tokio::time::timeout(STOP_WAIT, rx).await, Ok(Ok(())));
            if ended {
                CommandResult::ok(id, None)
            } else {
                CommandResult::err(id, "still_runs", Text::task_runs_on())
            }
        }
        _ => CommandResult::err(id, "bad_request", Text::plain("not run here")),
    }
}

/// Page `page` of the log of subagent `task`. `None`: it can't be read.
async fn read_log(
    engine: &SharedEngine,
    plan: LogPlan,
    task: &str,
    page: Page,
    runs: bool,
) -> Option<Log> {
    let redactor = lock(engine).redactor().clone();
    let (door, connector, cwd) = match plan {
        LogPlan::Transcript(path, _) => {
            let read = move || task_log::claude(&path, &page, runs, &redactor);
            return tokio::task::spawn_blocking(read).await.ok().flatten();
        }
        LogPlan::Codex(door, connector, cwd) => (door, connector, cwd),
    };
    if let Some(door) = door {
        let (answer, rx) = oneshot::channel();
        let ask = TaskAsk::Log {
            id: task.to_owned(),
            page: page.clone(),
            runs,
            answer,
        };
        if door.send(ask).is_ok()
            && let Ok(log) = rx.await
        {
            return Some(log);
        }
    }
    crate::owned::codex::subagent_log(&*connector, &cwd, task, &page, runs, &redactor).await
}

/// `tasks` in one record of the channel: past `LISTED` bytes, the older ones go without their
/// command lines, and the longest titles are cut; past twice that, they are left out.
fn fitted(mut tasks: Vec<TaskInfo>) -> Vec<TaskInfo> {
    let len = |t: &TaskInfo| serde_json::to_string(t).map_or(0, |j| j.len());
    let mut size = 0;
    tasks.retain_mut(|t| {
        if size + len(t) > LISTED {
            t.command = None;
            t.title = crate::util::truncate_chars(&t.title, 200);
        }
        size += len(t);
        size <= 2 * LISTED
    });
    tasks
}

/// `raw` as a device is shown it: plain text with what escape sequences and other controls do
/// left out, masked, and its end alone.
pub fn show(redactor: &Redactor, raw: &Raw) -> TaskOutput {
    let mut out = TaskOutput {
        truncated: raw.cut,
        ..TaskOutput::default()
    };
    if binary(&raw.text) {
        out.binary = true;
        return out;
    }
    let mut text = plain(&raw.text);
    if raw.cut {
        // A line that isn't whole may be the end of a secret, which nothing tells any more.
        let rest = text
            .split_once('\n')
            .or_else(|| text.split_once(char::is_whitespace));
        text = rest.map_or_else(String::new, |(_, rest)| rest.to_owned());
        text = without_key_end(&text);
    }
    let text = without_key_start(redactor.text(&text));
    let text = text.trim_end();
    let mut from = text.len().saturating_sub(SHOWN);
    if from > 0 {
        while !text.is_char_boundary(from) {
            from += 1;
        }
        // From a line's start, unless the last line alone is longer.
        from = text[from..].find('\n').map_or(from, |n| from + n + 1);
        out.truncated = true;
    }
    text[from..].clone_into(&mut out.text);
    out
}

/// `text`, masked, up to a private key that isn't all there yet.
fn without_key_start(text: String) -> String {
    let start = text.rmatch_indices("-----BEGIN ").find(|(at, _)| {
        let line = text[*at..].lines().next().unwrap_or_default();
        line.contains("PRIVATE KEY-----")
    });
    match start {
        Some((at, _)) => format!("{}{REDACTED}", &text[..at]),
        None => text,
    }
}

/// The text after a private key whose start was cut off: up to its end, or as far as its lines
/// go.
fn without_key_end(text: &str) -> String {
    let body = |l: &str| {
        let b64 = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=');
        l.len() >= 24 && l.bytes().all(b64)
    };
    let lines = text.split_inclusive('\n');
    let its: usize = lines.take_while(|l| body(l.trim_end())).map(str::len).sum();
    if its > 0 {
        return format!("{REDACTED}\n{}", without_key_end(&text[its..]));
    }
    const END: &str = "PRIVATE KEY-----";
    let Some(at) = text.find("-----END ") else {
        return text.to_owned();
    };
    if text[..at].contains("-----BEGIN ") {
        return text.to_owned();
    }
    match text[at..].find(END) {
        Some(n) => format!("{REDACTED}{}", &text[at + n + END.len()..]),
        None => text.to_owned(),
    }
}

/// Whether `text`, read as UTF-8 with what isn't replaced, is of something else.
fn binary(text: &str) -> bool {
    let (mut odd, mut all) = (0usize, 0usize);
    for c in text.chars() {
        all += 1;
        let control = c.is_control() && !matches!(c, '\n' | '\r' | '\t' | '\x08' | '\x1b' | '\x07');
        odd += usize::from(control || c == char::REPLACEMENT_CHARACTER);
    }
    odd * 10 > all
}

/// `text` as a terminal would leave it on a page: no escape sequences, a line written over
/// (`\r`, as progress bars do) as it was last, and no other controls.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    // Where the line being written starts, and whether what comes next writes over it.
    let (mut line, mut over) = (0usize, false);
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\x1b' => skip_escape(&mut it),
            '\r' => over = true,
            '\n' => {
                out.push('\n');
                (line, over) = (out.len(), false);
            }
            '\x08' => {
                if out.len() > line {
                    out.pop();
                }
            }
            c if c.is_control() && c != '\t' => {}
            c => {
                if std::mem::take(&mut over) {
                    out.truncate(line);
                }
                out.push(c);
            }
        }
    }
    out
}

/// Past the escape sequence that `ESC` began.
fn skip_escape(it: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    match it.next() {
        // CSI: parameters, then a final byte.
        Some('[') => {
            for c in it.by_ref() {
                if ('\x40'..='\x7e').contains(&c) {
                    break;
                }
            }
        }
        // OSC, DCS and the like: until BEL or ST.
        Some(']' | 'P' | 'X' | '^' | '_') => {
            while let Some(c) = it.next() {
                if c == '\x07' || (c == '\x1b' && it.next_if_eq(&'\\').is_some()) {
                    break;
                }
            }
        }
        // A character set: one byte more.
        Some('(' | ')' | '*' | '+' | '#' | '%') => {
            it.next();
        }
        _ => {}
    }
}

/// The end of a command's output as it comes, for a command that may run for days.
#[derive(Debug, Default)]
pub struct Tail(Raw);

impl Tail {
    /// Output whose start wasn't seen.
    pub fn from_middle() -> Self {
        Self(Raw {
            text: String::new(),
            cut: true,
        })
    }

    pub fn push(&mut self, more: &str) {
        let text = &mut self.0.text;
        text.push_str(more);
        if text.len() > 2 * READ {
            let mut from = text.len() - READ;
            while !text.is_char_boundary(from) {
                from += 1;
            }
            text.drain(..from);
            self.0.cut = true;
        }
    }

    pub fn raw(&self) -> &Raw {
        &self.0
    }
}

/// What the Claude Code subagent whose transcript is `path` did last, and said last. `None`: it
/// can't be read.
pub async fn agent_output(engine: &SharedEngine, path: &Path) -> Option<TaskOutput> {
    let path = path.to_owned();
    let redactor = lock(engine).redactor().clone();
    tokio::time::timeout(
        OUTPUT_WAIT,
        tokio::task::spawn_blocking(move || {
            let raw = Raw {
                text: agent_text(&read_end(&path)?, &redactor),
                cut: false,
            };
            Some(show(&redactor, &raw))
        }),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .flatten()
}

/// The end of the file at `path`, from a line's start.
fn read_end(path: &Path) -> Option<String> {
    let mut f = crate::util::open_regular(path.to_str()?)?;
    let len = f.metadata().ok()?.len();
    let from = len.saturating_sub(TRANSCRIPT);
    f.seek(SeekFrom::Start(from)).ok()?;
    let mut buf = Vec::new();
    f.take(TRANSCRIPT).read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf).into_owned();
    Some(match text.split_once('\n') {
        Some((_, rest)) if from > 0 => rest.to_owned(),
        _ => text,
    })
}

/// A subagent's last tool calls, one a line, then what it said last, from its transcript's
/// records.
fn agent_text(records: &str, redactor: &Redactor) -> String {
    let (mut calls, mut said) = (Vec::new(), None);
    for line in records.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if v.get("type").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        for block in v
            .pointer("/message/content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let s = |k: &str| block.get(k).and_then(Value::as_str);
            match s("type") {
                Some("tool_use") => {
                    let mut input = block.get("input").cloned().unwrap_or(Value::Null);
                    redactor.value(&mut input);
                    calls.push(crate::diff::tool_summary(
                        s("name").unwrap_or("tool"),
                        &input,
                    ));
                }
                Some("text") => {
                    if let Some(t) = s("text").filter(|t| !t.trim().is_empty()) {
                        said = Some(t.trim().to_owned());
                    }
                }
                _ => {}
            }
        }
    }
    agent_page(&calls, said.as_deref())
}

/// What a subagent did and said, as one text.
pub fn agent_page(calls: &[String], said: Option<&str>) -> String {
    let calls = calls[calls.len().saturating_sub(CALLS)..].join("\n");
    match said {
        Some(said) if calls.is_empty() => said.to_owned(),
        Some(said) => format!("{calls}\n\n{said}"),
        None => calls,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn shown(text: &str, cut: bool) -> TaskOutput {
        let raw = Raw {
            text: text.into(),
            cut,
        };
        show(&Redactor::new(&[]).unwrap(), &raw)
    }

    #[test]
    fn output_is_shown_as_plain_text() {
        let text = "\x1b[32mok\x1b[0m a\r\n\x1b]0;title\x07 10%\r 100%\nab\x08c\x1b(B\td\x00\n\n";
        assert_eq!(shown(text, false).text, "ok a\n 100%\nac\td");
        let link = "\x1b]8;;https://example.com\x1b\\here\x1b]8;;\x1b\\";
        assert_eq!(shown(link, false).text, "here");
        // Cut within a sequence.
        assert_eq!(shown("a\x1b[3", false).text, "a");
        assert_eq!(shown("", false), TaskOutput::default());
    }

    #[test]
    fn what_isnt_text_isnt_shown() {
        let raw = String::from_utf8_lossy(&[0u8, 159, 146, 150, 1, 2, 3, 65, 66]).into_owned();
        let o = shown(&raw, false);
        assert!(o.binary && o.text.is_empty());
        // One odd byte in a log doesn't hide it.
        let o = shown(&format!("{}\u{fffd}", "line\n".repeat(9)), false);
        assert!(!o.binary && o.text.starts_with("line"));
    }

    #[test]
    fn a_long_output_is_cut_to_its_last_lines() {
        let text: String = (0..5000).map(|i| format!("line {i}\n")).collect();
        let o = shown(&text, false);
        assert!(o.truncated && o.text.len() <= SHOWN);
        assert!(o.text.starts_with("line ") && o.text.ends_with("line 4999"));
        // One line longer than what is shown.
        let o = shown(&"あ".repeat(SHOWN), false);
        assert!(o.truncated && !o.text.is_empty() && o.text.len() <= SHOWN);
    }

    #[test]
    fn secrets_are_masked_also_where_the_output_was_cut() {
        let token = format!("ghp_{}", "a".repeat(36));
        let o = shown(&format!("TOKEN={token}\nnext"), false);
        assert_eq!(o.text, format!("TOKEN={REDACTED}\nnext"));
        // Coloured halfway.
        let split = format!("{}\x1b[0m{}", &token[..10], &token[10..]);
        assert_eq!(shown(&split, false).text, REDACTED);
        // The rest of one whose start is gone.
        let o = shown(&format!("{}\nnext", &token[8..]), true);
        assert_eq!((o.text.as_str(), o.truncated), ("next", true));
        let key = "bWlk\nZGxl\n-----END RSA PRIVATE KEY-----\nnext";
        assert_eq!(shown(key, true).text, format!("{REDACTED}\nnext"));
        // Not all there yet, or neither its start nor its end.
        let begun = "a\n-----BEGIN RSA PRIVATE KEY-----\nbWlk\n";
        assert_eq!(shown(begun, false).text, format!("a\n{REDACTED}"));
        let body = format!("x\n{0}\n{0}\nnext", "bWlk".repeat(16));
        assert_eq!(shown(&body, true).text, format!("{REDACTED}\nnext"));
        assert_eq!(shown("one long line", true).text, "long line");
        assert_eq!(shown("word", true).text, "");
    }

    #[test]
    fn a_long_list_fits_in_a_record() {
        let task = TaskInfo {
            title: "あ".repeat(4000),
            command: Some("い".repeat(4000)),
            ..TaskInfo::default()
        };
        let tasks = fitted(vec![task.clone(); 400]);
        assert_eq!(tasks[0], task);
        let size = serde_json::to_string(&TasksList { tasks }).unwrap().len();
        assert!(size < 200 * 1024, "{size}");
    }

    #[test]
    fn only_the_end_of_an_output_that_grows_is_kept() {
        let mut t = Tail::default();
        for i in 0..40_000 {
            t.push(&format!("{i} あ\n"));
        }
        assert!(t.raw().cut && t.raw().text.len() <= 2 * READ);
        assert!(t.raw().text.ends_with("39999 あ\n"));
    }

    #[test]
    fn a_subagent_is_shown_by_what_it_did_and_said_last() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent-a1.jsonl");
        let mut lines = vec![json!({"type": "user", "message": {"content": "look around"}})];
        for i in 0..12 {
            lines.push(json!({"type": "assistant", "message": {"content": [
                {"type": "tool_use", "name": "Read", "input": {"file_path": format!("/r/{i}.rs")}}]}}));
        }
        lines.push(json!({"type": "assistant", "message": {"content": [
            {"type": "thinking", "thinking": "hm"}, {"type": "text", "text": "Found it.\n"}]}}));
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(&path, format!("{text}{{\"type\": \"assi")).unwrap();
        let page = agent_text(&read_end(&path).unwrap(), &Redactor::new(&[]).unwrap());
        assert!(page.starts_with("Read /r/2.rs\nRead /r/3.rs"), "{page}");
        assert!(page.ends_with("Read /r/11.rs\n\nFound it."), "{page}");
        assert_eq!(read_end(&dir.path().join("none")), None);
    }
}
