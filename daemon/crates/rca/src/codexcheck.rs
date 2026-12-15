//! `rca doctor`'s checks for the Codex plugin: is it installed, are its hooks trusted, and
//! can its hook launcher find an `rca` binary.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// How long `codex app-server` gets to answer.
const APP_SERVER_WAIT: Duration = Duration::from_secs(15);

/// The binary the plugins' hook launchers run, searched for in their order
/// (`plugins/*/bin/rca-hook`).
pub fn launcher_target() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(p) = std::env::var_os("RCA_BIN").filter(|p| !p.is_empty()) {
        candidates.push(p.into());
    }
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path).map(|d| d.join("rca")));
    }
    if let Some(h) = &home {
        candidates.push(h.join(".local/bin/rca"));
    }
    candidates.push("/opt/homebrew/bin/rca".into());
    candidates.push("/usr/local/bin/rca".into());
    if let Some(h) = &home {
        candidates.push(h.join(".cargo/bin/rca"));
    }
    let bundled = "Applications/RCA for Mac.app/Contents/Helpers/rca";
    candidates.push(Path::new("/").join(bundled));
    if let Some(h) = &home {
        candidates.push(h.join(bundled));
    }
    candidates.into_iter().find(|p| is_executable(p))
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The `rca` plugin's hooks as Codex sees them for `cwd`: `Ok(detail)` when they are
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
    let client = json!({"name": "rca-doctor", "version": env!("CARGO_PKG_VERSION")});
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
                .is_some_and(|p| p.starts_with("rca@"))
        })
        .collect();
    let Some(first) = hooks.first() else {
        return Err("the rca plugin is not installed; run `codex plugin marketplace add be-hase/rca`, then `codex plugin add rca@rca`".into());
    };
    let plugin = first["pluginId"].as_str().unwrap_or("rca");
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

    fn listed(states: &[(&str, &str)]) -> Value {
        let hooks: Vec<Value> = states
            .iter()
            .map(|(plugin, trust)| {
                json!({"key": format!("{plugin}:hooks/hooks.json:stop:0:0"), "eventName": "stop",
                       "pluginId": plugin, "trustStatus": trust, "enabled": true, "source": "plugin"})
            })
            .collect();
        json!({"data": [{"cwd": "/Users/u", "hooks": hooks, "warnings": [], "errors": []}]})
    }

    #[test]
    fn judges_the_plugins_hooks() {
        assert!(judge(&listed(&[])).unwrap_err().contains("not installed"));
        assert!(
            judge(&listed(&[("other@x", "trusted")]))
                .unwrap_err()
                .contains("not installed")
        );
        let e = judge(&listed(&[("rca@rca", "trusted"), ("rca@rca", "untrusted")])).unwrap_err();
        assert!(e.contains("1 of 2 hooks not trusted"), "{e}");
        let e = judge(&listed(&[("rca@rca", "modified")])).unwrap_err();
        assert!(e.contains("not trusted"), "{e}");
        assert_eq!(
            judge(&listed(&[("rca@rca", "trusted"), ("rca@rca", "managed")])).unwrap(),
            "rca@rca installed, its 2 hooks trusted"
        );
    }
}
