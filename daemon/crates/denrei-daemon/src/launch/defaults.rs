//! What an agent runs with in a directory when nothing is chosen (`launch.defaults`): the
//! model, the effort and the permission mode, as its configuration on the Mac has them there
//! (docs/spec/02-agent-adapters.md#defaults).

use std::path::Path;

use denrei_proto::{Agent, LaunchSettings};
use serde_json::{Value, json};

use super::slash::{Flow, LIST_TIMEOUT, NO_HOOKS, READ_SLOTS, run_lines};
use super::{Bins, models, settings};

/// What `agent` runs with in `dir` (`/`: where no directory's settings count). What can't be
/// told is left out.
pub async fn read(
    agent: Agent,
    bins: &Bins,
    dir: &str,
    catalog: Option<&[denrei_proto::AgentModel]>,
) -> Result<LaunchSettings, String> {
    let bin = bins
        .get(agent)
        .ok_or_else(|| format!("the {} command wasn't found", agent.as_str()))?;
    match agent {
        Agent::Claude => claude(&bin, Path::new(dir)).await,
        Agent::Codex => codex(&bin, dir)
            .await
            .map(|c| of_codex(&c, dir, catalog.unwrap_or_default())),
    }
}

/// Asks a `claude -p` in `dir`, which calls no model and writes no session: what it is set up
/// with, and whether it takes the mode a terminal starts in.
async fn claude(bin: &Path, dir: &Path) -> Result<LaunchSettings, String> {
    let args = [
        "-p",
        "--no-session-persistence",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--strict-mcp-config",
        "--permission-prompt-tool",
        "stdio",
        "--settings",
        NO_HOOKS,
    ]
    .map(str::to_owned);
    let ask = |id: &str, request: Value| {
        json!({"type": "control_request", "request_id": id, "request": request}).to_string()
    };
    let mut found = None;
    run_lines(
        bin,
        &args,
        dir,
        vec![
            ask("r1", json!({"subtype": "initialize"})),
            ask("r2", json!({"subtype": "get_settings"})),
        ],
        LIST_TIMEOUT,
        Some(&READ_SLOTS),
        None,
        |v| {
            if v.get("type").and_then(Value::as_str) != Some("control_response") {
                return Flow::Next;
            }
            let failed = v.pointer("/response/subtype").and_then(Value::as_str) == Some("error");
            match v.pointer("/response/request_id").and_then(Value::as_str) {
                Some("r2") => {
                    let Some(answer) = v.pointer("/response/response").filter(|_| !failed) else {
                        return Flow::Done;
                    };
                    let of = of_claude(answer);
                    let mode = of.mode.clone();
                    found = Some(of);
                    match mode.as_deref() {
                        // `manual` it always takes.
                        None | Some("manual") => Flow::Done,
                        Some(m) => Flow::Send(vec![ask(
                            "r3",
                            json!({"subtype": "set_permission_mode", "mode": m}),
                        )]),
                    }
                }
                Some("r3") => {
                    if failed && let Some(f) = &mut found {
                        f.mode = Some("manual".to_owned());
                    }
                    Flow::Done
                }
                _ => Flow::Next,
            }
        },
    )
    .await?;
    found.ok_or_else(|| "claude didn't answer get_settings".to_owned())
}

/// Claude Code's answer to `get_settings`.
pub fn of_claude(answer: &Value) -> LaunchSettings {
    let text = |k: &str| answer.pointer(k).and_then(Value::as_str).map(str::to_owned);
    LaunchSettings {
        model: text("/applied/model").filter(|m| settings::valid_model(m)),
        effort: text("/applied/effort").filter(|e| models::valid_effort(e)),
        mode: Some(crate::owned::terminal_mode(answer).to_owned()),
    }
}

/// Codex's configuration for `dir` (`config/read`), over a `codex app-server` of its own.
async fn codex(bin: &Path, dir: &str) -> Result<Value, String> {
    let client = json!({"name": "denrei", "version": env!("CARGO_PKG_VERSION")});
    let init = json!({"jsonrpc": "2.0", "id": 0, "method": "initialize",
        "params": {"clientInfo": client, "capabilities": null}});
    let mut config = None;
    let mut error = None;
    run_lines(
        bin,
        &["app-server".to_owned()],
        Path::new("/"),
        vec![init.to_string()],
        LIST_TIMEOUT,
        Some(&READ_SLOTS),
        None,
        |v| {
            let id = v.get("id").and_then(Value::as_u64);
            if id.is_some()
                && let Some(e) = v.get("error")
            {
                error = Some(e.to_string());
                return Flow::Done;
            }
            match id {
                Some(0) => Flow::Send(vec![
                    json!({"jsonrpc": "2.0", "method": "initialized"}).to_string(),
                    json!({"jsonrpc": "2.0", "id": 1, "method": "config/read",
                        "params": {"cwd": dir, "includeLayers": false}})
                    .to_string(),
                ]),
                Some(1) => {
                    config = v.pointer("/result/config").cloned();
                    Flow::Done
                }
                _ => Flow::Next,
            }
        },
    )
    .await?;
    if let Some(e) = error {
        return Err(e);
    }
    config.ok_or_else(|| "codex app-server didn't answer config/read".to_owned())
}

