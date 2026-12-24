//! What a subagent was told, did and said, as a device looks at it (`task.log`,
//! docs/spec/02-agent-adapters.md#a-subagents-log): a window of it, masked, read each time from
//! where the agent keeps it. Nothing of it is stored here.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use denrei_proto::{LogItem, Text};
use serde_json::{Value, json};

use crate::redact::Redactor;
use crate::util::truncate_chars;

/// The most items in one answer, and about how many bytes: a record takes 256 KiB.
pub const ITEMS: usize = 40;
const BYTES: usize = 96 * 1024;
/// The longest of one text, in characters, and what is left of the strings of a tool's input.
const TEXT: usize = 12_000;
const INPUT: usize = 4_000;
/// The same where a diff says it better, or the input is long all the same.
const INPUT_SHORT: usize = 300;
/// The largest diff shown.
const DIFF: usize = 24 * 1024;
/// How much of a transcript is read first, from where it is looked at back; four times as much
/// each time that has too few items, up to `READ_MOST`.
const READ: u64 = 512 * 1024;
const READ_MOST: u64 = 32 * 1024 * 1024;
/// How far past an earlier page the results of its last calls are looked for.
const RESULTS: u64 = 4 * 1024 * 1024;

/// Which part is asked for.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Page {
    /// The end.
    #[default]
    Last,
    /// The end, as far as it comes after this item.
    After(String),
    /// What comes right before this item.
    Before(String),
}

impl Page {
    pub fn new(after: Option<&str>, before: Option<&str>) -> Self {
        match (after, before) {
            (_, Some(b)) => Page::Before(b.to_owned()),
            (Some(a), None) => Page::After(a.to_owned()),
            (None, None) => Page::Last,
        }
    }
}

/// A part of a log.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Log {
    pub items: Vec<LogItem>,
    pub earlier: bool,
    pub gap: bool,
}

/// Something a subagent was told, did or said, as the agent has it: not masked, nor cut.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub id: String,
    /// ms since the Unix epoch.
    pub at: Option<i64>,
    pub what: What,
}

#[derive(Debug, Clone, PartialEq)]
pub enum What {
    Prompt(String),
    Text(String),
    Tool {
        name: String,
        input: Value,
        /// Whether it went well, and what it gave. `None`: it runs, or nothing tells.
        result: Option<(bool, Value)>,
    },
}

/// The latest of `entries` that fit in one answer. `more`: there are others before them.
/// `runs`: the subagent does, so a tool without a result may still get one.
pub fn fitted(entries: &[Entry], more: bool, runs: bool, redactor: &Redactor) -> Log {
    let mut items = Vec::new();
    let mut size = 0;
    for e in entries.iter().rev() {
        let item = shown(e, runs, redactor);
        size += serde_json::to_string(&item).map_or(0, |j| j.len());
        if !items.is_empty() && (items.len() == ITEMS || size > BYTES) {
            break;
        }
        items.push(item);
    }
    items.reverse();
    Log {
        earlier: more || items.len() < entries.len(),
        items,
        gap: false,
    }
}

/// The part of `all`, the whole log or its end (`more`: something is before it), that `page`
/// asks for.
pub fn page_of(all: &[Entry], more: bool, page: &Page, runs: bool, redactor: &Redactor) -> Log {
    let at = |id: &str| all.iter().position(|e| e.id == id);
    match page {
        Page::Last => fitted(all, more, runs, redactor),
        Page::After(id) => match at(id) {
            Some(n) => {
                let mut log = fitted(&all[n + 1..], false, runs, redactor);
                // What is before `id` the device has: `earlier` says that some of what is after
                // it is left out.
                log.gap = log.earlier;
                log
            }
            None => Log {
                gap: true,
                ..fitted(all, more, runs, redactor)
            },
        },
        Page::Before(id) => match at(id) {
            // As far back as it was looked for.
            Some(0) => Log::default(),
            Some(n) => fitted(&all[..n], more, false, redactor),
            None => Log::default(),
        },
    }
}

