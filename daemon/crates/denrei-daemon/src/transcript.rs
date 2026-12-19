//! Best-effort reading of agent transcripts for assistant text written between tool calls.
//!
//! The formats are not stable contracts (docs/open-questions.md Q5): anything that doesn't
//! parse is skipped, and the final reply still comes from the `Stop` hook.

use std::io::{Read, Seek, SeekFrom};

use serde_json::Value;

const TAIL_WINDOW: u64 = 2 * 1024 * 1024;

/// An offset past any file: the next read starts from the file's end (see
/// [`read_new_assistant_texts`]). Kept within `i64` for the store.
pub const FROM_THE_END: u64 = i64::MAX as u64;

/// A transcript read the engine wants for a hook, done outside its lock
/// (docs/spec/02-agent-adapters.md).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Want {
    /// Assistant text appended after `offset`.
    New { path: String, offset: u64 },
    /// What `denrei on` shows, and where mirroring starts.
    Start { path: String },
}

/// The result of a [`Want`], for `HookCall::transcript`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reading {
    /// The complete lines after `offset`: where each ends, and its assistant texts.
    New {
        path: String,
        offset: u64,
        lines: Vec<(u64, Vec<String>)>,
        end: u64,
    },
    Start {
        path: String,
        prompt: Option<String>,
        reply: Option<String>,
        len: u64,
    },
}

impl Want {
    /// Blocking file I/O: call it off the engine lock.
    pub fn read(self) -> Reading {
        match self {
            Want::New { path, offset } => {
                let (lines, end) = match read_records(&path, offset, None) {
                    Records::Read(records, _) => {
                        let end = records.last().map_or(offset, |r| r.end);
                        (records.into_iter().map(|r| (r.end, r.texts)).collect(), end)
                    }
                    Records::Rewritten(len) => (Vec::new(), len),
                    Records::Gone | Records::Unchanged => (Vec::new(), offset),
                };
                Reading::New {
                    path,
                    offset,
                    lines,
                    end,
                }
            }
            Want::Start { path } => {
                let len = len(&path);
                let (prompt, reply) = last_exchange(&path);
                Reading::Start {
                    path,
                    prompt,
                    reply,
                    len,
                }
            }
        }
    }
}

/// Current length of the file, used as the starting offset when a session connects.
pub fn len(path: &str) -> u64 {
    crate::util::open_regular(path)
        .and_then(|f| f.metadata().ok())
        .map_or(0, |m| m.len())
}

/// Reads complete lines appended after `offset`. Returns the assistant texts found and the
/// new offset (just after the last complete line).
pub fn read_new_assistant_texts(path: &str, offset: u64) -> (Vec<String>, u64) {
    match read_records(path, offset, None) {
        Records::Read(records, _) => {
            let end = records.last().map_or(offset, |r| r.end);
            (records.into_iter().flat_map(|r| r.texts).collect(), end)
        }
        Records::Rewritten(len) => (Vec::new(), len),
        Records::Gone | Records::Unchanged => (Vec::new(), offset),
    }
}

/// One complete line of a transcript, as the readers see it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Record {
    /// The offset just after the line.
    end: u64,
    /// Its assistant texts (never thinking or reasoning).
    texts: Vec<String>,
    /// The agent's own output (a message, a tool call, thinking): the turn went on to it.
    model: bool,
    /// Its last content block is text: it may be the turn's final reply.
    ends_in_text: bool,
}

enum Records {
    /// Not there, or not a regular file.
    Gone,
    /// Its length is `offset`, or the file and length the caller already knows.
    Unchanged,
    /// Shorter than `offset` (rewritten, as compaction does): its length.
    Rewritten(u64),
    /// The complete lines after `offset`, and the file as read.
    Read(Vec<Record>, Option<Known>),
}

