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
    New {
        path: String,
        offset: u64,
        texts: Vec<String>,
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
                let (texts, end) = read_new_assistant_texts(&path, offset);
                Reading::New {
                    path,
                    offset,
                    texts,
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
    let Some(mut f) = crate::util::open_regular(path) else {
        return (Vec::new(), offset);
    };
    let Ok(meta) = f.metadata() else {
        return (Vec::new(), offset);
    };
    if meta.len() < offset {
        // Rewritten (compaction): start over from the end.
        return (Vec::new(), meta.len());
    }
    if f.seek(SeekFrom::Start(offset)).is_err() {
        return (Vec::new(), offset);
    }
    let mut buf = Vec::new();
    if f.take(16 * 1024 * 1024).read_to_end(&mut buf).is_err() {
        return (Vec::new(), offset);
    }
    let Some(last_nl) = buf.iter().rposition(|b| *b == b'\n') else {
        return (Vec::new(), offset);
    };
    let complete = &buf[..=last_nl];
    let texts = String::from_utf8_lossy(complete)
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .flat_map(|v| assistant_texts(&v))
        .collect();
    (texts, offset + complete.len() as u64)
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