/// `e` as a device is shown it. Everything is masked whole, and cut after that.
pub fn shown(e: &Entry, runs: bool, redactor: &Redactor) -> LogItem {
    let item = LogItem {
        id: e.id.clone(),
        at: e.at,
        ..LogItem::default()
    };
    let text = |kind: &str, t: &str| LogItem {
        kind: kind.into(),
        text: Some(truncate_chars(&redactor.text(t.trim()), TEXT)),
        ..item.clone()
    };
    match &e.what {
        What::Prompt(t) => text("prompt", t),
        What::Text(t) => text("text", t),
        What::Tool {
            name,
            input,
            result,
        } => {
            let called = redactor.text(name);
            let mut masked = input.clone();
            redactor.value(&mut masked);
            let (diff, diff_detail) = diff_of(name, input, &masked, redactor);
            let most = if diff.is_some() { INPUT_SHORT } else { INPUT };
            let mut short = shortened(&masked, most, redactor);
            if short.to_string().len() > 4 * INPUT {
                short = shortened(&masked, INPUT_SHORT, redactor);
            }
            // Many fields: what it is made of doesn't matter then.
            if short.to_string().len() > 4 * INPUT {
                short = Value::String(truncate_chars(&short.to_string(), INPUT));
            }
            LogItem {
                kind: "tool".into(),
                summary: Some(crate::diff::tool_summary(&called, &masked)),
                name: Some(truncate_chars(&called, 200)),
                input: Some(short),
                diff,
                diff_detail,
                ok: result.as_ref().map(|(ok, _)| *ok),
                excerpt: result
                    .as_ref()
                    .and_then(|(_, r)| excerpt(name, r, redactor)),
                open: runs && result.is_none(),
                ..item
            }
        }
    }
}

/// `v`, masked, with its strings cut to `most` characters, its lists to 20 entries, and its
/// fields' names masked too.
fn shortened(v: &Value, most: usize, redactor: &Redactor) -> Value {
    match v {
        Value::String(s) => Value::String(truncate_chars(s, most)),
        Value::Array(a) => {
            let some = a.iter().take(20);
            some.map(|v| shortened(v, most, redactor)).collect()
        }
        Value::Object(m) => {
            let short =
                |(k, v): (&String, &Value)| (redactor.text(k), shortened(v, most, redactor));
            Value::Object(m.iter().map(short).collect())
        }
        other => other.clone(),
    }
}

/// What an edit changes, by its input alone: the file is another by now. Codex's patch is its
/// own diff.
fn diff_of(
    tool: &str,
    input: &Value,
    masked: &Value,
    redactor: &Redactor,
) -> (Option<String>, Option<Value>) {
    let diff = if tool == "apply_patch" {
        masked
            .get("command")
            .and_then(Value::as_str)
            .map(str::to_owned)
    } else {
        crate::diff::input_diff(tool, input, &|s| redactor.text(s))
    };
    let Some(diff) = diff else {
        return (None, None);
    };
    let diff = redactor.text(&diff);
    if diff.len() <= DIFF {
        let detail = (tool != "apply_patch")
            .then(|| Text::diff_summary(&diff)?.into_parts().1)
            .flatten();
        return (Some(diff), detail);
    }
    let count = |c: char, header: &str| {
        let lines = diff.lines();
        lines
            .filter(|l| l.starts_with(c) && !l.starts_with(header))
            .count()
    };
    let path = masked.get("file_path").and_then(Value::as_str);
    let path = truncate_chars(path.unwrap_or("apply_patch"), 500);
    let (said, detail) =
        Text::diff_too_large(&path, count('+', "+++ "), count('-', "--- ")).into_parts();
    (Some(said), detail)
}

/// The end of what a tool gave, masked.
pub fn excerpt(tool: &str, response: &Value, redactor: &Redactor) -> Option<String> {
    let mut texts = Vec::new();
    gather(response, &mut texts);
    let text = redactor.text(&texts.join("\n"));
    crate::diff::tool_excerpt(tool, &Value::String(text))
}

