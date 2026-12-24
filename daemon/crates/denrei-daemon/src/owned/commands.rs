//! The commands and monitors a Claude Code process at the Mac runs in the background, which it
//! tells the daemon nothing of: from its conversation's transcript, and the files it has their
//! output written to (docs/spec/02-agent-adapters.md#tasks-at-the-mac).

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use denrei_proto::TaskInfo;
use serde_json::Value;

use super::agents::{TEXT, part_from};
use crate::redact::Redactor;
use crate::tasks::{READ, Raw};
use crate::util::truncate_chars;

/// How many ended commands are remembered, and calls whose result is still to come.
const ENDED: usize = 50;
const CALLS: usize = 64;
/// The longest command line shown, in characters.
const COMMAND: usize = 4000;

/// What was read of a transcript.
#[derive(Debug, Default)]
struct Read {
    /// The process it was read for (`since`), and how far.
    since: i64,
    offset: u64,
    /// When it was seen to be gone (ms since the Unix epoch): what the transcript has after
    /// that is another process's.
    gone: Option<i64>,
    /// What each call without a result would run, by its id: command line and description.
    calls: HashMap<String, (String, String)>,
    /// The commands, as they were called: not masked, nor cut.
    commands: BTreeMap<String, Command>,
}

#[derive(Debug, Clone)]
struct Command {
    line: String,
    title: String,
    started_at: Option<i64>,
    /// How it ended, and when.
    ended: Option<(&'static str, Option<i64>, i64)>,
    output: Option<PathBuf>,
}

/// By the transcript's path.
static KNOWN: std::sync::LazyLock<Mutex<HashMap<PathBuf, Read>>> =
    std::sync::LazyLock::new(Default::default);

/// The commands of the process at the Mac that has the conversation of transcript `log`, and
/// started at `since`: those that run, oldest first, then those that ended. Without `since` it
/// is gone, and what is known of its commands has ended with it.
pub fn all(log: &Path, since: Option<i64>, redactor: &Redactor) -> Vec<TaskInfo> {
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    let Some(read) = read_on(&mut known, log, since) else {
        return Vec::new();
    };
    let mut tasks: Vec<TaskInfo> = read
        .commands
        .iter()
        .filter(|(id, _)| super::agents::fit(id, redactor))
        .map(|(id, c)| c.shown(id, read.gone, redactor))
        .collect();
    tasks.sort_by_key(|t| (t.state != "running", t.started_at));
    tasks
}

/// What there is of transcript `log` by now.
fn read_on<'a>(
    known: &'a mut HashMap<PathBuf, Read>,
    log: &Path,
    since: Option<i64>,
) -> Option<&'a mut Read> {
    if !known.contains_key(log) {
        since?;
        if known.len() >= 64 {
            known.clear();
        }
    }
    let read = known.entry(log.to_owned()).or_default();
    if since.is_some() || read.gone.is_none() {
        read.on(log, since.unwrap_or(read.since));
    }
    read.gone = match since {
        Some(_) => None,
        None => read.gone.or_else(|| Some(crate::util::now_ms())),
    };
    Some(read)
}

/// The end of what command `id` of transcript `log` wrote, and its state. `None`: there is no
/// such command; `Some` of `None`: its output can't be read.
pub fn output(log: &Path, since: Option<i64>, id: &str) -> Option<(Option<Raw>, &'static str)> {
    let command = {
        let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
        let read = read_on(&mut known, log, since)?;
        read.commands.get(id)?.clone()
    };
    let read = || {
        // Where it leads, and only what Claude Code writes the output of this conversation's
        // tasks to: `…/<project>/<conversation>/tasks/<id>.output`.
        let path = std::fs::canonicalize(command.output.as_deref()?).ok()?;
        let project = log.parent()?.file_name()?;
        let its = Path::new(project)
            .join(log.file_stem()?)
            .join("tasks")
            .join(format!("{id}.output"));
        if !path.ends_with(its) {
            return None;
        }
        let path = &path;
        let len = std::fs::metadata(path).ok()?.len();
        let from = len.saturating_sub(READ as u64);
        let text = part_from(path, from, READ as u64)?;
        let text = String::from_utf8_lossy(&text);
        Some(Raw {
            text: super::tasks::without_note(&text).to_owned(),
            cut: from > 0,
        })
    };
    let state = command.state(since.is_some());
    Some((read(), state))
}

