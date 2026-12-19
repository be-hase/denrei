//! `denrei hook`: the hook client run by the agent plugins.
//!
//! It reads the hook input from stdin, sends it to the daemon and prints the daemon's answer
//! as the hook's JSON output. It is synchronous and small, so hooks of sessions that are not
//! connected stay cheap. If the daemon can't be reached it prints nothing and exits 0, so
//! the agent behaves as if denrei weren't installed.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use denrei_daemon::config::Config;
use denrei_daemon::control::{LocalReply, LocalRequest, my_uid, peer_uid};
use denrei_daemon::engine::is_denrei_command;
use denrei_daemon::paths::Paths;
use denrei_daemon::redact::Redactor;
use denrei_daemon::util::tail;
use denrei_proto::Agent;
use serde_json::{Value, json};

const MAX_STDIN: u64 = 64 * 1024 * 1024;
const MAX_FIELD: usize = 64 * 1024;
const MAX_REQUEST: usize = 1024 * 1024;
/// Read timeout for events the daemon answers at once. `Stop` and `PermissionRequest`
/// wait for the phone, bounded by the daemon's own deadlines.
const QUICK_READ_TIMEOUT: Duration = Duration::from_secs(25);

pub fn run(agent: Agent, event: &str) -> i32 {
    let mut raw = Vec::new();
    if std::io::stdin()
        .take(MAX_STDIN)
        .read_to_end(&mut raw)
        .is_err()
    {
        return 0;
    }
    let Ok(mut input) = serde_json::from_slice::<Value>(&raw) else {
        // A prompt too large to read whole may be marked: it can't be confirmed.
        if event == "UserPromptSubmit" && raw.len() as u64 >= MAX_STDIN {
            print_output(&json!({
                "decision": "block",
                "reason": "denrei: this prompt is too large for denrei to check, so it was not run."
            }));
        }
        return 0;
    };
    mark_skill_link(agent, event, &mut input);
    let paths = Paths::from_env();
    let denrei_command = is_denrei_command(agent, event, &input);
    // A launch's first prompt or a wake: never let it run unattended.
    let marked = event == "UserPromptSubmit"
        && input
            .get("prompt")
            .and_then(Value::as_str)
            .is_some_and(denrei_daemon::launch::is_marked);
    let block = |reason: &str| {
        if denrei_command {
            print_output(&json!({"decision": "block", "reason": format!("denrei: {reason}")}));
        } else if marked {
            print_output(&json!({
                "decision": "block",
                "reason": format!("denrei: this launch from your device can't be confirmed, so it was not run: {reason}")
            }));
        }
    };
    let stream = match UnixStream::connect(&paths.socket) {
        Ok(s) if peer_uid(&s) == Some(my_uid()) => s,
        Ok(_) => {
            block("the control socket is served by another user; refusing to use it.");
            return 0;
        }
        Err(_) => {
            block(
                "the denrei daemon is not running. Start it with `denrei daemon`, then try again.",
            );
            return 0;
        }
    };
    // An image in a tool's result goes over whole, beside the cut-down input.
    let image = (event == "PostToolUse")
        .then(|| input.get("tool_response"))
        .flatten()
        .and_then(denrei_daemon::attach::image_block_data)
        .map(str::to_owned);
    let mut input = if event == "PostToolUse" {
        // Mask before cutting output down, so a cut never splits a secret.
        let mask = Config::load_redact_patterns(&paths.config_file)
            .ok()
            .and_then(|p| Redactor::new(&p).ok());
        match mask {
            Some(r) => slim(event, input, &|s| r.text(s)),
            None => slim(event, without_response(input), &|s| s.to_owned()),
        }
    } else {
        slim(event, input, &|s| s.to_owned())
    };
    if let (Some(data), Some(obj)) = (image, input.as_object_mut()) {
        obj.insert("denrei_image".into(), Value::String(data));
    }
    match exchange(stream, agent, event, input) {
        Ok(Some(output)) if marked => match confirmed(output) {
            Ok(Some(rest)) => print_output(&rest),
            Ok(None) => {}
            Err(Some(refusal)) => print_output(&refusal),
            Err(None) => block("the denrei daemon didn't confirm it."),
        },
        Ok(Some(Some(output))) => print_output(&output),
        Ok(Some(None)) => {}
        Ok(None) | Err(_) => {
            block("no answer from the denrei daemon. Check `denrei doctor`, then try again.")
        }
    }
    0
}

