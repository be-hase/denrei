//! Diffs and one-line summaries for tool calls (docs/spec/02-agent-adapters.md#mirroring).

use serde_json::Value;
use similar::TextDiff;

use crate::util::{tail, truncate_chars};

const MAX_DIFF_BYTES: usize = 256 * 1024;

/// Largest file read to compute a diff.
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// Reads a regular file of bounded size. Anything else (a FIFO, a device, a huge file)
/// is not read, so mirroring can never block on it. The file is opened without blocking
/// and checked through the open handle, so it can't be swapped between check and read.
fn read_regular(path: &str) -> Option<String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return None;
    }
    let mut buf = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > MAX_FILE_BYTES {
        return None;
    }
    String::from_utf8(buf).ok()
}

/// A unified diff for file-editing tools, computed before the edit is applied. Both sides
/// are masked before diffing, so no hunk can show part of a secret.
pub fn tool_diff(tool: &str, input: &Value, mask: &dyn Fn(&str) -> String) -> Option<String> {
    if !matches!(tool, "Write" | "Edit" | "MultiEdit") {
        return None;
    }
    let path = input.get("file_path").and_then(Value::as_str)?;
    let current = read_regular(path);
    // A file there that wasn't read (too large, not text): what the edit changes in it
    // can't be shown.
    if current.is_none() && std::fs::symlink_metadata(path).is_ok() {
        return Some(format!("{path}: changes a file {TOO_LARGE}"));
    }
    let (old, new) = match tool {
        "Write" => {
            let content = input.get("content").and_then(Value::as_str)?;
            (current.clone().unwrap_or_default(), content.to_owned())
        }
        "Edit" => {
            let edit = Edit::from(input)?;
            match &current {
                Some(text) => (text.clone(), edit.apply(text)?),
                None => (edit.old.clone(), edit.new.clone()),
            }
        }
        "MultiEdit" => {
            let edits: Vec<Edit> = input
                .get("edits")?
                .as_array()?
                .iter()
                .filter_map(Edit::from)
                .collect();
            let text = current.as_ref()?;
            let mut out = text.clone();
            for e in &edits {
                out = e.apply(&out)?;
            }
            (text.clone(), out)
        }
        _ => return None,
    };
    let (masked_old, masked_new) = (mask(&old), mask(&new));
    // A change within masked text would not show (wholly, or beside a visible one on the
    // same line): say the diff isn't available.
    if touches_masked(&old, &new, mask)
        || changed_lines(&old, &new) != changed_lines(&masked_old, &masked_new)
    {
        return Some(unavailable(path));
    }
    Some(unified(path, &masked_old, &masked_new))
}

/// Whether a line the change removes or adds holds text the masker hides, masked as part
/// of the whole text (a pattern can span lines). Lines are split as the diff splits them.
fn touches_masked(old: &str, new: &str, mask: &dyn Fn(&str) -> String) -> bool {
    let (masked_old, masked_new) = (mask(old), mask(new));
    let raw = TextDiff::from_lines(old, new);
    let masked = TextDiff::from_lines(&masked_old, &masked_new);
    if raw.old_len() != masked.old_len() || raw.new_len() != masked.new_len() {
        return true;
    }
    raw.iter_all_changes().any(|c| match c.tag() {
        similar::ChangeTag::Delete => c
            .old_index()
            .is_none_or(|i| raw.old_slice(i) != masked.old_slice(i)),
        similar::ChangeTag::Insert => c
            .new_index()
            .is_none_or(|i| raw.new_slice(i) != masked.new_slice(i)),
        similar::ChangeTag::Equal => false,
    })
}

/// How many lines a change adds and removes.
fn changed_lines(old: &str, new: &str) -> (usize, usize) {
    let (mut add, mut del) = (0, 0);
    for op in TextDiff::from_lines(old, new).ops() {
        match op {
            similar::DiffOp::Insert { new_len, .. } => add += new_len,
            similar::DiffOp::Delete { old_len, .. } => del += old_len,
            similar::DiffOp::Replace {
                old_len, new_len, ..
            } => {
                add += new_len;
                del += old_len;
            }
            similar::DiffOp::Equal { .. } => {}
        }
    }
    (add, del)
}

