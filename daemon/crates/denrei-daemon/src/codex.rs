//! What the Codex adapter reads from Codex itself (docs/spec/02-agent-adapters.md#codex).
//!
//! Codex's `permission_mode` reflects only the approval policy, and no hook input says
//! whether the session has a sandbox, so that is read from the latest `turn_context` in
//! the session's rollout file. A session whose sandbox can't be verified this way is
//! treated like one without a sandbox.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use serde_json::Value;

/// How much of the end of the rollout is searched for the latest `turn_context`.
const TAIL: u64 = 8 * 1024 * 1024;
/// The rollout is read backwards in pieces of this size.
const CHUNK: u64 = 256 * 1024;

/// The sandbox of a Codex session, as its latest turn recorded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sandbox {
    Safe,
    /// No sandbox: why, in words for a notice.
    Unsafe(String),
    /// It couldn't be verified: why, for the log.
    Unknown(String),
}

/// Reads the latest `turn_context` from the last 8 MiB of the rollout at `path`. Blocking
/// file I/O: call it off the engine lock. The file is opened without blocking and must be a
/// regular file, so a FIFO or a device at that path can't stall the caller.
pub fn sandbox(path: &str) -> Sandbox {
    let unknown = |why: &str| Sandbox::Unknown(why.to_owned());
    let Some(mut f) = crate::util::open_regular(path) else {
        return unknown("the rollout can't be opened as a regular file");
    };
    let Ok(meta) = f.metadata() else {
        return unknown("the rollout can't be read");
    };
    let len = meta.len();
    let floor = len.saturating_sub(TAIL);
    // Read backwards until a complete `turn_context` line turns up. A last line without its
    // newline may still be being written: it is left out.
    let mut end = len;
    let mut last = true;
    let mut carry: Vec<u8> = Vec::new();
    while end > floor {
        let start = end.saturating_sub(CHUNK).max(floor);
        let mut chunk = vec![0; (end - start) as usize];
        if f.seek(SeekFrom::Start(start)).is_err() || f.read_exact(&mut chunk).is_err() {
            return unknown("the rollout can't be read");
        }
        chunk.extend_from_slice(&carry);
        if std::mem::take(&mut last) && chunk.last() != Some(&b'\n') {
            match chunk.iter().rposition(|&b| b == b'\n') {
                Some(i) => chunk.truncate(i + 1),
                None if start == floor => return unknown("the rollout records no turn yet"),
                None => {
                    // All of this piece belongs to the unfinished line.
                    last = true;
                    end = start;
                    continue;
                }
            }
        }
        // The first line may be cut at `start`, unless the file starts there.
        let (complete, rest) = match (start == 0, chunk.iter().position(|&b| b == b'\n')) {
            (true, _) => (&chunk[..], &[][..]),
            (false, Some(i)) => (&chunk[i + 1..], &chunk[..i + 1]),
            (false, None) => (&[][..], &chunk[..]),
        };
        if let Some(found) = latest_turn_context(complete) {
            return found;
        }
        carry = rest.to_vec();
        end = start;
    }
    unknown("the rollout records no turn yet")
}

/// The sandbox of the newest `turn_context` in `text` (complete lines). A newest candidate
/// that doesn't parse, or has no payload, can't be verified: an older one doesn't stand in.
fn latest_turn_context(text: &[u8]) -> Option<Sandbox> {
    for line in String::from_utf8_lossy(text)
        .lines()
        .rev()
        // A cheap filter before parsing: most lines are other items.
        .filter(|l| l.contains("\"turn_context\""))
    {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return Some(Sandbox::Unknown(
                "the latest turn_context can't be parsed".into(),
            ));
        };
        if v.get("type").and_then(Value::as_str) != Some("turn_context") {
            continue;
        }
        return Some(match v.get("payload") {
            Some(tc) => of_turn_context(tc),
            None => Sandbox::Unknown("the latest turn_context has no payload".into()),
        });
    }
    None
}