/// What a new thread in `dir` runs with by configuration `c`: a model or an effort it doesn't
/// name is the catalog's.
pub fn of_codex(c: &Value, dir: &str, catalog: &[denrei_proto::AgentModel]) -> LaunchSettings {
    let text = |k: &str| c.get(k).and_then(Value::as_str).map(str::to_owned);
    let model = text("model")
        .filter(|m| settings::valid_model(m))
        .or_else(|| {
            let first = catalog.iter().find(|m| m.default).or(catalog.first());
            first.map(|m| m.model.clone())
        });
    let effort = text("model_reasoning_effort")
        .filter(|e| models::valid_effort(e))
        .or_else(|| {
            let entry = catalog.iter().find(|m| Some(&m.model) == model.as_ref());
            entry.and_then(|m| m.default_effort.clone())
        });
    // A profile of the user's own is none of the modes.
    let mode = match c.get("default_permissions") {
        None | Some(Value::Null) => {
            let policy = text("approval_policy").or_else(|| {
                // Codex's own: `on-request`, but in a project marked as untrusted.
                (!untrusted(c, dir)).then(|| "on-request".to_owned())
            });
            // Without a sandbox named, Codex's own is one of the two it asks in.
            let sandbox = text("sandbox_mode").unwrap_or_else(|| "read-only".to_owned());
            codex_mode(policy.as_deref(), Some(&json!(sandbox)))
        }
        Some(_) => None,
    };
    LaunchSettings {
        model,
        effort,
        mode,
    }
}

/// Whether configuration `c` marks the nearest project that has `dir` as untrusted.
fn untrusted(c: &Value, dir: &str) -> bool {
    let projects = c.get("projects").and_then(Value::as_object);
    projects
        .into_iter()
        .flatten()
        .filter(|(p, _)| Path::new(dir).starts_with(p))
        .max_by_key(|(p, _)| p.len())
        .is_some_and(|(_, v)| v.get("trust_level").and_then(Value::as_str) == Some("untrusted"))
}

/// The mode, in denrei's names, that a turn runs in with none chosen, where the thread has
/// approval policy `policy` and `sandbox` (its name, or an object with a `type`): `None` when it
/// is none of them. The thread's reviewer doesn't count: denrei's turns name the user unless
/// `auto` was chosen.
pub fn codex_mode(policy: Option<&str>, sandbox: Option<&Value>) -> Option<String> {
    let sandbox = sandbox.and_then(|s| s.as_str().or_else(|| s.get("type")?.as_str()));
    let asks = policy == Some("on-request")
        && matches!(
            sandbox,
            Some("workspace-write" | "workspaceWrite" | "read-only" | "readOnly")
        );
    asks.then(|| "manual".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(model: Option<&str>, effort: Option<&str>, mode: Option<&str>) -> LaunchSettings {
        LaunchSettings {
            model: model.map(str::to_owned),
            effort: effort.map(str::to_owned),
            mode: mode.map(str::to_owned),
        }
    }

    #[test]
    fn claudes_are_what_it_applies_and_the_terminals_mode() {
        let answer =
            json!({"applied": {"model": "claude-opus-5-6", "effort": "medium"}, "sources": []});
        assert_eq!(
            of_claude(&answer),
            set(Some("claude-opus-5-6"), Some("medium"), Some("auto"))
        );
        let answer = json!({"applied": {"model": "--flag", "effort": null}, "sources": [
            {"source": "userSettings", "settings": {"permissions": {"defaultMode": "plan"}}}]});
        assert_eq!(of_claude(&answer), set(None, None, Some("plan")));
    }

    #[test]
    fn codexs_are_its_configurations_else_the_catalogs() {
        let entry = |model: &str, effort: &str, default: bool| denrei_proto::AgentModel {
            model: model.into(),
            name: model.into(),
            default_effort: Some(effort.into()),
            efforts: vec![],
            default,
            older: false,
        };
        let catalog = [
            entry("gpt-a", "medium", false),
            entry("gpt-b", "low", false),
        ];
        let config = json!({"model": "gpt-b", "model_reasoning_effort": "high", "approval_policy": "on-request",
            "approvals_reviewer": "auto_review", "sandbox_mode": "workspace-write"});
        assert_eq!(
            of_codex(&config, "/src/a", &catalog),
            set(Some("gpt-b"), Some("high"), Some("manual"))
        );
        // The model's own effort, and Codex's own mode, which asks.
        assert_eq!(
            of_codex(&json!({"model": "gpt-b"}), "/src/a", &catalog),
            set(Some("gpt-b"), Some("low"), Some("manual"))
        );
        assert_eq!(
            of_codex(&json!({}), "/", &catalog),
            set(Some("gpt-a"), Some("medium"), Some("manual"))
        );
        assert_eq!(
            of_codex(&json!({}), "/", &[]),
            set(None, None, Some("manual"))
        );
        // A project marked as untrusted asks about more than any of the modes.
        let projects = json!({"projects": {"/src": {"trust_level": "trusted"},
            "/src/a": {"trust_level": "untrusted"}}});
        assert_eq!(of_codex(&projects, "/src/a/b", &catalog).mode, None);
        assert_eq!(
            of_codex(&projects, "/src/ab", &catalog).mode.as_deref(),
            Some("manual")
        );
        // The user's own profile.
        let mut own = config.clone();
        own["default_permissions"] = json!("mine");
        assert_eq!(of_codex(&own, "/src/a", &catalog).mode, None);
    }

    #[test]
    fn only_a_mode_denrei_has_is_named() {
        let write = json!({"type": "workspaceWrite", "networkAccess": false});
        for sandbox in [write.clone(), json!("workspace-write"), json!("read-only")] {
            assert_eq!(
                codex_mode(Some("on-request"), Some(&sandbox)).as_deref(),
                Some("manual")
            );
        }
        assert_eq!(codex_mode(Some("never"), Some(&write)), None);
        assert_eq!(codex_mode(Some("untrusted"), Some(&write)), None);
        let full = json!("danger-full-access");
        assert_eq!(codex_mode(Some("on-request"), Some(&full)), None);
        assert_eq!(codex_mode(None, None), None);
    }
}
