//! `denrei doctor`'s checks for the Codex plugin: is it installed, are its hooks trusted, and
//! can its hook launcher find a `denrei` binary.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// The hook events the plugin registers (`plugins/codex/hooks/hooks.json`), as
/// `hooks/list` names them.
const EVENTS: [&str; 7] = [
    "userPromptSubmit",
    "preToolUse",
    "postToolUse",
    "permissionRequest",
    "stop",
    "interrupt",
    "sessionEnd",
];

/// How long `codex app-server` gets to answer.
const APP_SERVER_WAIT: Duration = Duration::from_secs(15);

/// The binary the plugins' hook launchers run, searched for in their order
/// (`plugins/*/bin/denrei-hook`): fixed places first, then absolute `PATH` entries.
pub fn launcher_target() -> Option<PathBuf> {
    // As the launcher does: only an absolute directory other than `/` counts.
    let dir = |d: PathBuf| (d.is_absolute() && d.parent().is_some()).then_some(d);
    let home = std::env::var_os("HOME").map(PathBuf::from).and_then(dir);
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(p) = std::env::var_os("DENREI_BIN").filter(|p| !p.is_empty()) {
        candidates.push(p.into());
    }
    let bundled = "Applications/denrei for Mac.app/Contents/Helpers/denrei";
    candidates.push(Path::new("/").join(bundled));
    if let Some(h) = &home {
        candidates.push(h.join(bundled));
        candidates.push(h.join(".local/bin/denrei"));
    }
    candidates.push("/opt/homebrew/bin/denrei".into());
    candidates.push("/usr/local/bin/denrei".into());
    if let Some(h) = &home {
        candidates.push(h.join(".cargo/bin/denrei"));
    }
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(
            std::env::split_paths(&path)
                .filter_map(dir)
                .map(|d| d.join("denrei")),
        );
    }
    candidates
        .into_iter()
        .find(|p| p.is_absolute() && is_executable(p))
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The `denrei` plugin's hooks as Codex sees them for `cwd`: `Ok(detail)` when they are
/// installed and all trusted, `Err(detail)` otherwise.
pub fn plugin_hooks(cwd: &Path) -> Result<String, String> {
    let listed = list_hooks(cwd)?;
    judge(&listed)
}

/// Asks `codex app-server` for its hooks (`hooks/list`), over JSON-RPC on stdio.
fn list_hooks(cwd: &Path) -> Result<Value, String> {
    let mut child = Command::new("codex")
        .arg("app-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("could not run `codex app-server`: {e}"))?;
    let stdout = child.stdout.take().expect("piped");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if let Ok(v) = serde_json::from_str::<Value>(&line)
                && tx.send(v).is_err()
            {
                break;
            }
        }
    });
    let mut stdin = child.stdin.take().expect("piped");
    let deadline = Instant::now() + APP_SERVER_WAIT;
    // A request with an id waits for its answer; one without is a notification.
    let mut call = |id: Option<u64>, method: &str, params: Value| -> Result<Value, String> {
        let msg = match id {
            Some(id) => json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
            None => json!({"jsonrpc": "2.0", "method": method}),
        };
        writeln!(stdin, "{msg}").map_err(|e| format!("`codex app-server`: {e}"))?;
        let Some(id) = id else {
            return Ok(Value::Null);
        };
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let m = rx
                .recv_timeout(left)
                .map_err(|_| "`codex app-server` did not answer".to_owned())?;
            if m.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(err) = m.get("error") {
                return Err(format!("`codex app-server` {method}: {err}"));
            }
            return Ok(m.get("result").cloned().unwrap_or(Value::Null));
        }
    };
    let client = json!({"name": "denrei-doctor", "version": env!("CARGO_PKG_VERSION")});
    let result = call(
        Some(0),
        "initialize",
        json!({"clientInfo": client, "capabilities": null}),
    )
    .and_then(|_| call(None, "initialized", Value::Null))
    .and_then(|_| call(Some(1), "hooks/list", json!({"cwds": [cwd]})));
    let _ = child.kill();
    let _ = child.wait();
    result
}