impl Command {
    /// `open`: its process has the conversation still.
    fn state(&self, open: bool) -> &'static str {
        match self.ended {
            Some((state, _, _)) => state,
            None if open => "running",
            None => "ended",
        }
    }

    fn shown(&self, id: &str, gone: Option<i64>, redactor: &Redactor) -> TaskInfo {
        let line = redactor.text(&self.line);
        let first = line.lines().next().unwrap_or_default();
        let title = match self.title.is_empty() {
            true => truncate_chars(first, TEXT),
            false => truncate_chars(&redactor.text(&self.title), TEXT),
        };
        TaskInfo {
            id: id.to_owned(),
            kind: "shell".into(),
            state: self.state(gone.is_none()).into(),
            by: Some("mac".into()),
            command: Some(truncate_chars(&line, COMMAND)).filter(|l| !l.is_empty() && *l != title),
            title,
            started_at: self.started_at,
            ended_at: self.ended.map(|(_, _, at)| at).or(gone),
            exit: self.ended.and_then(|(_, exit, _)| exit),
            ..TaskInfo::default()
        }
    }
}

impl Read {
    /// Reads what `log` has more by now: the first time from its start, a line at a time, of
    /// which few are looked into.
    fn on(&mut self, log: &Path, since: i64) {
        let len = std::fs::metadata(log).map_or(0, |m| m.len());
        if self.since != since || len < self.offset {
            *self = Read {
                since,
                ..Read::default()
            };
        }
        let file = log.to_str().and_then(crate::util::open_regular);
        let Some(mut file) = file.filter(|_| len > self.offset) else {
            return;
        };
        if file.seek(SeekFrom::Start(self.offset)).is_err() {
            return;
        }
        let mut lines = std::io::BufReader::with_capacity(1 << 18, file);
        let mut line = Vec::new();
        // The last line may only be partly there.
        while matches!(lines.read_until(b'\n', &mut line), Ok(n) if n > 0) && line.ends_with(b"\n")
        {
            self.offset += line.len() as u64;
            if TELLING.is_match(&line)
                && let Ok(v) = serde_json::from_slice::<Value>(&line)
            {
                self.record(&v);
            }
            line.clear();
        }
    }

