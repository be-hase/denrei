//! The subagents of a Claude Code conversation, from the files Claude Code keeps of them
//! (`<session>/subagents/agent-<id>.jsonl`, and `.meta.json` beside it): those a process at the
//! Mac runs, which tells the daemon nothing, and those that ended anywhere
//! (docs/spec/02-agent-adapters.md#subagents-at-the-mac).

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use denrei_proto::TaskInfo;
use serde_json::Value;

use crate::redact::Redactor;
use crate::util::{open_regular, truncate_chars};

/// The most a `.meta.json` is read of, and the start and end of a transcript.
const META: u64 = 64 * 1024;
const EDGE: u64 = 256 * 1024;
/// The most of a transcript read at one look for the tools it called; the rest at the next.
const COUNTED: u64 = 32 * 1024 * 1024;
/// The longest title, type and tool name.
pub(super) const TEXT: usize = 200;

/// What a conversation runs in the background, by where its files are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// The subagents' files.
    pub dir: PathBuf,
    /// The conversation's transcript.
    pub log: PathBuf,
    /// When the process at the Mac that has the conversation started (ms since the Unix epoch),
    /// if one has.
    pub since: Option<i64>,
}

impl Place {
    /// Those that run, oldest first, then the latest `most` that ended, the latest first.
    pub fn all(&self, most: usize, redactor: &Redactor) -> Vec<TaskInfo> {
        let mut found = self.files();
        found.sort_by_key(|(_, changed)| std::cmp::Reverse(*changed));
        let (mut running, mut ended) = (Vec::new(), Vec::new());
        found.retain(|(id, _)| fit(id, redactor));
        for (id, changed) in found {
            // One not written to since the process started doesn't run in it.
            let may_run = self.since.is_some_and(|since| changed >= since);
            if !may_run && ended.len() >= most {
                break;
            }
            match self.read(&id, changed, redactor) {
                Some(t) if t.state == "running" => running.push(t),
                Some(t) if ended.len() < most => ended.push(t),
                _ => {}
            }
        }
        // What a process at the Mac runs besides them.
        for c in self.commands(redactor) {
            if c.state == "running" {
                running.push(c);
            } else {
                ended.push(c);
            }
        }
        ended.sort_by_key(|t| std::cmp::Reverse(t.ended_at));
        ended.truncate(most);
        running.sort_by_key(|t| t.started_at);
        running.extend(ended);
        running
    }

    /// The commands the process at the Mac that has the conversation runs in the background, and
    /// ran.
    fn commands(&self, redactor: &Redactor) -> Vec<TaskInfo> {
        super::commands::all(&self.log, self.since, redactor)
    }

    /// Those that run.
    pub fn running(&self, redactor: &Redactor) -> Vec<TaskInfo> {
        let mut all = self.all(0, redactor);
        all.retain(|t| t.state == "running");
        all
    }

    /// Subagent `id`, if it has files.
    pub fn one(&self, id: &str, redactor: &Redactor) -> Option<TaskInfo> {
        let changed = changed(&self.log(id)).filter(|_| fit(id, redactor))?;
        self.read(id, changed, redactor)
    }

    fn log(&self, id: &str) -> PathBuf {
        self.dir.join(format!("agent-{id}.jsonl"))
    }