/// The texts of a tool's result: a string, content blocks, or an object that has either.
fn gather<'a>(v: &'a Value, out: &mut Vec<&'a str>) {
    match v {
        Value::String(s) if !s.is_empty() => out.push(s),
        Value::Array(blocks) => {
            for b in blocks {
                if let Some(t) = b.get("text").and_then(Value::as_str) {
                    out.push(t);
                }
            }
        }
        Value::Object(m) => {
            for k in ["content", "stdout", "stderr", "message"] {
                if let Some(v) = m.get(k) {
                    gather(v, out);
                }
            }
        }
        _ => {}
    }
}

/// The log of the Claude Code subagent whose transcript is `path`. `None`: it can't be read.
///
/// An item is named by where its record is in the file, which only grows, so nothing has to be
/// remembered between two reads.
pub fn claude(path: &Path, page: &Page, runs: bool, redactor: &Redactor) -> Option<Log> {
    let mut file = match crate::util::open_regular(path.to_str()?) {
        Some(file) => file,
        // It has only just started.
        None if runs && !path.exists() => return Some(Log::default()),
        None => return None,
    };
    let len = file.metadata().ok()?.len();
    let place = |id: &str| {
        let (at, n) = id.split_once('.')?;
        let at = at.parse::<u64>().ok().filter(|at| *at < len)?;
        Some((at, n.parse::<usize>().ok()?))
    };
    let (from, to) = match page {
        Page::Last => (0, len),
        // The record it is in is read too, to find it.
        Page::After(id) => (place(id).map_or(0, |(at, _)| at), len),
        Page::Before(id) => match place(id) {
            Some((at, 0)) => (0, at),
            // Its own record has items before it.
            Some((at, _)) => (0, at + 1),
            None => return Some(Log::default()),
        },
    };
    let end = if to == len {
        len
    } else {
        (to + RESULTS).min(len)
    };
    let mut size = READ;
    loop {
        let start = to.saturating_sub(size).max(from);
        let mut buf = Vec::new();
        file.seek(SeekFrom::Start(start)).ok()?;
        (&mut file).take(end - start).read_to_end(&mut buf).ok()?;
        let mut entries = records(&buf, start, to);
        if start == from || entries.len() > ITEMS || size >= READ_MOST {
            if let Page::Before(id) = page {
                if let Some(n) = entries.iter().position(|e| e.id == *id) {
                    entries.truncate(n);
                }
                return Some(fitted(&entries, start > 0, false, redactor));
            }
            return Some(page_of(&entries, start > 0, page, runs, redactor));
        }
        size *= 4;
    }
}