    fn record(&mut self, v: &Value) {
        let at = crate::task_log::time_of(v);
        // Of a process before: gone with it.
        if at.is_none_or(|at| at < self.since) {
            return;
        }
        let at = at.unwrap_or_default();
        // What a subagent does shows in its own log.
        if v.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            return;
        }
        let content = v.pointer("/message/content");
        let blocks = content.filter(|_| crate::transcript::said(v));
        for b in blocks.and_then(Value::as_array).into_iter().flatten() {
            let s = |k: &str| b.get(k).and_then(Value::as_str).unwrap_or_default();
            if s("type") == "tool_use" {
                let of = |k: &str| {
                    let text = b.pointer(&format!("/input/{k}")).and_then(Value::as_str);
                    text.unwrap_or_default().trim().to_owned()
                };
                let line = of("command");
                if !line.is_empty() && self.calls.len() < CALLS {
                    self.calls
                        .insert(s("id").to_owned(), (line, of("description")));
                }
            } else if s("type") == "tool_result" {
                let call = self.calls.remove(s("tool_use_id"));
                self.result(v.get("toolUseResult"), call, at);
            }
        }
        // A task's end is told in a prompt, or in one that waits beside the turn.
        // (Claude Code says which prompts are its own.)
        let origin = v.pointer("/origin/kind").and_then(Value::as_str);
        let prompt = content.filter(|_| origin == Some("task-notification"));
        for text in [prompt, v.pointer("/attachment/prompt")] {
            if let Some(text) = text.and_then(Value::as_str) {
                self.told(text, at);
            }
        }
    }

    fn result(&mut self, r: Option<&Value>, call: Option<(String, String)>, at: i64) {
        let s = |k: &str| r?.get(k)?.as_str().map(str::to_owned);
        // Stopped by the agent.
        if let Some(id) = s("task_id") {
            return self.over(&id, "stopped", None, at);
        }
        let (Some(id), Some((line, title))) = (s("backgroundTaskId").or(s("taskId")), call) else {
            return;
        };
        let command = Command {
            line,
            title,
            started_at: Some(at),
            ended: None,
            output: s("backgroundOutputPath").map(PathBuf::from),
        };
        self.commands.insert(id, command);
    }

    /// `text` may tell that tasks ended (`<task-notification>`); one of a monitor's lines has
    /// no status.
    fn told(&mut self, text: &str, at: i64) {
        const START: &str = "<task-notification>";
        if !text.trim_start().starts_with(START) {
            return;
        }
        for told in text.split(START).skip(1) {
            let of = |tag: &str| {
                let (_, rest) = told.split_once(&format!("<{tag}>"))?;
                Some(rest.split_once(&format!("</{tag}>"))?.0.trim().to_owned())
            };
            let (Some(id), Some(status)) = (of("task-id"), of("status")) else {
                continue;
            };
            let state = match status.as_str() {
                "completed" => "done",
                "failed" => "failed",
                _ => "stopped",
            };
            let exit = super::tasks::exit_code(&of("summary").unwrap_or_default());
            self.over(&id, state, exit, at);
            if let (Some(c), Some(path)) = (self.commands.get_mut(&id), of("output-file")) {
                c.output.get_or_insert(path.into());
            }
        }
    }

    fn over(&mut self, id: &str, state: &'static str, exit: Option<i64>, at: i64) {
        if let Some(c) = self.commands.get_mut(id) {
            c.ended.get_or_insert((state, exit, at));
        }
        let ended = |c: &Command| c.ended.map(|(_, _, at)| at);
        if self.commands.values().filter_map(ended).count() > ENDED {
            let all = self.commands.iter();
            let oldest = all
                .filter_map(|(id, c)| Some((ended(c)?, id.clone())))
                .min();
            if let Some((_, id)) = oldest {
                self.commands.remove(&id);
            }
        }
    }
}

