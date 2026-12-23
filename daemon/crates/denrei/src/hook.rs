//! `denrei hook`: what denrei's agent plugins run for each of the agents' hooks
//! (docs/spec/02-agent-adapters.md#the-agent-plugins).
//!
//! denrei doesn't need the plugins, and a Mac may still have them. The hooks they run must
//! never get in the agent's way, and an exit status of 2 would block every tool call and
//! prompt. So this reads its input, contacts nothing, prints nothing and exits with 0,
//! whatever its arguments and input are. The one exception is a prompt that is denrei's own
//! `on` command: it is blocked, with how to go on from the phone.

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::Path;

use denrei_proto::Agent;
use serde_json::{Value, json};

/// How much of the input is looked at: far more than the `on` command's. The rest is read
/// and dropped, so that the agent never writes to a closed pipe.
const MAX_LOOKED_AT: u64 = 1024 * 1024;

const HOW_TO_GO_ON: &str = "denrei: remote control isn't turned on inside a session. To go on \
    from your phone, close this conversation here, then resume it in the denrei app; or start a \
    session in the app. denrei doesn't need its plugin: `denrei doctor` shows how to remove it.";

/// `args`: what follows `denrei hook`.
pub fn run(args: impl Iterator<Item = OsString>) {
    let mut stdin = std::io::stdin().lock();
    let mut input = Vec::new();
    let _ = (&mut stdin).take(MAX_LOOKED_AT).read_to_end(&mut input);
    let _ = std::io::copy(&mut stdin, &mut std::io::sink());
    let args: Vec<String> = args.map(|a| a.to_string_lossy().into_owned()).collect();
    let root = std::env::var_os("PLUGIN_ROOT").filter(|r| !r.is_empty());
    if let Some(out) = answer(&args, &input, root.as_deref().map(Path::new)) {
        // Nobody may be reading: nothing to do about it.
        let _ = writeln!(std::io::stdout(), "{out}");
    }
}

/// The output for a hook called with `args` (`[--agent <agent>] <event>`) and `input`, if
/// it has any. `plugin_root`: the plugin Codex runs the hook of (`PLUGIN_ROOT`).
fn answer(args: &[String], input: &[u8], plugin_root: Option<&Path>) -> Option<Value> {
    let mut agent = Agent::Claude;
    let mut event = None;
    let mut args = args.iter();
    while let Some(a) = args.next() {
        let named = match a.strip_prefix("--agent=") {
            Some(name) => Some(name),
            None if a == "--agent" => Some(args.next()?.as_str()),
            None => None,
        };
        match named {
            Some("claude") => agent = Agent::Claude,
            Some("codex") => agent = Agent::Codex,
            Some(_) => return None,
            None => event = event.or(Some(a.as_str())),
        }
    }
    let event = event?;
    if !matches!(event, "UserPromptExpansion" | "UserPromptSubmit") {
        return None;
    }
    let input: Value = serde_json::from_slice(input).ok()?;
    is_on_command(agent, event, &input, plugin_root)
        .then(|| json!({"decision": "block", "reason": HOW_TO_GO_ON}))
}