/// The daemon's output for a marked prompt: `Ok` with what is left to print when it
/// confirmed the launch or wake; otherwise `Err` with its refusal, if it gave one.
fn confirmed(output: Option<Value>) -> Result<Option<Value>, Option<Value>> {
    let Some(Value::Object(mut obj)) = output else {
        return Err(None);
    };
    if obj.remove(denrei_daemon::engine::LAUNCH_CONFIRMED) == Some(Value::Bool(true)) {
        return Ok((!obj.is_empty()).then_some(Value::Object(obj)));
    }
    if obj.get("decision").and_then(Value::as_str) == Some("block") {
        return Err(Some(Value::Object(obj)));
    }
    Err(None)
}

/// Drops the tool output when it can't be masked, keeping the outcome flags.
/// Codex's desktop app sends a skill as a Markdown link to its SKILL.md. When the prompt is
/// such a link to one of this plugin's own skills (`PLUGIN_ROOT`, which Codex sets for the
/// plugin's hooks), names the denrei command in the input for the daemon.
fn mark_skill_link(agent: Agent, event: &str, input: &mut Value) {
    if agent != Agent::Codex || event != "UserPromptSubmit" {
        return;
    }
    let Some(root) = std::env::var_os("PLUGIN_ROOT").filter(|r| !r.is_empty()) else {
        return;
    };
    let Some(prompt) = input.get("prompt").and_then(Value::as_str) else {
        return;
    };
    if let (Some(name), Some(obj)) = (
        denrei_daemon::codex::denrei_skill(prompt, std::path::Path::new(&root)),
        input.as_object_mut(),
    ) {
        obj.insert(denrei_daemon::engine::DENREI_SKILL.into(), json!(name));
    }
}

fn without_response(mut input: Value) -> Value {
    if let Some(resp) = input.get_mut("tool_response") {
        let flags: serde_json::Map<String, Value> = resp
            .as_object()
            .map(|m| {
                m.iter()
                    .filter(|(_, v)| v.is_boolean())
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            })
            .unwrap_or_default();
        *resp = Value::Object(flags);
    }
    input
}

/// Runs the exchange; `Ok(Some(output))` once the daemon gave a result.
fn exchange(
    stream: UnixStream,
    agent: Agent,
    event: &str,
    input: Value,
) -> std::io::Result<Option<Option<Value>>> {
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    if !matches!(event, "Stop" | "PermissionRequest") {
        stream.set_read_timeout(Some(QUICK_READ_TIMEOUT))?;
    }
    let mut writer = stream.try_clone()?;
    let request = LocalRequest::Hook {
        agent,
        event: event.to_owned(),
        input,
        plugin: plugin_version().map(Value::String),
    };
    send(&mut writer, &request)?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        match serde_json::from_str::<LocalReply>(line.trim_end()) {
            Ok(LocalReply::Deliver { prompt_id, .. }) => {
                send(&mut writer, &LocalRequest::Ack { prompt_id })?;
            }
            Ok(LocalReply::Result { output, .. }) => return Ok(Some(output)),
            Ok(_) | Err(_) => return Ok(None),
        }
    }
}

/// The version of the plugin whose launcher ran this hook, when it gave one
/// (docs/spec/02-agent-adapters.md#plugin-versions). The daemon reads it; a long one isn't
/// sent.
fn plugin_version() -> Option<String> {
    let v = std::env::var(denrei_daemon::plugins::VERSION_VAR).ok()?;
    let v = v.trim();
    (!v.is_empty() && v.len() <= 64).then(|| v.to_owned())
}