/// A unified diff of two texts, or a size summary when it is too large to show.
pub fn unified(path: &str, old: &str, new: &str) -> String {
    let diff = TextDiff::from_lines(old, new);
    let text = diff
        .unified_diff()
        .context_radius(3)
        .header(&format!("a/{path}"), &format!("b/{path}"))
        .to_string();
    if text.len() <= MAX_DIFF_BYTES {
        return text;
    }
    let (mut add, mut del) = (0, 0);
    for change in diff.iter_all_changes() {
        match change.tag() {
            similar::ChangeTag::Insert => add += 1,
            similar::ChangeTag::Delete => del += 1,
            similar::ChangeTag::Equal => {}
        }
    }
    format!("{path}: +{add} -{del} {TOO_LARGE}")
}

const TOO_LARGE: &str = "(diff too large to show)";
const UNAVAILABLE: &str = "(diff not available)";

/// What stands for the diff of an edit to `path` that couldn't be computed.
pub fn unavailable(path: &str) -> String {
    format!("{path}: {UNAVAILABLE}")
}

/// Whether a diff only stands for one not shown (too large, or not available). Ends with
/// the marker; a diff that merely ends so is counted too, which only withholds Allow.
pub fn is_summary(diff: &str) -> bool {
    let d = diff.trim_end();
    d.ends_with(TOO_LARGE) || d.ends_with(UNAVAILABLE)
}

struct Edit {
    old: String,
    new: String,
    all: bool,
}