    /// The ids, each with when its transcript was last written to.
    fn files(&self) -> Vec<(String, i64)> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let named = |name: &str| {
            let id = name.strip_prefix("agent-")?.strip_suffix(".jsonl")?;
            Some(id.to_owned())
        };
        entries
            .filter_map(|e| {
                let e = e.ok()?;
                Some((named(e.file_name().to_str()?)?, changed(&e.path())?))
            })
            .collect()
    }

    fn read(&self, id: &str, changed: i64, redactor: &Redactor) -> Option<TaskInfo> {
        let path = self.log(id);
        let meta = self.dir.join(format!("agent-{id}.meta.json"));
        // Without one it isn't a subagent the user knows of.
        let meta: Value = serde_json::from_slice(&part(&meta, SeekFrom::Start(0), META)?).ok()?;
        let text = |k: &str| {
            let t = meta.get(k).and_then(Value::as_str)?;
            let t = truncate_chars(redactor.text(t).trim(), TEXT);
            (!t.is_empty()).then_some(t)
        };
        // Written as it ends, and taken away as it goes on with more.
        let finished = meta.get("finished").and_then(Value::as_bool) == Some(true);
        let state = if finished {
            "done"
        } else {
            match last(&path) {
                Last::Interrupted => "stopped",
                Last::Other if self.since.is_some_and(|since| changed >= since) => "running",
                Last::Other => "ended",
            }
        };
        let runs = state == "running";
        let work = if runs {
            Some(calls(&path))
        } else {
            forget(&path);
            None
        };
        let started_at = part(&path, SeekFrom::Start(0), EDGE).and_then(|head| {
            let first = head.split(|b| *b == b'\n').next()?;
            crate::task_log::time_of(&serde_json::from_slice(first).ok()?)
        });
        Some(TaskInfo {
            id: id.to_owned(),
            kind: "subagent".into(),
            state: state.into(),
            title: text("description").unwrap_or_default(),
            agent_type: text("agentType"),
            started_at,
            ended_at: (!runs).then_some(changed),
            by: runs.then(|| "mac".into()),
            calls: work.as_ref().map(|(n, _)| *n),
            tool: work
                .and_then(|(_, tool)| tool)
                .map(|t| truncate_chars(&redactor.text(&t), TEXT)),
            ..TaskInfo::default()
        })
    }
}

/// Whether `id`, from Claude Code's files, may name a task to devices.
pub(super) fn fit(id: &str, redactor: &Redactor) -> bool {
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    !id.is_empty() && id.len() <= 64 && id.chars().all(plain) && redactor.text(id) == id
}

/// When the file at `path` was last written to (ms since the Unix epoch).
fn changed(path: &Path) -> Option<i64> {
    let at = std::fs::metadata(path).ok()?.modified().ok()?;
    let since = at.duration_since(std::time::UNIX_EPOCH).ok()?;
    i64::try_from(since.as_millis()).ok()
}

/// At most `most` bytes of the file at `path`, from `from`.
fn part(path: &Path, from: SeekFrom, most: u64) -> Option<Vec<u8>> {
    let mut f = open_regular(path.to_str()?)?;
    f.seek(from).ok()?;
    let mut buf = Vec::new();
    f.take(most).read_to_end(&mut buf).ok()?;
    Some(buf)
}

pub(super) fn part_from(path: &Path, from: u64, most: u64) -> Option<Vec<u8>> {
    part(path, SeekFrom::Start(from), most)
}

/// What a transcript ends with.
enum Last {
    /// The subagent was stopped.
    Interrupted,
    Other,
}

fn last(path: &Path) -> Last {
    let read = || {
        let len = std::fs::metadata(path).ok()?.len();
        let end = part(path, SeekFrom::Start(len.saturating_sub(EDGE)), EDGE)?;
        // The last thing said to it or by it: other records may follow.
        end.split(|b| *b == b'\n').rev().find_map(|line| {
            let v: Value = serde_json::from_slice(line).ok()?;
            let kind = v.get("type").and_then(Value::as_str)?;
            matches!(kind, "user" | "assistant").then_some(v)
        })
    };
    let said = |v: &Value| {
        let content = v.pointer("/message/content");
        let text = content.and_then(|c| c.as_str().or_else(|| c.pointer("/0/text")?.as_str()));
        text.is_some_and(|t| t.starts_with("[Request interrupted"))
    };
    match read() {
        Some(v) if said(&v) => Last::Interrupted,
        _ => Last::Other,
    }
}

/// The tools a transcript has called so far.
#[derive(Debug, Default)]
struct Calls {
    /// How far it was read.
    offset: u64,
    count: u32,
    /// Those without a result: id and name.
    open: Vec<(String, String)>,
}

/// What was read of the transcripts of the subagents that run, by path.
static CALLS: std::sync::LazyLock<Mutex<HashMap<PathBuf, Calls>>> =
    std::sync::LazyLock::new(Default::default);
/// How many of them are kept.
const CALLS_KEPT: usize = 256;

fn forget(path: &Path) {
    let mut all = CALLS.lock().unwrap_or_else(|e| e.into_inner());
    all.remove(path);
}