fn send(w: &mut UnixStream, msg: &LocalRequest) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(msg).map_err(std::io::Error::other)?;
    line.push(b'\n');
    w.write_all(&line)?;
    w.flush()
}

fn print_output(v: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{v}");
    let _ = out.flush();
}

/// Drops what the daemon doesn't need and omits oversized fields, recording their JSON
/// pointers in `denrei_omitted`. Fields are omitted whole, never truncated, so the daemon's
/// masking never sees half a secret.
/// `mask` is applied to tool output before it is cut down.
pub fn slim(event: &str, mut input: Value, mask: &dyn Fn(&str) -> String) -> Value {
    if event == "PostToolUse" {
        let tool = input
            .get("tool_name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if let Some(resp) = input.get_mut("tool_response") {
            *resp = slim_response(&tool, resp, mask);
        }
    }
    let mut omitted = Vec::new();
    omit_large(&mut input, String::new(), &mut omitted);
    // Still too large as a whole: drop the biggest known payloads.
    for key in ["tool_response", "tool_input", "last_assistant_message"] {
        if serde_json::to_vec(&input).map(|v| v.len()).unwrap_or(0) < MAX_REQUEST - 4096 {
            break;
        }
        if let Some(obj) = input.as_object_mut()
            && obj.remove(key).is_some()
        {
            omitted.push(format!("/{key}"));
        }
    }
    if !omitted.is_empty()
        && let Some(obj) = input.as_object_mut()
    {
        obj.insert("denrei_omitted".into(), json!(omitted));
    }
    input
}

fn slim_response(tool: &str, resp: &Value, mask: &dyn Fn(&str) -> String) -> Value {
    match resp {
        Value::Object(m) if m.contains_key("stdout") || m.contains_key("stderr") => {
            let mut out = serde_json::Map::new();
            for k in ["stdout", "stderr"] {
                if let Some(s) = m.get(k).and_then(Value::as_str) {
                    out.insert(k.into(), Value::String(tail(&mask(s), 40, 8 * 1024)));
                }
            }
            for k in ["interrupted", "is_error", "isImage"] {
                if let Some(v) = m.get(k) {
                    out.insert(k.into(), v.clone());
                }
            }
            Value::Object(out)
        }
        // Codex reports results as text. A command's output gets the room of Claude's `Bash`
        // output. An `apply_patch` result's leading `Exit code: N` line, which says whether it
        // failed, is kept.
        Value::String(s) => {
            let (lines, bytes) = if tool == "Bash" {
                (40, 8 * 1024)
            } else {
                (10, 2 * 1024)
            };
            let masked = mask(s);
            match masked.split_once('\n') {
                Some((first, rest))
                    if tool == "apply_patch" && first.starts_with("Exit code: ") =>
                {
                    Value::String(format!("{first}\n{}", tail(rest, lines, bytes)))
                }
                _ => Value::String(tail(&masked, lines, bytes)),
            }
        }
        Value::Object(m) => {
            // Keep small flags; drop file contents and the like.
            let mut out = serde_json::Map::new();
            for (k, v) in m {
                if matches!(v, Value::Bool(_) | Value::Number(_)) {
                    out.insert(k.clone(), v.clone());
                }
            }
            Value::Object(out)
        }
        _ => Value::Null,
    }
}