impl Edit {
    fn from(v: &Value) -> Option<Self> {
        Some(Self {
            old: v.get("old_string")?.as_str()?.to_owned(),
            new: v.get("new_string")?.as_str()?.to_owned(),
            all: v
                .get("replace_all")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }

    fn apply(&self, text: &str) -> Option<String> {
        if self.old.is_empty() || !text.contains(&self.old) {
            return None;
        }
        // Not computed when the result would be far larger than any file read.
        if self.all && self.new.len() > self.old.len() {
            let grows = text.matches(self.old.as_str()).count() * (self.new.len() - self.old.len());
            if text.len() + grows > 2 * MAX_FILE_BYTES as usize {
                return None;
            }
        }
        Some(if self.all {
            text.replace(&self.old, &self.new)
        } else {
            text.replacen(&self.old, &self.new, 1)
        })
    }
}

/// One line describing a tool call, for lists and notifications.
pub fn tool_summary(tool: &str, input: &Value) -> String {
    let s = |k: &str| input.get(k).and_then(Value::as_str);
    let line = match tool {
        "Bash" => match s("description") {
            Some(d) => format!("Bash: {d}"),
            None => format!(
                "Bash: {}",
                s("command").unwrap_or("").lines().next().unwrap_or("")
            ),
        },
        "Read" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => {
            format!(
                "{tool} {}",
                s("file_path").or(s("notebook_path")).unwrap_or("")
            )
        }
        "Glob" | "Grep" => format!("{tool} {}", s("pattern").unwrap_or("")),
        "WebFetch" => format!("WebFetch {}", s("url").unwrap_or("")),
        "WebSearch" => format!("WebSearch {}", s("query").unwrap_or("")),
        "Task" | "Agent" => format!("{tool}: {}", s("description").unwrap_or("")),
        _ => tool.to_owned(),
    };
    truncate_chars(&line, 200)
}

/// A short excerpt of a tool's result.
pub fn tool_excerpt(tool: &str, response: &Value) -> Option<String> {
    match (tool, response) {
        // Codex reports a command's output as plain text.
        ("Bash", Value::String(s)) if !s.is_empty() => Some(tail(s, 40, 8 * 1024)),
        ("Bash", _) => {
            let out = response.get("stdout").and_then(Value::as_str).unwrap_or("");
            let err = response.get("stderr").and_then(Value::as_str).unwrap_or("");
            let both = match (out.is_empty(), err.is_empty()) {
                (true, true) => return None,
                (false, true) => out.to_owned(),
                (true, false) => err.to_owned(),
                (false, false) => format!("{out}\n{err}"),
            };
            Some(tail(&both, 40, 8 * 1024))
        }
        (_, Value::String(s)) if !s.is_empty() => Some(tail(s, 10, 2 * 1024)),
        _ => None,
    }
}

/// Whether a tool result reports success. Codex's `apply_patch` result starts with its exit
/// code (`Exit code: N`); other text counts as success, as command output may say anything.
pub fn tool_ok(tool: &str, response: &Value) -> bool {
    if let Value::String(s) = response {
        if tool != "apply_patch" {
            return true;
        }
        return s
            .strip_prefix("Exit code: ")
            .and_then(|r| r.split_whitespace().next())
            .and_then(|c| c.parse::<i64>().ok())
            .is_none_or(|c| c == 0);
    }
    !(response
        .get("is_error")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || response
            .get("interrupted")
            .and_then(Value::as_bool)
            .unwrap_or(false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_write_over_a_file_too_large_to_read_shows_only_that() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.txt");
        std::fs::write(&path, "x".repeat(MAX_FILE_BYTES as usize + 1)).unwrap();
        let input = json!({"file_path": path.to_str().unwrap(), "content": "short"});
        let d = tool_diff("Write", &input, &|s: &str| s.to_owned()).unwrap();
        assert!(is_summary(&d), "{d}");
        let input = json!({"file_path": path.to_str().unwrap(), "old_string": "x", "new_string": "y", "replace_all": true});
        let d = tool_diff("Edit", &input, &|s: &str| s.to_owned()).unwrap();
        assert!(is_summary(&d), "{d}");
        // A new file is shown whole.
        let input =
            json!({"file_path": dir.path().join("new.txt").to_str().unwrap(), "content": "short"});
        let d = tool_diff("Write", &input, &|s: &str| s.to_owned()).unwrap();
        assert!(!is_summary(&d) && d.contains("+short"), "{d}");
        // Whatever the path holds.
        assert!(is_summary(&format!("/w/a\nb: x {TOO_LARGE}")));
        assert!(is_summary(&unavailable("/w/a\nb")));
    }

    #[test]
    fn a_replace_all_that_would_grow_past_any_file_read_isnt_computed() {
        let edit = Edit {
            old: "a".into(),
            new: "b".repeat(1000),
            all: true,
        };
        assert!(edit.apply(&"a".repeat(1 << 20)).is_none());
        assert_eq!(edit.apply("xa").unwrap().len(), 1001);
    }

    #[test]
    fn a_change_only_within_masked_text_is_not_shown_as_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.env");
        std::fs::write(&path, "KEY=secret1\nother\n").unwrap();
        let mask = |s: &str| s.replace("secret1", "****").replace("secret2", "****");
        let input = json!({"file_path": path.to_str().unwrap(), "old_string": "secret1", "new_string": "secret2"});
        let d = tool_diff("Edit", &input, &mask).unwrap();
        assert!(is_summary(&d), "{d}");
        // Nor one beside a visible change on the same line.
        let input = json!({"file_path": path.to_str().unwrap(), "old_string": "KEY=secret1", "new_string": "KEY2=secret2"});
        let d = tool_diff("Edit", &input, &mask).unwrap();
        assert!(is_summary(&d), "{d}");
        // Nor one whose masked text spans lines.
        let pem = dir.path().join("b.txt");
        std::fs::write(&pem, "BEGIN\nabc\nmode=dev\n").unwrap();
        let ml = |s: &str| {
            s.replace("BEGIN\nabc", "BEGIN\n***")
                .replace("BEGIN\nxyz", "BEGIN\n***")
        };
        let input = json!({"file_path": pem.to_str().unwrap(), "old_string": "abc\nmode=dev", "new_string": "xyz\nmode=prod"});
        let d = tool_diff("Edit", &input, &ml).unwrap();
        assert!(is_summary(&d), "{d}");
        // Lines ending in a bare CR are split the same way.
        let cr = dir.path().join("c.txt");
        std::fs::write(&cr, "header\rKEY=secret1 mode=dev\nfooter\n").unwrap();
        let input = json!({"file_path": cr.to_str().unwrap(), "old_string": "KEY=secret1 mode=dev", "new_string": "KEY=secret2 mode=prod"});
        let d = tool_diff("Edit", &input, &mask).unwrap();
        assert!(is_summary(&d), "{d}");
        std::fs::write(&cr, "header\rKEY=secret1 mode=dev").unwrap();
        let d = tool_diff("Edit", &input, &mask).unwrap();
        assert!(is_summary(&d), "{d}");
        // A visible change is shown.
        let input = json!({"file_path": path.to_str().unwrap(), "old_string": "other", "new_string": "more"});
        let d = tool_diff("Edit", &input, &mask).unwrap();
        assert!(d.contains("+more"), "{d}");
    }

    #[test]
    fn codex_text_results() {
        let patch = json!(
            "Exit code: 0\nWall time: 0.1 seconds\nOutput:\nSuccess. Updated the following files:\nA hello.txt\n"
        );
        assert!(tool_ok("apply_patch", &patch));
        assert!(!tool_ok(
            "apply_patch",
            &json!("Exit code: 1\nWall time: 0 seconds\nOutput:\n")
        ));
        assert!(tool_ok("Bash", &json!("HTTP/2 200 \r\n")));
        assert!(tool_ok("Bash", &json!("Exit code: 1\n")));
        assert_eq!(
            tool_excerpt("Bash", &json!("line\n")).as_deref(),
            Some("line")
        );
        assert_eq!(tool_excerpt("Bash", &json!("")), None);
        assert!(
            tool_excerpt("apply_patch", &patch)
                .unwrap()
                .contains("A hello.txt")
        );
    }

    #[test]
    fn edit_diff_uses_file_content() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "one\ntwo\nthree\n").unwrap();
        let input =
            json!({"file_path": path.to_str().unwrap(), "old_string": "two", "new_string": "TWO"});
        let diff = tool_diff("Edit", &input, &|t: &str| t.to_owned()).unwrap();
        assert!(diff.contains("-two\n+TWO\n"), "{diff}");
        assert!(diff.contains(" one\n"), "{diff}");
    }