/// How many tools the subagent whose transcript is `path` has called, and the one it waits for.
fn calls(path: &Path) -> (u32, Option<String>) {
    let mut all = CALLS.lock().unwrap_or_else(|e| e.into_inner());
    if all.len() >= CALLS_KEPT && !all.contains_key(path) {
        all.clear();
    }
    let c = all.entry(path.to_owned()).or_default();
    let len = std::fs::metadata(path).map_or(0, |m| m.len());
    if len < c.offset {
        *c = Calls::default();
    }
    if len > c.offset
        && let Some(buf) = part(path, SeekFrom::Start(c.offset), COUNTED)
    {
        c.read(&buf);
    }
    (c.count, c.open.last().map(|(_, name)| name.clone()))
}

impl Calls {
    fn read(&mut self, buf: &[u8]) {
        // The last line may only be partly there.
        let whole = buf.iter().rposition(|b| *b == b'\n').map_or(0, |n| n + 1);
        // One record longer than what is read at once: past it.
        let whole = if whole == 0 && buf.len() as u64 == COUNTED {
            buf.len()
        } else {
            whole
        };
        self.offset += whole as u64;
        for line in buf[..whole].split(|b| *b == b'\n') {
            let Ok(v) = serde_json::from_slice::<Value>(line) else {
                continue;
            };
            let blocks = v.pointer("/message/content").and_then(Value::as_array);
            let blocks = blocks.filter(|_| crate::transcript::said(&v));
            for b in blocks.into_iter().flatten() {
                let s = |k: &str| b.get(k).and_then(Value::as_str).unwrap_or_default();
                match s("type") {
                    "tool_use" => {
                        self.count = self.count.saturating_add(1);
                        if self.open.len() == 16 {
                            self.open.remove(0);
                        }
                        self.open.push((s("id").to_owned(), s("name").to_owned()));
                    }
                    "tool_result" => self.open.retain(|(id, _)| id != s("tool_use_id")),
                    _ => {}
                }
            }
        }
    }
}