/// The rules of docs/spec/02-agent-adapters.md: `danger-full-access`, a disabled
/// permission profile, or unrestricted file-system access count as no sandbox.
pub fn of_turn_context(tc: &Value) -> Sandbox {
    // A setting that is there but not in the expected shape can't be verified: it isn't
    // taken as missing.
    let Ok(fields) = fields(tc) else {
        return Sandbox::Unknown(
            "the latest turn's sandbox settings aren't in a known shape".into(),
        );
    };
    let Fields {
        policy,
        profile,
        profile_fs,
        file_system,
    } = fields;
    // Each sign of no sandbox counts on its own; only a record with none of the fields is
    // unknown.
    if policy == Some("danger-full-access") {
        return Sandbox::Unsafe("runs without a sandbox (danger-full-access)".into());
    }
    if profile == Some("disabled") {
        return Sandbox::Unsafe("runs with its permission profile disabled".into());
    }
    if profile_fs == Some("unrestricted") || file_system == Some("unrestricted") {
        return Sandbox::Unsafe("has unrestricted file-system access".into());
    }
    // A restricted file system whose rules let it write from `/` down isn't restricted.
    let restricted = [
        tc.pointer("/permission_profile/file_system"),
        tc.get("file_system_sandbox_policy"),
    ];
    let cwd = tc.get("cwd").and_then(Value::as_str);
    for policy in restricted.into_iter().flatten() {
        match writes_root(policy, cwd) {
            Ok(None) => {}
            Ok(Some(why)) => return Sandbox::Unsafe(why.into()),
            Err(()) => {
                return Sandbox::Unknown(
                    "the latest turn's file-system rules aren't in a known shape".into(),
                );
            }
        }
    }
    if policy.is_none() && profile.is_none() && file_system.is_none() {
        return Sandbox::Unknown("the latest turn records no sandbox settings".into());
    }
    // Only settings known to keep a sandbox count as one; anything else (an external
    // sandbox Codex can't vouch for, a value from a newer Codex) can't be verified.
    let known = [
        (
            "sandbox_policy",
            policy.is_none_or(|p| matches!(p, "workspace-write" | "read-only")),
        ),
        (
            "permission_profile",
            profile.is_none_or(|p| p == "managed" && profile_fs == Some("restricted")),
        ),
        (
            "file_system_sandbox_policy",
            file_system.is_none_or(|k| k == "restricted"),
        ),
    ];
    if let Some((field, _)) = known.iter().find(|(_, ok)| !ok) {
        return Sandbox::Unknown(format!("the latest turn's {field} isn't one denrei knows"));
    }
    Sandbox::Safe
}

/// Why a file-system policy's `entries` (if any) let Codex write anywhere: a writable
/// entry for `/` (the special `root`, or a path that is `/` once normalized, or the
/// working directory when that is `/`), or a writable entry denrei can't classify. `Err` for
/// entries not in a known shape.
fn writes_root(policy: &Value, cwd: Option<&str>) -> Result<Option<&'static str>, ()> {
    let Some(entries) = policy.get("entries") else {
        return Ok(None);
    };
    let entries = entries.as_array().ok_or(())?;
    for e in entries {
        let path = e.get("path").ok_or(())?;
        let access = e.get("access").and_then(Value::as_str).ok_or(())?;
        // Any access but reading (or none) counts as writing.
        if matches!(access, "read" | "none" | "deny") {
            continue;
        }
        let kind = path.get("type").and_then(Value::as_str);
        let is_root = |p: Option<&str>| p.and_then(normalized).is_some_and(|p| p == "/");
        let why = match (kind, path.pointer("/value/kind").and_then(Value::as_str)) {
            (Some("special"), Some("root")) => Some("can write anywhere on the disk"),
            (Some("special"), Some("current_working_directory")) if is_root(cwd) => {
                Some("can write anywhere on the disk")
            }
            (Some("special"), Some("current_working_directory" | "project_roots"))
            | (Some("special"), Some("tmpdir" | "slash_tmp")) => None,
            (Some("path"), _) => match path.get("path").and_then(Value::as_str).map(normalized) {
                Some(Some(p)) if p == "/" => Some("can write anywhere on the disk"),
                Some(Some(_)) => None,
                // Not an absolute path.
                _ => Some("has a writable file-system rule denrei can't classify"),
            },
            _ => Some("has a writable file-system rule denrei can't classify"),
        };
        if why.is_some() {
            return Ok(why);
        }
    }
    Ok(None)
}