/// Judges a `hooks/list` result.
fn judge(listed: &Value) -> Result<String, String> {
    let hooks: Vec<&Value> = listed
        .pointer("/data/0/hooks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|h| {
            h.get("pluginId")
                .and_then(Value::as_str)
                .is_some_and(|p| p.starts_with("denrei@"))
        })
        .collect();
    let Some(first) = hooks.first() else {
        return Err("the denrei plugin is not installed; run `codex plugin marketplace add be-hase/denrei`, then `codex plugin add denrei@denrei`".into());
    };
    let plugin = first["pluginId"].as_str().unwrap_or("denrei");
    // Two copies would both wait in `Stop`.
    let mut ids: Vec<&str> = hooks
        .iter()
        .filter_map(|h| h.get("pluginId").and_then(Value::as_str))
        .collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.len() > 1 {
        return Err(format!(
            "more than one denrei plugin is installed ({}); remove all but one with `codex plugin remove`",
            ids.join(", ")
        ));
    }
    let missing: Vec<&str> = EVENTS
        .into_iter()
        .filter(|e| {
            !hooks
                .iter()
                .any(|h| h.get("eventName").and_then(Value::as_str) == Some(*e))
        })
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "{plugin} has no hooks for {}; reinstall it with `codex plugin add denrei@denrei`",
            missing.join(", ")
        ));
    }
    let untrusted = hooks
        .iter()
        .filter(|h| {
            !matches!(
                h.get("trustStatus").and_then(Value::as_str),
                Some("trusted" | "managed")
            )
        })
        .count();
    let disabled = hooks
        .iter()
        .filter(|h| h.get("enabled").and_then(Value::as_bool) == Some(false))
        .count();
    if untrusted > 0 {
        return Err(format!(
            "{plugin}: {untrusted} of {} hooks not trusted (new, or changed by a plugin update); \
             review them with /hooks in Codex, or in the desktop app's hook review",
            hooks.len()
        ));
    }
    if disabled > 0 {
        return Err(format!(
            "{plugin}: {disabled} of {} hooks disabled; enable them with /hooks in Codex",
            hooks.len()
        ));
    }
    Ok(format!(
        "{plugin} installed, its {} hooks trusted",
        hooks.len()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The plugin's hooks with the trust states given, in order, then trusted.
    fn listed(plugin: &str, states: &[&str]) -> Value {
        let hooks: Vec<Value> = EVENTS
            .iter()
            .enumerate()
            .map(|(i, event)| {
                let trust = states.get(i).copied().unwrap_or("trusted");
                json!({"key": format!("{plugin}:hooks/hooks.json:{event}:0:0"), "eventName": event,
                       "pluginId": plugin, "trustStatus": trust, "enabled": true, "source": "plugin"})
            })
            .collect();
        json!({"data": [{"cwd": "/Users/u", "hooks": hooks, "warnings": [], "errors": []}]})
    }

    #[test]
    fn judges_the_plugins_hooks() {
        let none =
            json!({"data": [{"cwd": "/Users/u", "hooks": [], "warnings": [], "errors": []}]});
        assert!(judge(&none).unwrap_err().contains("not installed"));
        assert!(
            judge(&listed("other@x", &[]))
                .unwrap_err()
                .contains("not installed")
        );
        let e = judge(&listed("denrei@denrei", &["trusted", "untrusted"])).unwrap_err();
        assert!(e.contains("1 of 7 hooks not trusted"), "{e}");
        let e = judge(&listed("denrei@denrei", &["modified"])).unwrap_err();
        assert!(e.contains("not trusted"), "{e}");
        let mut partial = listed("denrei@denrei", &[]);
        partial["data"][0]["hooks"]
            .as_array_mut()
            .unwrap()
            .truncate(5);
        let e = judge(&partial).unwrap_err();
        assert!(e.contains("no hooks for interrupt, sessionEnd"), "{e}");
        let mut two = listed("denrei@denrei", &[]);
        let other = listed("denrei@fork", &[]);
        two["data"][0]["hooks"].as_array_mut().unwrap().truncate(4);
        two["data"][0]["hooks"].as_array_mut().unwrap().extend(
            other["data"][0]["hooks"].as_array().unwrap()[4..]
                .iter()
                .cloned(),
        );
        let e = judge(&two).unwrap_err();
        assert!(e.contains("more than one denrei plugin"), "{e}");
        assert_eq!(
            judge(&listed("denrei@denrei", &["managed"])).unwrap(),
            "denrei@denrei installed, its 7 hooks trusted"
        );
    }
}
