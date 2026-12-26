//! Codex's built-ins the daemon runs (docs/spec/02-agent-adapters.md#commands-the-daemon-runs):
//! `/review` on a thread of its own, and what the driver of launched threads
//! (`crate::owned::codex`) shares with it.

use std::path::Path;
use std::time::Duration;

use denrei_proto::Text;
use serde_json::{Value, json};

use super::slash::{ASK_SLOTS, Flow, run_lines};

/// How long `/review` has, the wait for its place included.
pub const REVIEW_TIMEOUT: Duration = Duration::from_secs(10 * 60);

pub(crate) fn client() -> Value {
    json!({"name": "denrei", "version": env!("CARGO_PKG_VERSION")})
}

/// `id`, a permission profile's, if it is one of the user's: Codex's own (`:workspace`) say no more
/// than the sandbox does.
pub(crate) fn users_profile(id: Option<&Value>) -> Option<&str> {
    id.and_then(Value::as_str).filter(|id| !id.starts_with(':'))
}

/// The permission profile of the user's that conversations start with, made to write nowhere and
/// to have no network, by the answer `r` to `config/read` (with its layers): what it keeps from
/// being read stays so, which a sandbox named instead of it doesn't do. `ours`: a profile the
/// app-server was started with, which isn't the user's. `Ok(None)`: the user has none. `Err`: it
/// can't be told, or reads less than everything but for what it denies.
pub(crate) fn reading_profile(r: &Value, ours: &str) -> Result<Option<Value>, ()> {
    let layers = r.get("layers").and_then(Value::as_array);
    let id = match layers {
        // The first has the last word.
        Some(layers) => layers
            .iter()
            .filter(|l| l.pointer("/name/type") != Some(&json!("sessionFlags")))
            .find_map(|l| l.pointer("/config/default_permissions")),
        None => r.pointer("/config/default_permissions"),
    };
    let profiles = r.pointer("/config/permissions").and_then(Value::as_object);
    let of = |id: &str| profiles.and_then(|p| p.get(id));
    let Some(first) = users_profile(id).filter(|id| *id != ours) else {
        let others = profiles.is_some_and(|p| p.iter().any(|(id, v)| id != ours && !v.is_null()));
        return if layers.is_none() && others {
            Err(())
        } else {
            Ok(None)
        };
    };
    // It, then each one it extends.
    let (mut chain, mut next) = (Vec::new(), Some(first));
    let mut builtin = false;
    while let Some(id) = next {
        if id.starts_with(':') {
            builtin = true;
            break;
        }
        let profile = of(id).filter(|_| chain.len() < 20).ok_or(())?;
        chain.push(profile);
        next = profile.get("extends").and_then(Value::as_str);
    }
    let mut files = serde_json::Map::new();
    if builtin {
        // Codex's own read everything.
        files.insert(":root".to_owned(), json!("read"));
    }
    for profile in chain.iter().rev() {
        if let Some(its) = profile.get("filesystem").and_then(Value::as_object) {
            read_only(&mut files, its)?;
        }
    }
    if files.get(":root") != Some(&json!("read")) {
        return Err(());
    }
    Ok(Some(
        json!({"filesystem": files, "network": {"enabled": false}}),
    ))
}

/// Puts the entries `its` of a profile over `files`, a place to write as one to read.
fn read_only(
    files: &mut serde_json::Map<String, Value>,
    its: &serde_json::Map<String, Value>,
) -> Result<(), ()> {
    for (path, access) in its {
        let access = match access {
            Value::Null => continue,
            Value::Number(_) => access.clone(),
            Value::String(s) if s == "write" || s == "read" => json!("read"),
            Value::String(s) if s == "deny" => access.clone(),
            Value::Object(o) => {
                let mut below = match files.get(path) {
                    Some(Value::Object(b)) => b.clone(),
                    // What holds for all of it.
                    Some(Value::String(s)) => [(".".to_owned(), json!(s))].into_iter().collect(),
                    _ => serde_json::Map::new(),
                };
                read_only(&mut below, o)?;
                Value::Object(below)
            }
            _ => return Err(()),
        };
        files.insert(path.clone(), access);
    }
    Ok(())
}