/// An absolute path with `//`, `.` and `..` resolved by its text alone (the file system is
/// not consulted); `None` for a relative path.
fn normalized(path: &str) -> Option<String> {
    if !path.starts_with('/') {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    Some(format!("/{}", parts.join("/")))
}

/// The sandbox settings of a `turn_context`: each may be missing, but one that is there
/// must be an object with a string tag.
struct Fields<'a> {
    policy: Option<&'a str>,
    profile: Option<&'a str>,
    profile_fs: Option<&'a str>,
    file_system: Option<&'a str>,
}

fn fields(tc: &Value) -> Result<Fields<'_>, ()> {
    fn tag<'a>(v: Option<&'a Value>, key: &str) -> Result<Option<&'a str>, ()> {
        match v {
            None => Ok(None),
            Some(v) => v.get(key).and_then(Value::as_str).map(Some).ok_or(()),
        }
    }
    let profile = tc.get("permission_profile");
    Ok(Fields {
        policy: tag(tc.get("sandbox_policy"), "type")?,
        profile: tag(profile, "type")?,
        profile_fs: tag(profile.and_then(|p| p.get("file_system")), "type")?,
        file_system: tag(tc.get("file_system_sandbox_policy"), "kind")?,
    })
}

/// A prompt that is exactly one Markdown link to a skill file, `[label](/…/skills/<name>/SKILL.md)`,
/// as the desktop app sends a skill. Returns the skill's name and the link's path. Whether
/// the path is denrei's own skill is for [`denrei_skill`] to check.
pub fn skill_link(prompt: &str) -> Option<(String, String)> {
    let rest = prompt.trim().strip_prefix('[')?;
    let (label, rest) = rest.split_once("](")?;
    let target = rest.strip_suffix(')')?;
    let bad = |t: &str, extra: &[char]| t.contains(['\n', '\r']) || t.contains(extra);
    if bad(label, &['[', ']']) || bad(target, &['(', ')', '[', ']']) || !target.starts_with('/') {
        return None;
    }
    let name = target.strip_suffix("/SKILL.md")?.rsplit_once("/skills/")?.1;
    if name.is_empty() || name.contains('/') {
        return None;
    }
    // A label that names a skill (`$denrei:off`) must name this one.
    let named = label.trim().trim_start_matches('$');
    if named.contains(':') && named != format!("denrei:{name}") {
        return None;
    }
    Some((name.to_owned(), target.to_owned()))
}

