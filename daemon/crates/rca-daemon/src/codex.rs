//! What the Codex adapter reads from Codex itself (docs/spec/02-agent-adapters.md#codex).
//!
//! Codex's `permission_mode` reflects only the approval policy, so whether a session runs
//! without a sandbox is read from the latest `turn_context` in its rollout file. The format
//! is not a stable contract: anything that doesn't parse leaves the check passing, and the
//! caller logs `codex.sandbox_unknown`.

use std::io::{Read, Seek, SeekFrom};
use std::time::SystemTime;

use serde_json::Value;

/// How much of the end of the rollout is searched for the latest `turn_context`.
const TAIL: u64 = 8 * 1024 * 1024;

/// The sandbox of a Codex session, as its latest turn recorded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sandbox {
    Safe,
    /// No sandbox: why, in words for a notice.
    Unsafe(String),
    /// The rollout couldn't be read, or holds no `turn_context` that parses.
    Unknown,
}

/// What identifies a version of the rollout, so an unchanged file isn't read again: its
/// path, device and inode, size and modification time.
pub type Stamp = (String, u64, u64, u64, Option<SystemTime>);

/// The rollout's current stamp, if it exists.
pub fn stamp(path: &str) -> Option<Stamp> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path).ok()?;
    Some((
        path.to_owned(),
        m.dev(),
        m.ino(),
        m.len(),
        m.modified().ok(),
    ))
}

/// Reads the latest `turn_context` from the last 8 MiB of the rollout at `path`.
pub fn sandbox(path: &str) -> Sandbox {
    let Ok(mut f) = std::fs::File::open(path) else {
        return Sandbox::Unknown;
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if f.seek(SeekFrom::Start(len.saturating_sub(TAIL))).is_err() {
        return Sandbox::Unknown;
    }
    let mut buf = Vec::new();
    if f.take(TAIL).read_to_end(&mut buf).is_err() {
        return Sandbox::Unknown;
    }
    let text = String::from_utf8_lossy(&buf);
    text.lines()
        .rev()
        // A cheap filter before parsing: most lines are other items.
        .filter(|l| l.contains("\"turn_context\""))
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v.get("type").and_then(Value::as_str) == Some("turn_context"))
        .and_then(|v| v.get("payload").map(of_turn_context))
        .unwrap_or(Sandbox::Unknown)
}

/// The rules of docs/spec/02-agent-adapters.md: `danger-full-access`, a disabled
/// permission profile, or unrestricted file-system access count as no sandbox.
pub fn of_turn_context(tc: &Value) -> Sandbox {
    let s = |p: &str| tc.pointer(p).and_then(Value::as_str);
    let policy = s("/sandbox_policy/type");
    let profile = s("/permission_profile/type");
    let file_system = s("/file_system_sandbox_policy/kind");
    // Each sign of no sandbox counts on its own; only a record with none of the fields is
    // unknown.
    if policy == Some("danger-full-access") {
        return Sandbox::Unsafe("runs without a sandbox (danger-full-access)".into());
    }
    if profile == Some("disabled") {
        return Sandbox::Unsafe("runs with its permission profile disabled".into());
    }
    if s("/permission_profile/file_system/type") == Some("unrestricted")
        || s("/file_system_sandbox_policy/kind") == Some("unrestricted")
    {
        return Sandbox::Unsafe("has unrestricted file-system access".into());
    }
    if policy.is_none() && profile.is_none() && file_system.is_none() {
        return Sandbox::Unknown;
    }
    Sandbox::Safe
}