fn request(id: u64, method: &str, params: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string()
}

/// The error of a JSON-RPC answer, as a reason: its message, or the whole of it.
fn rpc_error(step: &str, e: &Value) -> Text {
    let message = e
        .get("message")
        .and_then(Value::as_str)
        .map_or_else(|| e.to_string(), str::to_owned);
    Text::plain(format!("{step}: {message}"))
}

/// The permission profile of a review, when the user has one of their own.
const REVIEW_PROFILE: &str = "denrei-review";

/// What `review/start` asks for: what changed in the working tree (staged, unstaged and
/// untracked), or the user's own instructions.
pub fn review_target(instructions: &str) -> Value {
    let instructions = instructions.trim();
    if instructions.is_empty() {
        json!({"type": "uncommittedChanges"})
    } else {
        json!({"type": "custom", "instructions": instructions})
    }
}

/// `/review [instructions]` for a session in `cwd`: a review by a `codex app-server` of the
/// daemon's own, with hooks off (the denrei plugin's would take its turn for a session's),
/// on a new thread that isn't written (`ephemeral`), read-only and asking nothing. The
/// session's own thread isn't touched, so it can run while a turn runs. The review's text
/// (Codex's `exitedReviewMode`), as Markdown.
pub async fn review(bin: &Path, cwd: &str, instructions: &str) -> Result<String, Text> {
    if super::resolve_dir(cwd).as_deref() != Ok(cwd) {
        return Err(Text::session_moved());
    }
    let init = request(
        0,
        "initialize",
        json!({"clientInfo": client(), "capabilities": null}),
    );
    let target = review_target(instructions);
    let mut thread: Option<String> = None;
    let mut review: Option<String> = None;
    let mut error: Option<Text> = None;
    let ran = run_lines(
        bin,
        &["app-server", "--disable", "hooks"].map(str::to_owned),
        Path::new(cwd),
        vec![init],
        REVIEW_TIMEOUT,
        Some(&ASK_SLOTS),
        None,
        |v| review_step(&v, cwd, &target, &mut thread, &mut review, &mut error),
    )
    .await
    .map_err(Text::plain)?;
    if let Some(why) = error {
        return Err(why);
    }
    match review {
        Some(text) if !text.trim().is_empty() => Ok(text),
        Some(_) => Err(Text::nothing_said()),
        None => Err(ran.err.map(Text::plain).unwrap_or_else(Text::it_failed)),
    }
}