/// `tasks`, as the daemon knows them, with what the files say of others: the one list
/// `tasks.list` answers with. A subagent known as ended runs again if its file says so.
pub fn joined(tasks: Vec<TaskInfo>, files: Vec<TaskInfo>, most: usize) -> Vec<TaskInfo> {
    let runs = |t: &TaskInfo| t.state == "running";
    let (mut running, mut rest): (Vec<_>, Vec<_>) = tasks.into_iter().partition(runs);
    for f in files {
        if running.iter().any(|t| t.id == f.id) {
            continue;
        }
        let known = rest.iter().position(|t| t.id == f.id);
        match (runs(&f), known) {
            (true, known) => {
                if let Some(n) = known {
                    rest.remove(n);
                }
                running.push(f);
            }
            (false, None) => rest.push(f),
            (false, Some(_)) => {}
        }
    }
    let (scheduled, mut ended): (Vec<_>, Vec<_>) =
        rest.into_iter().partition(|t| t.state == "scheduled");
    ended.sort_by_key(|t| std::cmp::Reverse(t.ended_at));
    ended.truncate(most);
    running.sort_by_key(|t| t.started_at.unwrap_or(i64::MAX));
    running.extend(scheduled);
    running.extend(ended);
    running
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn redactor() -> Redactor {
        Redactor::new(&[]).unwrap()
    }

    /// Subagent `id` as Claude Code keeps it, last written to `ago` ms ago.
    fn agent(dir: &Path, id: &str, finished: bool, last: Value, ago: u64) {
        let mut meta = json!({"agentType": "Explore", "description": format!("Look {id}")});
        if finished {
            meta["finished"] = json!(true);
        }
        std::fs::write(dir.join(format!("agent-{id}.meta.json")), meta.to_string()).unwrap();
        let first = json!({"type": "user", "timestamp": "2026-12-24T01:02:03.000Z",
            "message": {"content": "go"}});
        let call = |n: u32| {
            json!({"type": "assistant", "message": {"content": [
                {"type": "tool_use", "id": format!("t{n}"), "name": format!("Tool{n}"), "input": {}}]}})
        };
        let result = json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]}});
        let after = json!({"type": "api-request-blob", "message": {"content": [
            {"type": "tool_use", "id": "t2", "name": "Tool2", "input": {}}]}});
        let lines = [first, call(1), result, call(2), last, after];
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        let path = dir.join(format!("agent-{id}.jsonl"));
        std::fs::write(&path, text).unwrap();
        let at = std::time::SystemTime::now() - std::time::Duration::from_millis(ago);
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(at).unwrap();
    }

    fn states(all: &[TaskInfo]) -> Vec<(&str, &str)> {
        all.iter()
            .map(|t| (t.id.as_str(), t.state.as_str()))
            .collect()
    }

    #[test]
    fn what_a_subagents_files_say() {
        let dir = tempfile::tempdir().unwrap();
        let said =
            json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "hm"}]}});
        let stopped = json!({"type": "user", "message": {"content": [
            {"type": "text", "text": "[Request interrupted by user for tool use]"}]}});
        agent(dir.path(), "a1", false, said.clone(), 0);
        agent(dir.path(), "a2", true, said.clone(), 1_000);
        agent(dir.path(), "a3", false, stopped, 2_000);
        // Of a process before.
        agent(dir.path(), "a4", false, said, 90_000);
        std::fs::write(dir.path().join("agent-a5.jsonl"), "").unwrap();
        std::fs::write(dir.path().join("agent-..x.jsonl"), "").unwrap();
        let mut place = Place {
            dir: dir.path().to_owned(),
            log: dir.path().join("none.jsonl"),
            since: Some(crate::util::now_ms() - 60_000),
        };
        let all = place.all(50, &redactor());
        assert_eq!(
            states(&all),
            [
                ("a1", "running"),
                ("a2", "done"),
                ("a3", "stopped"),
                ("a4", "ended")
            ]
        );
        let a1 = &all[0];
        assert_eq!(
            (a1.title.as_str(), a1.agent_type.as_deref()),
            ("Look a1", Some("Explore"))
        );
        assert_eq!((a1.calls, a1.tool.as_deref()), (Some(2), Some("Tool2")));
        assert_eq!(a1.started_at, Some(1_798_074_123_000));
        assert!(!a1.can_stop && a1.ended_at.is_none() && all[1].ended_at.is_some());
        assert_eq!(states(&place.running(&redactor())), [("a1", "running")]);
        assert_eq!(
            states(&place.all(1, &redactor())),
            [("a1", "running"), ("a2", "done")]
        );
        assert_eq!(place.one("a5", &redactor()), None);
        // Closed at the Mac: nothing runs.
        place.since = None;
        assert_eq!(place.one("a1", &redactor()).unwrap().state, "ended");
    }

    #[test]
    fn calls_are_counted_on_as_a_transcript_grows() {
        let mut c = Calls::default();
        let call = json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "t1", "name": "Bash"}]}});
        let text = format!("{call}\n{{\"mess");
        c.read(text.as_bytes());
        assert_eq!(
            (c.count, c.offset, c.open.len()),
            (1, text.len() as u64 - 6, 1)
        );
        let done = json!({"type": "assistant", "message": {"content": [{"type": "tool_result", "tool_use_id": "t1"}]}});
        c.read(format!("{done}\n").as_bytes());
        assert_eq!((c.count, c.open.len()), (1, 0));
    }

    #[test]
    fn what_the_daemon_knows_goes_before_what_the_files_say() {
        let task = |id: &str, state: &str, at: i64| TaskInfo {
            id: id.into(),
            state: state.into(),
            ended_at: Some(at),
            title: "daemon".into(),
            ..TaskInfo::default()
        };
        let file = |id: &str, state: &str, at: i64| TaskInfo {
            title: "file".into(),
            ..task(id, state, at)
        };
        let all = joined(
            vec![
                task("live", "running", 0),
                task("w", "scheduled", 0),
                task("old", "failed", 5),
                task("again", "done", 4),
            ],
            vec![
                file("again", "running", 0),
                file("live", "ended", 9),
                file("old", "ended", 5),
                file("mac", "done", 7),
            ],
            50,
        );
        let got: Vec<_> = all
            .iter()
            .map(|t| (t.id.as_str(), t.title.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("live", "daemon"),
                ("again", "file"),
                ("w", "daemon"),
                ("mac", "file"),
                ("old", "daemon")
            ]
        );
    }
}