/// The complete lines after `offset` (at most 16 MiB): a last line still being written waits
/// for its newline. `known`: a file and length already read, which read as unchanged.
fn read_records(path: &str, offset: u64, known: Option<Known>) -> Records {
    let Some(mut f) = crate::util::open_regular(path) else {
        return Records::Gone;
    };
    let Ok(meta) = f.metadata() else {
        return Records::Gone;
    };
    if meta.len() < offset {
        // Rewritten (compaction): start over from the end.
        return Records::Rewritten(meta.len());
    }
    if known == Some(Known::of(&meta)) {
        return Records::Unchanged;
    }
    if meta.len() == offset {
        // With a file read before that has since lost what followed `offset`, what it had
        // there is gone.
        return match known {
            Some(_) => Records::Rewritten(offset),
            None => Records::Unchanged,
        };
    }
    if f.seek(SeekFrom::Start(offset)).is_err() {
        return Records::Read(Vec::new(), None);
    }
    let mut buf = Vec::new();
    if f.take(16 * 1024 * 1024).read_to_end(&mut buf).is_err() {
        return Records::Read(Vec::new(), None);
    }
    let mut records = Vec::new();
    let mut start = 0;
    while let Some(nl) = buf[start..].iter().position(|b| *b == b'\n') {
        let line = &buf[start..start + nl];
        start += nl + 1;
        let end = offset + start as u64;
        let record = serde_json::from_slice::<Value>(line)
            .ok()
            .map(|v| Record {
                end,
                texts: assistant_texts(&v),
                model: is_model_output(&v),
                ends_in_text: ends_in_text(&v),
            })
            .unwrap_or(Record {
                end,
                texts: Vec::new(),
                model: false,
                ends_in_text: false,
            });
        records.push(record);
    }
    // Held text is known by the file and the length up to the last complete line read.
    let end = records.last().map_or(offset, |r| r.end);
    let file = (end == meta.len()).then(|| Known::of(&meta));
    Records::Read(records, file)
}

/// A file and its length, as a read found them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Known {
    dev: u64,
    ino: u64,
    len: u64,
}

impl Known {
    fn of(meta: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Known {
            dev: meta.dev(),
            ino: meta.ino(),
            len: meta.len(),
        }
    }
}

/// A read of the transcript of a turn that runs, made every so often between its hooks
/// (docs/spec/02-agent-adapters.md, "Transcript tail").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailWant {
    pub path: String,
    pub offset: u64,
    /// The file and length the last read found, when text at its end was held back: it
    /// reads as unchanged while it is still the same file of that length.
    pub known: Option<Known>,
    /// The turn the read is for (generation, rc epoch): a read that comes back in another
    /// is dropped.
    pub turn: (i64, i64),
}

/// What a [`TailWant`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tail {
    pub path: String,
    pub offset: u64,
    pub turn: (i64, i64),
    pub found: TailFound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TailFound {
    /// Not there, or not a regular file.
    Gone,
    /// Nothing new since `offset` (or since the length known).
    Unchanged,
    /// Shorter than the offset: mirroring goes on from its end, `len`.
    Rewritten(u64),
    /// New complete lines. `texts`, up to `settled`, are followed by more of the turn: text
    /// between tool calls. `held`, up to `end`, is the text the transcript ends with, which
    /// may be the final reply. `file`: the file and its length as read.
    New {
        texts: Vec<String>,
        settled: u64,
        held: Vec<String>,
        end: u64,
        file: Option<Known>,
    },
}

impl TailWant {
    /// Blocking file I/O: call it off the engine lock.
    pub fn read(self) -> Tail {
        let found = match read_records(&self.path, self.offset, self.known) {
            Records::Gone => TailFound::Gone,
            Records::Unchanged => TailFound::Unchanged,
            Records::Rewritten(len) => TailFound::Rewritten(len),
            Records::Read(records, file) => split_tail(self.offset, records, file),
        };
        Tail {
            path: self.path,
            offset: self.offset,
            turn: self.turn,
            found,
        }
    }
}

/// Splits new lines where the text the transcript ends with starts: the agent's last output,
/// when it ends in text, may be the final reply, which comes from `Stop`.
fn split_tail(offset: u64, records: Vec<Record>, file: Option<Known>) -> TailFound {
    let end = records.last().map_or(offset, |r| r.end);
    let last_model = records.iter().rposition(|r| r.model);
    let hold_from =
        last_model.filter(|i| records[*i].ends_in_text && !records[*i].texts.is_empty());
    let (settled, held) = match hold_from {
        Some(i) => records.split_at(i),
        None => (records.as_slice(), &[][..]),
    };
    let settled_end = match hold_from {
        Some(0) => offset,
        Some(i) => records[i - 1].end,
        None => end,
    };
    TailFound::New {
        texts: settled.iter().flat_map(|r| r.texts.clone()).collect(),
        settled: settled_end,
        held: held.iter().flat_map(|r| r.texts.clone()).collect(),
        end,
        file,
    }
}