fn omit_large(v: &mut Value, path: String, omitted: &mut Vec<String>) {
    match v {
        Value::String(s) if s.len() > MAX_FIELD => {
            *v = Value::Null;
            omitted.push(path);
        }
        Value::Array(items) => {
            for (i, item) in items.iter_mut().enumerate() {
                omit_large(item, format!("{path}/{i}"), omitted);
            }
        }
        Value::Object(map) => {
            for (k, item) in map.iter_mut() {
                let key = k.replace('~', "~0").replace('/', "~1");
                omit_large(item, format!("{path}/{key}"), omitted);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_marked_prompt_runs_only_when_confirmed() {
        let key = denrei_daemon::engine::LAUNCH_CONFIRMED;
        assert_eq!(confirmed(Some(json!({ key: true }))), Ok(None));
        assert_eq!(
            confirmed(Some(json!({ key: true, "x": 1 }))),
            Ok(Some(json!({"x": 1})))
        );
        let refusal = json!({"decision": "block", "reason": "no"});
        assert_eq!(confirmed(Some(refusal.clone())), Err(Some(refusal)));
        assert_eq!(confirmed(None), Err(None));
        assert_eq!(confirmed(Some(json!({}))), Err(None));
        assert_eq!(confirmed(Some(json!({ key: "yes" }))), Err(None));
    }

    #[test]
    fn slims_bash_output_and_large_fields() {
        let big = "x".repeat(MAX_FIELD + 1);
        let input = json!({
            "session_id": "s",
            "tool_input": {"content": big},
            "tool_response": {"stdout": (0..100).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n"), "stderr": "", "interrupted": false},
        });
        let out = slim("PostToolUse", input, &|s| s.to_owned());
        assert_eq!(out["denrei_omitted"], json!(["/tool_input/content"]));
        assert!(out["tool_input"]["content"].is_null());
        let stdout = out["tool_response"]["stdout"].as_str().unwrap();
        assert!(stdout.starts_with("line 60"), "{stdout}");
        assert_eq!(out["tool_response"]["interrupted"], json!(false));
    }

    #[test]
    fn keeps_codex_exit_codes_and_command_output() {
        let long = (0..100)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let input = json!({"tool_name": "apply_patch", "tool_response": format!("Exit code: 1\nWall time: 0 seconds\nOutput:\n{long}")});
        let out = slim("PostToolUse", input, &|s| s.to_owned());
        let text = out["tool_response"].as_str().unwrap();
        assert!(text.starts_with("Exit code: 1\nline 90"), "{text}");
        let input = json!({"tool_name": "Bash", "tool_response": long});
        let out = slim("PostToolUse", input, &|s| s.to_owned());
        assert!(
            out["tool_response"]
                .as_str()
                .unwrap()
                .starts_with("line 60")
        );
    }

    #[test]
    fn masks_output_before_cutting() {
        let secret = "ghp_".to_owned() + &"a".repeat(36);
        // The secret straddles the cut: masking afterwards would leave a fragment.
        let stdout = format!("{secret} {}", "z".repeat(8 * 1024 - 20));
        let input = json!({"tool_response": {"stdout": stdout}});
        let r = Redactor::new(&[]).unwrap();
        let out = slim("PostToolUse", input, &|s| r.text(s));
        let stdout = out["tool_response"]["stdout"].as_str().unwrap();
        assert!(!stdout.contains("aaaaaaaaaa"), "{stdout}");
    }

    /// Hook input of any shape, with long multi-byte text: slimming never panics, never
    /// splits a character, and leaves no field over the limit (docs/spec/06-security.md#fuzzing).
    mod fuzz {
        use super::*;
        use proptest::prelude::*;

        fn text(max: usize) -> impl Strategy<Value = String> {
            prop::collection::vec(
                prop_oneof![
                    Just('a'),
                    Just('\n'),
                    Just('é'),
                    Just('😀'),
                    Just('\u{2028}'),
                    any::<char>(),
                ],
                0..max,
            )
            .prop_map(|c| c.into_iter().collect())
        }

        fn value() -> impl Strategy<Value = Value> {
            let leaf = prop_oneof![
                3 => Just(Value::Null),
                3 => any::<bool>().prop_map(Value::Bool),
                3 => any::<i64>().prop_map(Value::from),
                12 => text(64).prop_map(Value::String),
                // About the field limit, now and then.
                1 => (MAX_FIELD - 8..MAX_FIELD + 8).prop_map(|n| Value::String("é".repeat(n / 2))),
            ];
            leaf.prop_recursive(3, 24, 5, |inner| {
                let key = prop_oneof![
                    prop::sample::select(vec![
                        "tool_name",
                        "tool_response",
                        "tool_input",
                        "stdout",
                        "stderr",
                        "interrupted",
                        "is_error",
                        "last_assistant_message",
                        "a/b",
                        "~x",
                    ])
                    .prop_map(str::to_owned),
                    "[a-z]{1,6}",
                ];
                prop_oneof![
                    prop::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
                    prop::collection::btree_map(key, inner, 0..5)
                        .prop_map(|m| Value::Object(m.into_iter().collect())),
                ]
            })
        }

        fn no_long_field(v: &Value) -> bool {
            match v {
                Value::String(s) => s.len() <= MAX_FIELD,
                Value::Array(a) => a.iter().all(no_long_field),
                Value::Object(m) => m.values().all(no_long_field),
                _ => true,
            }
        }

        proptest! {
            #![proptest_config(ProptestConfig {
                cases: std::env::var("PROPTEST_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(64),
                failure_persistence: None,
                ..ProptestConfig::default()
            })]

            #[test]
            fn slimming_any_input(
                event in prop::sample::select(vec!["PostToolUse", "PreToolUse", "Stop"]),
                tool in prop::sample::select(vec!["Bash", "apply_patch", "Read", "x"]),
                // Long output, cheaply: a random piece, repeated.
                stdout in (text(300), 1usize..60).prop_map(|(t, n)| t.repeat(n)),
                // Claude's object, Codex's text, or Codex's text with an exit code line.
                shape in 0u8..3,
                mut input in value(),
            ) {
                let response = match shape {
                    0 => json!({"stdout": stdout.clone()}),
                    1 => json!(stdout.clone()),
                    _ => json!(format!("Exit code: 1\n{stdout}")),
                };
                if let Some(obj) = input.as_object_mut() {
                    obj.insert("tool_name".into(), json!(tool));
                    obj.insert("tool_response".into(), response);
                }
                // Unmasked, what is kept is the end of the output, whole characters, within
                // the limits of its tool; Codex's exit code line stays.
                if event == "PostToolUse" && input.is_object() {
                    let out = slim(event, input.clone(), &|s| s.to_owned());
                    let (kept, limit) = match shape {
                        0 => (out["tool_response"]["stdout"].as_str(), 8 * 1024),
                        _ if tool == "Bash" => (out["tool_response"].as_str(), 8 * 1024),
                        _ => (out["tool_response"].as_str(), 2 * 1024),
                    };
                    if let Some(mut kept) = kept {
                        if shape == 2 && tool == "apply_patch" {
                            kept = kept.strip_prefix("Exit code: 1\n").expect("the exit code line");
                        }
                        let tail = kept.strip_prefix('…').unwrap_or(kept);
                        prop_assert!(tail.len() <= limit);
                        if !stdout.contains('\r') && !stdout.ends_with('\n') && shape == 0 {
                            prop_assert!(stdout.ends_with(tail), "a suffix of the output");
                            if stdout.lines().count() <= 40 && stdout.len() <= limit {
                                prop_assert_eq!(kept, stdout.as_str());
                            }
                        }
                    } else {
                        // Left out only when the request as a whole is too large, and said so.
                        prop_assert!(out["tool_response"].is_null());
                        prop_assert!(
                            out["denrei_omitted"].as_array().is_some_and(|o| o.contains(&json!("/tool_response"))),
                            "{}", out["denrei_omitted"]
                        );
                    }
                }
                // Built once: compiling the patterns is the slow part in a debug build.
                static MASK: std::sync::OnceLock<Redactor> = std::sync::OnceLock::new();
                let r = MASK.get_or_init(|| Redactor::new(&[]).unwrap());
                let out = slim(event, input.clone(), &|s| r.text(s));
                prop_assert!(no_long_field(&out));
                if event == "PostToolUse" && let Some(s) = out["tool_response"]["stdout"].as_str() {
                    prop_assert!(s.len() <= 8 * 1024 + '…'.len_utf8());
                }
                let _ = slim(event, without_response(input.clone()), &|s| s.to_owned());
                let mut marked = input;
                mark_skill_link(Agent::Codex, "UserPromptSubmit", &mut marked);
                let _ = is_denrei_command(Agent::Claude, event, &marked);
            }
        }
    }
}