    #[test]
    fn write_diff_for_new_file() {
        let diff = tool_diff(
            "Write",
            &json!({"file_path": "/nonexistent/x", "content": "hi\n"}),
            &|t: &str| t.to_owned(),
        )
        .unwrap();
        assert!(diff.contains("+hi"), "{diff}");
    }

    #[test]
    fn diff_is_masked_and_reads_only_for_edits() {
        let r = crate::redact::Redactor::new(&[]).unwrap();
        let mask = |t: &str| r.text(t);
        let key =
            "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\nBBBB\n-----END OPENSSH PRIVATE KEY-----\n";
        let diff = tool_diff(
            "Write",
            &json!({"file_path": "/nonexistent/k", "content": key}),
            &mask,
        )
        .unwrap();
        assert!(!diff.contains("AAAA"), "{diff}");
        assert!(tool_diff("Read", &json!({"file_path": "/dev/zero"}), &mask).is_none());
    }

    #[test]
    fn never_blocks_on_a_fifo() {
        let dir = std::env::temp_dir().join(format!("rca-diff-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fifo = dir.join("pipe");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let mask = |t: &str| t.to_owned();
        let input = json!({"file_path": fifo, "old_string": "a", "new_string": "b"});
        // Without a writer, a blocking open would hang here. The FIFO is treated as unreadable:
        // what the edit changes there isn't shown.
        let d = tool_diff("Edit", &input, &mask).unwrap();
        assert!(is_summary(&d), "{d}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn summaries() {
        assert_eq!(
            tool_summary("Bash", &json!({"command": "ls -la\nmore"})),
            "Bash: ls -la"
        );
        assert_eq!(
            tool_summary("Bash", &json!({"command": "x", "description": "List"})),
            "Bash: List"
        );
        assert_eq!(
            tool_summary("Edit", &json!({"file_path": "/a/b.rs"})),
            "Edit /a/b.rs"
        );
        assert_eq!(
            tool_excerpt("Bash", &json!({"stdout": "a\nb", "stderr": ""})).as_deref(),
            Some("a\nb")
        );
        assert!(tool_ok("Bash", &json!({"interrupted": false})));
    }
}