/// What the records in `buf`, which is at `start` in its file, say, but for those from `to` on:
/// of these only the results count. The first line counts only at the start of a record, and the
/// last only once it is all written.
fn records(buf: &[u8], start: u64, to: u64) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::new();
    let mut calls: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut at = start;
    for line in buf.split_inclusive(|b| *b == b'\n') {
        let place = at;
        at += line.len() as u64;
        if !line.ends_with(b"\n") {
            break;
        }
        // Part of a record, where the window begins in one, is no JSON.
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let content = v.pointer("/message/content").unwrap_or(&Value::Null);
        let kind = v.get("type").and_then(Value::as_str);
        let when = time_of(&v);
        let flag = |k: &str| v.get(k).and_then(Value::as_bool) == Some(true);
        let entry = |n: usize, what: What| Entry {
            id: format!("{place}.{n}"),
            at: when,
            what,
        };
        let blocks = content.as_array().map(Vec::as_slice).unwrap_or_default();
        match kind {
            Some("assistant") if place < to => {
                for (n, b) in blocks.iter().enumerate() {
                    let s = |k: &str| b.get(k).and_then(Value::as_str);
                    match s("type") {
                        Some("text") => {
                            if let Some(t) = s("text").filter(|t| !t.trim().is_empty()) {
                                out.push(entry(n, What::Text(t.to_owned())));
                            }
                        }
                        Some("tool_use") => {
                            let input = b.get("input").cloned().unwrap_or(Value::Null);
                            // Its last report, where Claude Code has it handed back by a tool.
                            if s("name") == Some("SubagentHandback")
                                && let Some(t) = input.get("message").and_then(Value::as_str)
                            {
                                out.push(entry(n, What::Text(t.to_owned())));
                                continue;
                            }
                            calls.insert(s("id").unwrap_or_default().to_owned(), out.len());
                            let name = s("name").unwrap_or("tool").to_owned();
                            let result = None;
                            out.push(entry(
                                n,
                                What::Tool {
                                    name,
                                    input,
                                    result,
                                },
                            ));
                        }
                        _ => {}
                    }
                }
            }
            Some("user") if !flag("isMeta") && !flag("isCompactSummary") => {
                if let Some(t) = content.as_str().filter(|t| place < to && told(t)) {
                    out.push(entry(0, What::Prompt(t.to_owned())));
                }
                for (n, b) in blocks.iter().enumerate() {
                    let s = |k: &str| b.get(k).and_then(Value::as_str);
                    match s("type") {
                        Some("text") => {
                            if let Some(t) = s("text").filter(|t| place < to && told(t)) {
                                out.push(entry(n, What::Prompt(t.to_owned())));
                            }
                        }
                        Some("tool_result") => {
                            let Some(i) = calls.remove(s("tool_use_id").unwrap_or_default()) else {
                                continue;
                            };
                            let failed = b.get("is_error").and_then(Value::as_bool) == Some(true);
                            let given = b.get("content").cloned().unwrap_or(json!(""));
                            if let Some(Entry {
                                what: What::Tool { result, .. },
                                ..
                            }) = out.get_mut(i)
                            {
                                *result = Some((!failed, given));
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// When transcript record `v` was written (ms since the Unix epoch).
pub fn time_of(v: &Value) -> Option<i64> {
    let at = v.get("timestamp").and_then(Value::as_str)?;
    let at = humantime::parse_rfc3339_weak(at).ok()?;
    let since = at.duration_since(std::time::UNIX_EPOCH).ok()?;
    i64::try_from(since.as_millis()).ok()
}

/// Whether `text` was told to the subagent, and isn't something Claude Code put in.
fn told(text: &str) -> bool {
    let text = text.trim_start();
    let own = [
        "<system-reminder>",
        "<task-notification>",
        "<agent-message",
        "[Request interrupted",
    ];
    !text.is_empty() && !own.iter().any(|tag| text.starts_with(tag))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn redactor() -> Redactor {
        Redactor::new(&[]).unwrap()
    }

    fn call(id: &str, name: &str, input: Value) -> Value {
        json!({"type": "assistant", "timestamp": "2026-12-24T01:02:03.456Z", "message": {"content": [
            {"type": "tool_use", "id": id, "name": name, "input": input}]}})
    }

    fn result(id: &str, text: &str, failed: bool) -> Value {
        json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": id, "content": text, "is_error": failed}]}})
    }

    fn said(text: &str) -> Value {
        json!({"type": "assistant", "message": {"content": [{"type": "text", "text": text}]}})
    }

    struct File(tempfile::TempDir);

    impl File {
        fn new(lines: &[Value]) -> Self {
            let f = Self(tempfile::tempdir().unwrap());
            std::fs::write(f.path(), "").unwrap();
            f.add(lines);
            f
        }
        fn path(&self) -> std::path::PathBuf {
            self.0.path().join("agent-a1.jsonl")
        }
        fn add(&self, lines: &[Value]) {
            let mut text = std::fs::read_to_string(self.path()).unwrap();
            text.extend(lines.iter().map(|l| format!("{l}\n")));
            std::fs::write(self.path(), text).unwrap();
        }
        fn read(&self, page: Page) -> Log {
            claude(&self.path(), &page, true, &redactor()).unwrap()
        }
    }

    fn texts(log: &Log) -> Vec<String> {
        let text = |i: &LogItem| i.text.clone().or(i.summary.clone()).unwrap_or_default();
        log.items.iter().map(text).collect()
    }

    #[test]
    fn a_claude_subagents_log_has_what_it_was_told_did_and_said() {
        let f = File::new(&[
            json!({"type": "user", "message": {"content": "Look around"}}),
            json!({"type": "attachment", "attachment": {"type": "date"}}),
            json!({"type": "user", "isMeta": true, "message": {"content": "<system-reminder>x"}}),
            json!({"type": "assistant", "message": {"content": [{"type": "thinking", "thinking": "hm"}]}}),
            said("I'll look."),
            call(
                "t1",
                "Bash",
                json!({"command": "ls", "description": "List files"}),
            ),
            result("t1", "a.rs\nb.rs", false),
            call("t2", "Read", json!({"file_path": "/r/none"})),
            result("t2", "no such file", true),
            call(
                "t3",
                "Edit",
                json!({"file_path": "/r/a", "old_string": "a", "new_string": "b"}),
            ),
        ]);
        let log = f.read(Page::Last);
        assert_eq!(
            texts(&log),
            [
                "Look around",
                "I'll look.",
                "Bash: List files",
                "Read /r/none",
                "Edit /r/a"
            ]
        );
        assert!(!log.earlier && !log.gap);
        let [_, _, bash, read, edit] = &log.items[..] else {
            panic!()
        };
        assert_eq!((bash.ok, bash.open), (Some(true), false));
        assert_eq!(bash.excerpt.as_deref(), Some("a.rs\nb.rs"));
        assert_eq!(bash.at, Some(1_798_074_123_456));
        assert_eq!(read.ok, Some(false));
        assert_eq!((edit.ok, edit.open), (None, true));
        assert!(edit.diff.as_ref().unwrap().contains("-a\n"), "{edit:?}");
        // Over: nothing is still to come.
        let over = claude(&f.path(), &Page::Last, false, &redactor()).unwrap();
        assert!(!over.items[4].open);
        let none = f.0.path().join("none");
        assert_eq!(claude(&none, &Page::Last, false, &redactor()), None);
        // Just started: nothing yet.
        let new = claude(&none, &Page::Last, true, &redactor());
        assert_eq!(new, Some(Log::default()));
    }

    #[test]
    fn a_log_that_grows_is_read_from_where_the_device_has_it() {
        let f = File::new(&[said("one"), call("t1", "Bash", json!({"command": "ls"}))]);
        let first = f.read(Page::Last);
        // Up to before the call, which still ran.
        let after = Page::After(first.items[0].id.clone());
        f.add(&[result("t1", "x", false), said("two")]);
        // The next record is only partly there.
        let half = std::fs::read_to_string(f.path()).unwrap() + "{\"type\": \"assi";
        std::fs::write(f.path(), half).unwrap();
        let next = f.read(after);
        assert_eq!(texts(&next), ["Bash: ls", "two"]);
        assert_eq!(next.items[0].id, first.items[1].id);
        assert_eq!(next.items[0].ok, Some(true));
        assert!(!next.gap && !next.earlier);
        let none = f.read(Page::After(next.items[1].id.clone()));
        assert_eq!(none, Log::default());
        // One the file doesn't have: all is sent.
        let odd = f.read(Page::After("99999.0".into()));
        assert!(odd.gap && odd.items.len() == 3);
    }

    #[test]
    fn a_long_log_comes_in_pages() {
        let lines: Vec<Value> = (0..100).map(|i| said(&format!("n{i}"))).collect();
        let f = File::new(&lines);
        let last = f.read(Page::Last);
        assert_eq!(last.items.len(), ITEMS);
        assert!(last.earlier && texts(&last)[0] == "n60");
        let before = f.read(Page::Before(last.items[0].id.clone()));
        assert_eq!((texts(&before)[0].as_str(), before.earlier), ("n20", true));
        assert_eq!(texts(&before)[39], "n59");
        let first = f.read(Page::Before(before.items[0].id.clone()));
        assert_eq!((first.items.len(), first.earlier), (20, false));
        // More came than fits: what the device has is replaced.
        let far = f.read(Page::After(first.items[0].id.clone()));
        assert!(far.gap && far.earlier && far.items.len() == ITEMS);
    }

    #[test]
    fn a_log_is_read_past_large_records_and_fits_in_one_of_the_channel() {
        let mut lines = vec![said("start")];
        for i in 0..60 {
            lines.push(call(
                &format!("t{i}"),
                "Read",
                json!({"file_path": format!("/r/{i}")}),
            ));
            lines.push(result(&format!("t{i}"), &"x".repeat(50_000), false));
        }
        let f = File::new(&lines);
        let log = f.read(Page::Last);
        assert_eq!(log.items.len(), ITEMS);
        assert!(log.items.iter().all(|i| i.ok == Some(true)));
        // The result of a page's last call comes after the page.
        let before = f.read(Page::Before(log.items[0].id.clone()));
        assert_eq!(before.items.last().unwrap().ok, Some(true));
        assert_eq!(texts(&before)[0], "start");
        // Long texts: fewer of them.
        let long: Vec<Value> = (0..40).map(|_| said(&"あ".repeat(20_000))).collect();
        let log = File::new(&long).read(Page::Last);
        let size = serde_json::to_string(&log.items).unwrap().len();
        assert!(
            !log.items.is_empty() && log.earlier && size < 128 * 1024,
            "{size}"
        );
    }

    #[test]
    fn a_log_is_masked_before_it_is_cut() {
        let token = format!("ghp_{}", "a".repeat(36));
        let long = format!("{}{token}", "x".repeat(TEXT - 10));
        let f = File::new(&[
            said(&long),
            call(
                "t1",
                "Write",
                json!({"file_path": "/r/a", "content": format!("T={token}\n")}),
            ),
            result("t1", &token, false),
            call(
                "t2",
                "Write",
                json!({"file_path": "/r/b", "content": "line\n".repeat(20_000)}),
            ),
        ]);
        let log = f.read(Page::Last);
        let all = serde_json::to_string(&log.items).unwrap();
        assert!(!all.contains("ghp_"), "{all}");
        let large = log.items[2].diff.as_ref().unwrap();
        assert!(
            large.contains("+20000") && log.items[2].diff_detail.is_some(),
            "{large}"
        );
        assert!(all.len() < 40_000, "{}", all.len());
    }

    #[test]
    fn a_report_handed_back_by_a_tool_is_what_it_said() {
        let f = File::new(&[call("t1", "SubagentHandback", json!({"message": "# Done"}))]);
        let log = f.read(Page::Last);
        assert_eq!(
            (log.items[0].kind.as_str(), texts(&log)[0].as_str()),
            ("text", "# Done")
        );
    }

    #[test]
    fn an_earlier_page_is_read_before_a_huge_record() {
        let huge = call(
            "t2",
            "Write",
            json!({"file_path": "/r/a", "content": "x".repeat(6 << 20)}),
        );
        let f = File::new(&[
            said("one"),
            call("t1", "Bash", json!({"command": "ls"})),
            huge,
        ]);
        let last = f.read(Page::Last);
        assert_eq!(last.items.len(), 3);
        let before = f.read(Page::Before(last.items[2].id.clone()));
        assert_eq!(texts(&before), ["one", "Bash: ls"]);
    }

    #[test]
    fn a_tools_name_and_fields_are_masked_and_its_input_is_bounded() {
        let token = format!("ghp_{}", "a".repeat(36));
        let fields: serde_json::Map<String, Value> = (0..1000)
            .map(|i| (format!("k{i}"), json!("v".repeat(300))))
            .collect();
        let f = File::new(&[
            call("t1", &format!("mcp__a__{token}"), json!({"a": 0})),
            // Cut within the secret.
            call("t1", &format!("{}__{token}", "m".repeat(180)), json!({})),
            call(
                "t1",
                "Write",
                json!({"file_path": "p".repeat(140 << 10), "content": "x\n".repeat(20_000)}),
            ),
            call("t2", "mcp__a__b", json!({token.clone(): 1})),
            call("t3", "mcp__a__b", Value::Object(fields)),
        ]);
        let log = f.read(Page::Last);
        let all = serde_json::to_string(&log.items).unwrap();
        assert!(!all.contains("ghp_a"), "{all}");
        assert!(log.items.len() == 5 && all.len() < 60_000, "{}", all.len());
    }
}