/// The last user prompt and the last assistant reply, for the "connected" event.
pub fn last_exchange(path: &str) -> (Option<String>, Option<String>) {
    let Some(mut f) = crate::util::open_regular(path) else {
        return (None, None);
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(TAIL_WINDOW);
    if f.seek(SeekFrom::Start(start)).is_err() {
        return (None, None);
    }
    let mut buf = Vec::new();
    if f.read_to_end(&mut buf).is_err() {
        return (None, None);
    }
    let (mut prompt, mut reply) = (None, None);
    for line in String::from_utf8_lossy(&buf).lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let Some(t) = user_text(&v) {
            prompt = Some(t);
        }
        if let Some(t) = assistant_texts(&v).pop() {
            reply = Some(t);
        }
    }
    (prompt, reply)
}

fn content_of(v: &Value) -> Option<&Value> {
    v.get("message").and_then(|m| m.get("content"))
}

/// Claude: `{"type":"assistant","message":{"content":[{"type":"text","text":...}]}}`.
/// Codex rollout: `{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":...}]}}`.
fn assistant_texts(v: &Value) -> Vec<String> {
    let blocks = if v.get("type").and_then(Value::as_str) == Some("assistant") {
        content_of(v)
    } else if v.get("type").and_then(Value::as_str) == Some("response_item")
        && v.pointer("/payload/role").and_then(Value::as_str) == Some("assistant")
    {
        v.pointer("/payload/content")
    } else {
        None
    };
    let Some(Value::Array(blocks)) = blocks else {
        return Vec::new();
    };
    blocks
        .iter()
        .filter(|b| {
            matches!(
                b.get("type").and_then(Value::as_str),
                Some("text" | "output_text")
            )
        })
        .filter_map(|b| b.get("text").and_then(Value::as_str))
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The agent's own output: Claude's `assistant` records (text, tool calls, thinking), and
/// Codex's messages, reasoning and tool calls. Tool results, the user's input and Codex's
/// `event_msg` records aren't.
fn is_model_output(v: &Value) -> bool {
    match v.get("type").and_then(Value::as_str) {
        Some("assistant") => true,
        Some("response_item") => match v.pointer("/payload/type").and_then(Value::as_str) {
            Some("message") => {
                v.pointer("/payload/role").and_then(Value::as_str) == Some("assistant")
            }
            Some(
                "reasoning" | "function_call" | "custom_tool_call" | "local_shell_call"
                | "web_search_call",
            ) => true,
            _ => false,
        },
        _ => false,
    }
}

/// Whether the last content block of the agent's output is text.
fn ends_in_text(v: &Value) -> bool {
    let blocks = match v.get("type").and_then(Value::as_str) {
        Some("assistant") => content_of(v),
        Some("response_item") => v.pointer("/payload/content"),
        _ => None,
    };
    let Some(Value::Array(blocks)) = blocks else {
        return false;
    };
    blocks.last().is_some_and(|b| {
        matches!(
            b.get("type").and_then(Value::as_str),
            Some("text" | "output_text")
        )
    })
}

fn user_text(v: &Value) -> Option<String> {
    let text = match v.get("type").and_then(Value::as_str) {
        Some("user") => match content_of(v)? {
            Value::String(s) => Some(s.clone()),
            Value::Array(blocks) => blocks
                .iter()
                .find(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                .and_then(|b| b.get("text").and_then(Value::as_str))
                .map(str::to_owned),
            _ => None,
        },
        Some("response_item")
            if v.pointer("/payload/role").and_then(Value::as_str) == Some("user") =>
        {
            v.pointer("/payload/content")?
                .as_array()?
                .iter()
                .find_map(|b| b.get("text").and_then(Value::as_str))
                .map(str::to_owned)
        }
        _ => None,
    }?;
    let t = text.trim();
    // Skip tool results, command wrappers and environment context.
    (!t.is_empty() && !t.starts_with('<')).then(|| t.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn reads_only_new_complete_lines() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.jsonl");
        let path = p.to_str().unwrap();
        let mut f = std::fs::File::create(&p).unwrap();
        writeln!(f, r#"{{"type":"user","message":{{"content":"fix it"}}}}"#).unwrap();
        let start = len(path);
        writeln!(f, r#"{{"type":"assistant","message":{{"content":[{{"type":"text","text":"Looking."}},{{"type":"tool_use"}}]}}}}"#).unwrap();
        write!(f, r#"{{"type":"assistant","#).unwrap();
        let (texts, off) = read_new_assistant_texts(path, start);
        assert_eq!(texts, vec!["Looking."]);
        let (again, _) = read_new_assistant_texts(path, off);
        assert!(again.is_empty());
        let (p_, r) = last_exchange(path);
        assert_eq!(p_.as_deref(), Some("fix it"));
        assert_eq!(r.as_deref(), Some("Looking."));
    }
}