/// The denrei command a desktop-app skill link names: `denrei:<name>` when the link's path,
/// resolved, is `skills/<name>/SKILL.md` of the denrei plugin at `plugin_root` (the plugin
/// Codex runs the hook from). Reads the file system.
pub fn denrei_skill(prompt: &str, plugin_root: &Path) -> Option<String> {
    let (name, target) = skill_link(prompt)?;
    let ours = plugin_root
        .join("skills")
        .join(&name)
        .join("SKILL.md")
        .canonicalize()
        .ok()?;
    (Path::new(&target).canonicalize().ok()? == ours).then(|| format!("denrei:{name}"))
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
        assert!(matches!(
            of_turn_context(&json!({"cwd": "/w"})),
            Sandbox::Unknown(_)
        ));
        // Only settings known to keep a sandbox count as one.
        for (pointer, value) in [
            ("/sandbox_policy", json!({"type": "external-sandbox"})),
            ("/permission_profile", json!({"type": "external"})),
            (
                "/permission_profile/file_system",
                json!({"type": "sandboxed-later"}),
            ),
            ("/file_system_sandbox_policy", json!({"kind": "other"})),
        ] {
            let mut tc = workspace_write();
            *tc.pointer_mut(pointer).unwrap() = value;
            assert!(
                matches!(of_turn_context(&tc), Sandbox::Unknown(_)),
                "{pointer}"
            );
        }
        assert_eq!(
            of_turn_context(&json!({"sandbox_policy": {"type": "read-only"}})),
            Sandbox::Safe
        );
        // Rules that let it write from the root down aren't a sandbox.
        let mut tc = workspace_write();
        tc["permission_profile"]["file_system"]["entries"][0]["access"] = json!("write");
        assert!(matches!(of_turn_context(&tc), Sandbox::Unsafe(_)));
        let mut tc = workspace_write();
        tc["file_system_sandbox_policy"]["entries"] = json!([
            {"path": {"type": "special", "value": {"kind": "root"}}, "access": "write"}
        ]);
        assert!(matches!(of_turn_context(&tc), Sandbox::Unsafe(_)));
        // So do writable paths that are `/` by their text, and writable rules of a kind
        // denrei doesn't know.
        for (path, cwd) in [
            (json!({"type": "path", "path": "/"}), "/w"),
            (json!({"type": "path", "path": "//"}), "/w"),
            (json!({"type": "path", "path": "/."}), "/w"),
            (json!({"type": "path", "path": "/tmp/.."}), "/w"),
            (json!({"type": "path", "path": "/a/./b/../../.."}), "/w"),
            (json!({"type": "path", "path": "relative"}), "/w"),
            (
                json!({"type": "special", "value": {"kind": "current_working_directory"}}),
                "/",
            ),
            (
                json!({"type": "special", "value": {"kind": "minimal"}}),
                "/w",
            ),
            (
                json!({"type": "special", "value": {"kind": "something_new"}}),
                "/w",
            ),
            (json!({"type": "glob_pattern", "pattern": "/**"}), "/w"),
        ] {
            let mut tc = workspace_write();
            tc["cwd"] = json!(cwd);
            tc["file_system_sandbox_policy"]["entries"] =
                json!([{"path": path, "access": "write"}]);
            assert!(
                matches!(of_turn_context(&tc), Sandbox::Unsafe(_)),
                "{path} in {cwd}"
            );
            // Read access to it is fine.
            tc["file_system_sandbox_policy"]["entries"][0]["access"] = json!("read");
            assert_eq!(of_turn_context(&tc), Sandbox::Safe, "{path} read");
        }
        for path in [
            json!({"type": "path", "path": "/tmp/../w"}),
            json!({"type": "special", "value": {"kind": "current_working_directory"}}),
            json!({"type": "special", "value": {"kind": "slash_tmp"}}),
        ] {
            let mut tc = workspace_write();
            tc["file_system_sandbox_policy"]["entries"] =
                json!([{"path": path, "access": "write"}]);
            assert_eq!(of_turn_context(&tc), Sandbox::Safe, "{path}");
        }
        // A managed profile says how the file system is restricted.
        let mut tc = workspace_write();
        tc["permission_profile"]
            .as_object_mut()
            .unwrap()
            .remove("file_system");
        assert!(matches!(of_turn_context(&tc), Sandbox::Unknown(_)));
        // A setting that is there in another shape isn't taken as missing.
        for (pointer, value) in [
            ("/permission_profile/type", json!(123)),
            ("/permission_profile", json!("managed")),
            ("/permission_profile/file_system", json!(null)),
            ("/sandbox_policy", json!({"mode": "read-only"})),
            ("/file_system_sandbox_policy/kind", json!(["restricted"])),
            ("/file_system_sandbox_policy/entries", json!({})),
            ("/permission_profile/file_system/entries/0/access", json!(1)),
        ] {
            let mut tc = workspace_write();
            *tc.pointer_mut(pointer).unwrap() = value;
            assert!(
                matches!(of_turn_context(&tc), Sandbox::Unknown(_)),
                "{pointer}"
            );
        }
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
        assert!(matches!(sandbox(path), Sandbox::Unknown(_)), "no file");
        let mut f = std::fs::File::create(&p).unwrap();
        writeln!(f, r#"{{"type":"session_meta","payload":{{"id":"x"}}}}"#).unwrap();
        assert!(
            matches!(sandbox(path), Sandbox::Unknown(_)),
            "no turn_context yet"
        );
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
        // One longer than a piece read at a time, too.
        write!(f, "{}", "y".repeat(300 * 1024)).unwrap();
        assert_eq!(sandbox(path), Sandbox::Safe);
        // A complete newest one that can't be parsed isn't stood in for by an older one.
        writeln!(f).unwrap();
        assert!(matches!(sandbox(path), Sandbox::Unknown(_)));
        writeln!(f, "{tc}").unwrap();
        assert_eq!(sandbox(path), Sandbox::Safe);
        writeln!(f, r#"{{"type":"turn_context"}}"#).unwrap();
        assert!(matches!(sandbox(path), Sandbox::Unknown(_)));
    }

    #[test]
    fn a_turn_context_across_chunks_and_far_back() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("rollout.jsonl");
        let mut f = std::fs::File::create(&p).unwrap();
        let mut danger = workspace_write();
        danger["sandbox_policy"] = json!({"type": "danger-full-access"});
        writeln!(f, "{}", json!({"type": "turn_context", "payload": danger})).unwrap();
        // Filler that puts the record a few chunks back, with a line longer than a chunk.
        let filler = json!({"type": "response_item", "payload": {"text": "y".repeat(300 * 1024)}});
        for _ in 0..3 {
            writeln!(f, "{filler}").unwrap();
        }
        assert!(matches!(sandbox(p.to_str().unwrap()), Sandbox::Unsafe(_)));
        // Beyond the last 8 MiB it isn't found.
        for _ in 0..28 {
            writeln!(f, "{filler}").unwrap();
        }
        assert!(matches!(sandbox(p.to_str().unwrap()), Sandbox::Unknown(_)));
    }

    #[test]
    fn a_fifo_is_not_waited_on() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("rollout.jsonl");
        let c = std::ffi::CString::new(p.to_str().unwrap()).unwrap();
        // SAFETY: a valid C string for the path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert!(matches!(sandbox(p.to_str().unwrap()), Sandbox::Unknown(_)));
    }

    #[test]
    fn the_desktop_apps_skill_links() {
        let link =
            "[$denrei:on](/Users/u/.codex/plugins/cache/denrei/denrei/0.1.0/skills/on/SKILL.md)";
        assert_eq!(
            skill_link(link),
            Some((
                "on".into(),
                "/Users/u/.codex/plugins/cache/denrei/denrei/0.1.0/skills/on/SKILL.md".into()
            ))
        );
        assert!(skill_link(&format!(" {link}\n")).is_some());
        assert!(skill_link("[on](/w/skills/on/SKILL.md)").is_some());
        // Exactly one link to an absolute SKILL.md path, and nothing else.
        for not in [
            "[$denrei:status](x)",
            "see [docs](https://example.com)",
            "[Review](https://example.com/denrei/skills/on/SKILL.md)",
            "[notes] and [review](/work/plugins/denrei/skills/on/SKILL.md)",
            "[a](/x/skills/on/SKILL.md) [b](/y/skills/on/SKILL.md)",
            "[on](/w/skills/on/SKILL.md) and more",
            "[on](/w/skills//SKILL.md)",
            // A label that names another skill than the file.
            "[$denrei:off](/w/skills/on/SKILL.md)",
            "[$other:on](/w/skills/on/SKILL.md)",
        ] {
            assert_eq!(skill_link(not), None, "{not}");
        }
    }

    #[test]
    fn only_denreis_own_skill_files_count() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("plugins/cache/denrei/denrei/0.1.0");
        let other = dir.path().join("plugins/cache/other/denrei/0.1.0");
        for r in [&root, &other] {
            std::fs::create_dir_all(r.join("skills/on")).unwrap();
            std::fs::write(r.join("skills/on/SKILL.md"), "x").unwrap();
        }
        let link = |p: &std::path::Path| format!("[$denrei:on]({})", p.display());
        let ours = root.join("skills/on/SKILL.md");
        assert_eq!(
            denrei_skill(&link(&ours), &root).as_deref(),
            Some("denrei:on")
        );
        // Another plugin's file of the same name doesn't count, whatever its directories are
        // called; a path that resolves to ours does.
        assert_eq!(
            denrei_skill(&link(&other.join("skills/on/SKILL.md")), &root),
            None
        );
        let alias = dir.path().join("alias");
        std::os::unix::fs::symlink(&root, &alias).unwrap();
        assert_eq!(
            denrei_skill(&link(&alias.join("skills/on/SKILL.md")), &root).as_deref(),
            Some("denrei:on")
        );
        let around = root.join("skills/on/../on/SKILL.md");
        assert_eq!(denrei_skill(&link(&around), &root), None);
        assert_eq!(
            denrei_skill(&link(&root.join("skills/off/SKILL.md")), &root),
            None
        );
    }
}