/// Whether a prompt is denrei's `on` command and nothing else, as each agent gives it: Claude
/// Code expands `/denrei:on` before it submits it, Codex's terminal has `$denrei:on` as typed,
/// and Codex's desktop app a link to the skill's file in the plugin.
fn is_on_command(agent: Agent, event: &str, input: &Value, plugin_root: Option<&Path>) -> bool {
    let text = |k: &str| input.get(k).and_then(Value::as_str).map(str::trim);
    let prompt = text("prompt");
    match (agent, event) {
        (Agent::Claude, "UserPromptExpansion") => {
            text("command_name") == Some("denrei:on")
                && prompt.is_none_or(|p| p == "/denrei:on")
                && text("command_args").is_none_or(str::is_empty)
        }
        (Agent::Claude, _) => prompt == Some("/denrei:on"),
        (Agent::Codex, "UserPromptSubmit") => {
            prompt == Some("$denrei:on")
                || prompt.zip(plugin_root).is_some_and(|(p, root)| {
                    denrei_daemon::codex::denrei_skill(p, root).as_deref() == Some("denrei:on")
                })
        }
        (Agent::Codex, _) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn blocked(args: &[&str], input: Value, root: Option<&Path>) -> bool {
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        match answer(&args, input.to_string().as_bytes(), root) {
            Some(out) => {
                assert_eq!(out, json!({"decision": "block", "reason": HOW_TO_GO_ON}));
                true
            }
            None => false,
        }
    }

    #[test]
    fn only_the_on_command_is_answered() {
        let claude = |event, input| blocked(&["--agent", "claude", event], input, None);
        let codex = |event, input| blocked(&["--agent", "codex", event], input, None);
        let on = json!({"command_name": "denrei:on", "command_args": "", "prompt": "/denrei:on"});
        assert!(claude("UserPromptExpansion", on.clone()));
        assert!(claude("UserPromptSubmit", on.clone()));
        assert!(blocked(&["UserPromptSubmit"], on.clone(), None));
        assert!(blocked(
            &["--agent=claude", "UserPromptSubmit"],
            on.clone(),
            None
        ));
        assert!(codex(
            "UserPromptSubmit",
            json!({"prompt": " $denrei:on\n"})
        ));
        // Anything else passes: another prompt that names it, the other commands, another
        // agent's spelling, another event.
        for prompt in [
            "/denrei:on now",
            "run /denrei:on",
            "/denrei:off",
            "/denrei:status",
            "$denrei:on",
            "",
        ] {
            assert!(
                !claude("UserPromptSubmit", json!({ "prompt": prompt })),
                "{prompt}"
            );
        }
        assert!(!claude(
            "UserPromptExpansion",
            json!({"command_name": "denrei:on", "command_args": "now", "prompt": "/denrei:on now"})
        ));
        assert!(!claude(
            "UserPromptExpansion",
            json!({"command_name": "review", "prompt": "/denrei:on"})
        ));
        assert!(!codex("UserPromptSubmit", json!({"prompt": "/denrei:on"})));
        assert!(!codex("UserPromptExpansion", on.clone()));
        assert!(!claude("PreToolUse", on.clone()));
        assert!(!blocked(
            &["--agent", "other", "UserPromptSubmit"],
            on,
            None
        ));
    }

    #[test]
    fn the_desktop_apps_link_to_the_skill_is_the_on_command() {
        let dir = tempfile::tempdir().unwrap();
        for skill in ["on", "off"] {
            let d = dir.path().join("skills").join(skill);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("SKILL.md"), "x").unwrap();
        }
        let submit = |skill: &str, root| {
            let link = format!(
                "[$denrei:{skill}]({}/skills/{skill}/SKILL.md)",
                dir.path().display()
            );
            blocked(
                &["--agent", "codex", "UserPromptSubmit"],
                json!({ "prompt": link }),
                root,
            )
        };
        assert!(submit("on", Some(dir.path())));
        assert!(!submit("off", Some(dir.path())));
        // Not the plugin's own file, as far as is known.
        assert!(!submit("on", None));
        assert!(!submit("on", Some(Path::new("/nowhere"))));
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: std::env::var("PROPTEST_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(128),
            failure_persistence: None,
            ..ProptestConfig::default()
        })]

        /// Any arguments and any input: no panic, and no output unless it is the command.
        #[test]
        fn any_arguments_and_input(
            args in prop::collection::vec(prop_oneof![
                prop::sample::select(vec!["--agent", "--agent=codex", "claude", "codex", "Stop",
                    "UserPromptSubmit", "UserPromptExpansion", "--help"]).prop_map(str::to_owned),
                ".{0,8}",
            ], 0..5),
            prompt in ".{0,32}",
            raw in prop::collection::vec(any::<u8>(), 0..64),
        ) {
            prop_assert_eq!(answer(&args, &raw, None), None);
            let input = json!({"command_name": prompt, "prompt": prompt}).to_string();
            prop_assert_eq!(answer(&args, input.as_bytes(), Some(Path::new("/x"))), None);
        }
    }
}