/// The lines that may say something of a command.
static TELLING: std::sync::LazyLock<regex::bytes::Regex> = std::sync::LazyLock::new(|| {
    regex::bytes::Regex::new(r#""command":|"tool_result"|<task-notification>"#)
        .expect("a fixed pattern")
});

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const AT: &str = "2026-12-24T01:02:03.000Z";

    fn call(id: &str, command: &str, description: &str) -> Value {
        json!({"type": "assistant", "timestamp": AT, "message": {"content": [
            {"type": "tool_use", "id": id, "name": "Bash",
             "input": {"command": command, "description": description}}]}})
    }

    fn result(id: &str, result: Value) -> Value {
        json!({"type": "user", "timestamp": AT, "toolUseResult": result, "message": {"content": [
            {"type": "tool_result", "tool_use_id": id, "content": "x"}]}})
    }

    fn over(id: &str, status: &str, summary: &str) -> Value {
        json!({"type": "attachment", "timestamp": AT, "attachment": {"type": "queued_command",
            "prompt": format!("<task-notification>\n<task-id>{id}</task-id>\n<status>{status}</status>\n<summary>{summary}</summary>\n</task-notification>")}})
    }

    fn write(log: &Path, lines: &[Value]) {
        let mut text = std::fs::read_to_string(log).unwrap_or_default();
        text.extend(lines.iter().map(|l| format!("{l}\n")));
        std::fs::write(log, text).unwrap();
    }

    #[test]
    fn commands_are_known_from_the_transcript_and_their_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let log = root.join("-w-app/conv.jsonl");
        std::fs::create_dir_all(root.join("-w-app")).unwrap();
        let tasks = root.join("tmp/-w-app/conv/tasks");
        std::fs::create_dir_all(&tasks).unwrap();
        let file = |id: &str| tasks.join(format!("{id}.output"));
        let since = 1_798_000_000_000;
        let token = format!("ghp_{}", "a".repeat(36));
        let mut old = call("t0", "old", "");
        old["timestamp"] = json!("2020-01-01T00:00:00Z");
        let mut old_result = result("t0", json!({"backgroundTaskId": "b0"}));
        old_result["timestamp"] = old["timestamp"].clone();
        write(
            &log,
            &[
                old,
                old_result,
                call("t1", "npm run dev", "Serve the site"),
                call("t2", &format!("T={token} make\nmake"), ""),
                call("t3", "ls", "List"),
                result(
                    "t1",
                    json!({"backgroundTaskId": "b1", "backgroundOutputPath": file("b1")}),
                ),
                result(
                    "t2",
                    json!({"backgroundTaskId": "b2", "backgroundOutputPath": "/etc/hosts"}),
                ),
                result("t3", json!({"stdout": "a"})),
            ],
        );
        let redactor = Redactor::new(&[]).unwrap();
        let shown = || all(&log, Some(since), &redactor);
        let first = shown();
        assert_eq!(first.len(), 2, "{first:?}");
        assert_eq!(
            (first[0].id.as_str(), first[0].state.as_str()),
            ("b1", "running")
        );
        assert_eq!(
            (first[0].title.as_str(), first[0].command.as_deref()),
            ("Serve the site", Some("npm run dev"))
        );
        assert!(!format!("{first:?}").contains("ghp_a") && first[1].title.ends_with("make"));
        std::fs::write(file("b1"), "listening").unwrap();
        let (raw, state) = output(&log, Some(since), "b1").unwrap();
        assert_eq!(
            (raw.unwrap().text.as_str(), state),
            ("listening", "running")
        );
        // Not one of the conversation's files.
        assert_eq!(output(&log, Some(since), "b2"), Some((None, "running")));
        assert_eq!(output(&log, Some(since), "b3"), None);

        write(
            &log,
            &[
                over(
                    "b2",
                    "failed",
                    "Background command \"make\" failed with exit code 2",
                ),
                over("b9", "completed", ""),
                json!({"type": "assistant", "timestamp": AT, "message": {"content": [{"type": "text",
                    "text": "<task-notification><task-id>b1</task-id><status>failed</status>"}]}}),
                json!({"type": "user", "timestamp": AT, "message": {"content":
                    "<task-notification>\n<task-id>b1</task-id>\n<event>line</event></task-notification>"}}),
            ],
        );
        let next = shown();
        assert_eq!(
            (next[0].id.as_str(), next[0].state.as_str()),
            ("b1", "running")
        );
        assert_eq!((next[1].state.as_str(), next[1].exit), ("failed", Some(2)));
        write(
            &log,
            &[result(
                "t9",
                json!({"task_id": "b1", "task_type": "local_bash"}),
            )],
        );
        assert!(shown().iter().all(|t| t.state != "running"));
        // Closed at the Mac: what is known stays, and nothing runs.
        write(
            &log,
            &[
                call("t5", "sleep 9", ""),
                call("t6", "sleep 8", ""),
                result("t5", json!({"backgroundTaskId": "b5"})),
                result(
                    "t6",
                    json!({"backgroundTaskId": format!("ghp_{}", "a".repeat(36))}),
                ),
            ],
        );
        let closed = all(&log, None, &redactor);
        assert_eq!(
            closed.len(),
            3,
            "an id with a secret in it is left out: {closed:?}"
        );
        let b5 = closed.iter().find(|t| t.id == "b5").unwrap();
        assert!(b5.state == "ended" && b5.ended_at.is_some(), "{b5:?}");
        // What another process does in the conversation from then on isn't the Mac's.
        write(
            &log,
            &[
                call("t7", "sleep 7", ""),
                result("t7", json!({"backgroundTaskId": "b7"})),
            ],
        );
        assert_eq!(all(&log, None, &redactor).len(), 3);
        // A link out of the conversation's files.
        std::fs::remove_file(file("b1")).unwrap();
        std::fs::write(root.join("b1.output"), "other").unwrap();
        std::os::unix::fs::symlink(root.join("b1.output"), file("b1")).unwrap();
        assert_eq!(output(&log, None, "b1"), Some((None, "stopped")));
        // Another process: none of these.
        assert!(all(&log, Some(1_798_900_000_000), &redactor).is_empty());
    }
}