/// One message of the review's app-server: what to send next, or done.
fn review_step(
    v: &Value,
    cwd: &str,
    target: &Value,
    thread: &mut Option<String>,
    review: &mut Option<String>,
    error: &mut Option<Text>,
) -> Flow {
    // A request of the server's: answered no (with no approvals asked, none is expected).
    if let (Some(id), Some(_)) = (v.get("id"), v.get("method")) {
        return Flow::Send(vec![
            json!({"jsonrpc": "2.0", "id": id,
                "error": {"code": -32601, "message": "Denrei answers no requests"}})
            .to_string(),
        ]);
    }
    match v.get("id").and_then(Value::as_u64) {
        Some(n) if v.get("error").is_some() => {
            let step = ["initialize", "config/read", "thread/start", "review/start"]
                .get(n as usize)
                .copied()
                .unwrap_or("codex");
            *error = Some(rpc_error(step, &v["error"]));
            return Flow::Done;
        }
        Some(0) => {
            return Flow::Send(vec![
                json!({"jsonrpc": "2.0", "method": "initialized"}).to_string(),
                request(1, "config/read", json!({"cwd": cwd, "includeLayers": true})),
            ]);
        }
        Some(1) => {
            let mut p = json!({"cwd": cwd, "ephemeral": true, "approvalPolicy": "never"});
            // What the user's own profile keeps from being read isn't read here either.
            match reading_profile(&v["result"], REVIEW_PROFILE) {
                Ok(None) => p["sandbox"] = json!("read-only"),
                Ok(Some(profile)) => {
                    p["config"] = json!({
                        "default_permissions": REVIEW_PROFILE,
                        "permissions": {REVIEW_PROFILE: profile},
                    });
                }
                Err(()) => {
                    *error = Some(Text::launch_sandbox_unverified());
                    return Flow::Done;
                }
            }
            return Flow::Send(vec![request(2, "thread/start", p)]);
        }
        Some(2) => {
            let Some(id) = v.pointer("/result/thread/id").and_then(Value::as_str) else {
                *error = Some(Text::plain("thread/start: no thread"));
                return Flow::Done;
            };
            *thread = Some(id.to_owned());
            let sandbox = v.pointer("/result/sandbox/type").and_then(Value::as_str);
            if sandbox.is_some_and(|s| s != "readOnly") {
                *error = Some(Text::launch_sandbox_unverified());
                return Flow::Done;
            }
            return Flow::Send(vec![request(
                3,
                "review/start",
                json!({"threadId": id, "target": target}),
            )]);
        }
        _ => {}
    }
    let ours = thread.is_some()
        && v.pointer("/params/threadId").and_then(Value::as_str) == thread.as_deref();
    match v.get("method").and_then(Value::as_str) {
        Some("item/completed")
            if ours
                && v.pointer("/params/item/type").and_then(Value::as_str)
                    == Some("exitedReviewMode") =>
        {
            *review = Some(
                v.pointer("/params/item/review")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            );
            Flow::Done
        }
        Some("turn/completed") if ours => {
            if review.is_none() {
                *error = Some(turn_error(v).unwrap_or_else(Text::nothing_said));
            }
            Flow::Done
        }
        _ => Flow::Next,
    }
}

/// Why a turn that `turn/completed` reports didn't finish, if it didn't.
fn turn_error(v: &Value) -> Option<Text> {
    let turn = v.pointer("/params/turn")?;
    if turn.get("status").and_then(Value::as_str) == Some("completed") {
        return None;
    }
    let message = turn
        .pointer("/error/message")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            turn.get("status")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "it failed".to_owned());
    Some(Text::plain(message))
}

/// Makes sure Codex's local app-server runs (`codex app-server daemon start`, which does
/// nothing when it already does), from `cwd`.
pub(crate) async fn start_local(bin: &Path, cwd: &str) -> Result<(), Text> {
    let mut start = tokio::process::Command::new(bin);
    start
        .args(["app-server", "daemon", "start"])
        .current_dir(cwd);
    crate::agent_env::give(&mut start);
    match super::run_command(start).await {
        Ok((true, _, _)) => Ok(()),
        Ok((false, _, err)) => {
            // One too old has no such command, and says only how it is used.
            if let Some(v) = version(bin).await
                && !crate::owned::codex::version_ok(&v)
            {
                let minimum = crate::owned::codex::CODEX_MINIMUM;
                return Err(Text::codex_too_old(&v, minimum));
            }
            let why = super::last_line(&err)
                .map(Text::plain)
                .unwrap_or_else(Text::it_failed);
            Err(Text::app_server_failed(&why))
        }
        Err(e) => Err(Text::app_server_failed(&Text::plain(e.to_string()))),
    }
}

/// The version `bin` says it is (`codex-cli 0.180.0`).
async fn version(bin: &Path) -> Option<String> {
    let mut asked = tokio::process::Command::new(bin);
    asked.arg("--version");
    crate::agent_env::give(&mut asked);
    let (_, out, _) = super::run_command(asked).await.ok()?;
    let v = out.split_whitespace().last()?;
    v.starts_with(|c: char| c.is_ascii_digit())
        .then(|| v.to_owned())
}

#[cfg(test)]
mod tests;