/// rca's skill as the desktop app sends it: the whole prompt is a Markdown link to the
/// skill's `SKILL.md`, an absolute local path inside an `rca` plugin under a `plugins`
/// directory, such as
/// `[$rca:on](/…/plugins/cache/rca/rca/0.1.0/skills/on/SKILL.md)`. Returns `rca:<name>`.
pub fn skill_link(prompt: &str) -> Option<String> {
    let rest = prompt.trim().strip_prefix('[')?;
    let (label, rest) = rest.split_once("](")?;
    let target = rest.strip_suffix(')')?;
    if target.contains(')')
        || !target.starts_with('/')
        || target.starts_with("//")
        || target.split('/').any(|p| p == ".." || p == ".")
    {
        return None;
    }
    let mut parts = target.rsplit('/');
    let (file, name, skills) = (parts.next()?, parts.next()?, parts.next()?);
    let above: Vec<&str> = parts.collect();
    // `…/plugins/…/rca/…`: an rca plugin below a plugins directory.
    let in_rca = above
        .iter()
        .position(|p| *p == "rca")
        .is_some_and(|i| above[i + 1..].contains(&"plugins"));
    if file != "SKILL.md" || skills != "skills" || !in_rca {
        return None;
    }
    // A label naming another skill is not this one.
    let label = label.trim().trim_start_matches('$');
    if label.contains(':') && label != format!("rca:{name}") {
        return None;
    }
    Some(format!("rca:{name}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;

    /// The `turn_context` of a `workspace-write` turn, as Codex 0.177.4 records it (paths
    /// replaced).
    fn workspace_write() -> Value {
        json!({
            "turn_id": "01a27876-ce8e-7e90-9f2d-c0beee775766",
            "cwd": "/Users/u/work",
            "approval_policy": "on-request",
            "approvals_reviewer": "user",
            "permission_profile": {"type": "managed", "file_system": {"type": "restricted", "entries": [
                {"path": {"type": "special", "value": {"kind": "root"}}, "access": "read"},
                {"path": {"type": "path", "path": "/Users/u/work"}, "access": "write"}
            ]}, "network": "restricted"},
            "sandbox_policy": {"type": "workspace-write", "network_access": false,
                "exclude_tmpdir_env_var": false, "exclude_slash_tmp": false},
            "file_system_sandbox_policy": {"kind": "restricted", "entries": []}
        })
    }

    #[test]
    fn the_rules_for_no_sandbox() {
        assert_eq!(of_turn_context(&workspace_write()), Sandbox::Safe);
        let mut danger = workspace_write();
        danger["sandbox_policy"] = json!({"type": "danger-full-access"});
        assert!(matches!(of_turn_context(&danger), Sandbox::Unsafe(_)));
        let mut disabled = workspace_write();
        disabled["permission_profile"] = json!({"type": "disabled"});
        assert!(matches!(of_turn_context(&disabled), Sandbox::Unsafe(_)));
        let mut open = workspace_write();
        open["permission_profile"]["file_system"] = json!({"type": "unrestricted"});
        assert!(matches!(of_turn_context(&open), Sandbox::Unsafe(_)));
        let mut open = workspace_write();
        open["file_system_sandbox_policy"] = json!({"kind": "unrestricted"});
        assert!(matches!(of_turn_context(&open), Sandbox::Unsafe(_)));
        let mut read_only = workspace_write();
        read_only["sandbox_policy"] = json!({"type": "read-only"});
        assert_eq!(of_turn_context(&read_only), Sandbox::Safe);
        assert_eq!(of_turn_context(&json!({"cwd": "/w"})), Sandbox::Unknown);
        // A sign of no sandbox counts even when the other fields are missing.
        assert!(matches!(
            of_turn_context(&json!({"file_system_sandbox_policy": {"kind": "unrestricted"}})),
            Sandbox::Unsafe(_)
        ));
    }

    #[test]
    fn the_latest_turn_context_counts() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("rollout.jsonl");
        let path = p.to_str().unwrap();
        assert_eq!(sandbox(path), Sandbox::Unknown, "no file");
        let mut f = std::fs::File::create(&p).unwrap();
        writeln!(f, r#"{{"type":"session_meta","payload":{{"id":"x"}}}}"#).unwrap();
        assert_eq!(sandbox(path), Sandbox::Unknown, "no turn_context yet");
        let tc = json!({"type": "turn_context", "payload": workspace_write()});
        writeln!(f, "{tc}").unwrap();
        writeln!(
            f,
            r#"{{"type":"response_item","payload":{{"type":"message"}}}}"#
        )
        .unwrap();
        assert_eq!(sandbox(path), Sandbox::Safe);
        let mut danger = workspace_write();
        danger["sandbox_policy"] = json!({"type": "danger-full-access"});
        writeln!(f, "{}", json!({"type": "turn_context", "payload": danger})).unwrap();
        assert!(matches!(sandbox(path), Sandbox::Unsafe(_)));
        writeln!(f, "{tc}").unwrap();
        // A line cut short at the end doesn't hide the complete one before it.
        write!(f, r#"{{"type":"turn_context","payload":{{"sandbox_po"#).unwrap();
        assert_eq!(sandbox(path), Sandbox::Safe);
    }

    #[test]
    fn the_desktop_apps_skill_links() {
        assert_eq!(
            skill_link("[$rca:on](/Users/u/.codex/plugins/cache/rca/rca/0.1.0/skills/on/SKILL.md)"),
            Some("rca:on".into())
        );
        assert_eq!(
            skill_link("[on](/Users/u/.codex/plugins/cache/rca/rca/0.1.0/skills/off/SKILL.md) "),
            Some("rca:off".into())
        );
        assert_eq!(
            skill_link(
                "[status](/Users/u/.codex/plugins/cache/other/other/1/skills/status/SKILL.md)"
            ),
            None
        );
        // Only a link to the skill's file, and nothing else.
        assert_eq!(skill_link("[$rca:status](x)"), None);
        assert_eq!(skill_link("see [docs](https://example.com)"), None);
        assert_eq!(
            skill_link("[Review this skill](https://example.com/rca/skills/on/SKILL.md)"),
            None
        );
        assert_eq!(skill_link("[on](/Users/u/rca/skills/on/SKILL.md)"), None);
        assert_eq!(
            skill_link("[on](//example.org/plugins/rca/skills/on/SKILL.md)"),
            None
        );
        assert_eq!(
            skill_link("[on](/w/plugins/rca/../other/skills/on/SKILL.md)"),
            None
        );
        assert_eq!(
            skill_link(
                "[$rca:on](/Users/u/.codex/plugins/cache/rca/rca/0.1.0/skills/on/SKILL.md) and more"
            ),
            None
        );
        assert_eq!(
            skill_link(
                "[$rca:off](/Users/u/.codex/plugins/cache/rca/rca/0.1.0/skills/on/SKILL.md)"
            ),
            None
        );
    }
}
