//! Property tests of hook input handling (docs/spec/06-security.md#fuzzing): sequences of
//! hooks from both agents, made from the recorded Codex inputs and Claude-shaped ones with
//! keys removed, replaced or added, and from arbitrary JSON. Whatever the input, the
//! engine never panics, and the readers of transcripts, rollouts and prompts don't either.
//!
//! The engine doesn't read files here: the reads it asks for are left out (as when they
//! don't finish in time), and only the parsers of their contents are run, on temporary
//! files. `PROPTEST_CASES` runs more cases.

use super::*;
use proptest::prelude::*;
use proptest::test_runner::Config as Runner;

fn cases(n: u32) -> Runner {
    let n = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(n);
    Runner {
        cases: n,
        failure_persistence: None,
        ..Runner::default()
    }
}

const EVENTS: [&str; 12] = [
    "SessionStart",
    "UserPromptSubmit",
    "UserPromptExpansion",
    "PreToolUse",
    "PostToolUse",
    "PermissionRequest",
    "Notification",
    "Stop",
    "SubagentStop",
    "SessionEnd",
    "PreCompact",
    "Interrupt",
];

const CODEX: [&str; 10] = [
    "interrupt",
    "permission_request",
    "post_tool_use_apply_patch",
    "post_tool_use_bash",
    "pre_tool_use_apply_patch",
    "pre_tool_use_bash",
    "session_end",
    "stop_done",
    "stop_on",
    "user_prompt_submit_on",
];

fn codex_fixture(name: &str) -> Value {
    let path = format!("{}/fixtures/codex/{name}.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// Claude-shaped inputs, one per kind of hook.
fn claude_shapes() -> Vec<Value> {
    let base = |event: &str, extra: Value| {
        let mut v = json!({"session_id": "s1", "cwd": "/tmp/p", "hook_event_name": event,
            "transcript_path": "/nonexistent/t.jsonl", "permission_mode": "default"});
        for (k, x) in extra.as_object().unwrap() {
            v[k] = x.clone();
        }
        v
    };
    vec![
        base(
            "UserPromptExpansion",
            json!({"command_name": "rca:on", "prompt": "/rca:on", "prompt_id": "p0"}),
        ),
        base(
            "UserPromptSubmit",
            json!({"prompt": "/rca:on", "prompt_id": "p0"}),
        ),
        base(
            "UserPromptSubmit",
            json!({"prompt": "fix the tests", "prompt_id": "p1"}),
        ),
        base(
            "PreToolUse",
            json!({"tool_name": "Edit", "tool_use_id": "t1",
            "tool_input": {"file_path": "/tmp/p/a.rs", "old_string": "a", "new_string": "b"}}),
        ),
        base(
            "PreToolUse",
            json!({"tool_name": "Read", "tool_use_id": "t2",
            "tool_input": {"file_path": "/tmp/p/x.png"}}),
        ),
        base(
            "PermissionRequest",
            json!({"tool_name": "Bash", "tool_input": {"command": "ls"},
            "permission_suggestions": [{"type": "addRules", "rules": []}]}),
        ),
        base(
            "PostToolUse",
            json!({"tool_name": "Bash", "tool_use_id": "t3",
            "tool_input": {"command": "ls"}, "tool_response": {"stdout": "a\nb", "stderr": ""}}),
        ),
        base(
            "PostToolUse",
            json!({"tool_name": "Read", "tool_use_id": "t4",
            "tool_input": {"file_path": "x.png"}, "tool_response": {"type": "image"}}),
        ),
        base(
            "Notification",
            json!({"message": "needs you", "notification_type": "idle_prompt"}),
        ),
        base(
            "Stop",
            json!({"stop_hook_active": false, "last_assistant_message": "done"}),
        ),
        base("SessionEnd", json!({"reason": "exit"})),
        base("SessionStart", json!({"source": "startup"})),
    ]
}

fn key() -> impl Strategy<Value = String> {
    prop_oneof![
        prop::sample::select(vec![
            "session_id",
            "cwd",
            "prompt",
            "prompt_id",
            "command_name",
            "tool_name",
            "tool_input",
            "tool_response",
            "tool_use_id",
            "permission_mode",
            "turn_id",
            "transcript_path",
            "hook_event_name",
            "model",
            "source",
            "reason",
            "message",
            "notification_type",
            "stop_hook_active",
            "last_assistant_message",
            "permission_suggestions",
            "file_path",
            "command",
            "old_string",
            "new_string",
            "edits",
            "content",
            "type",
            "rca_image",
            "rca_omitted",
            "agent_id",
        ])
        .prop_map(str::to_owned),
        "[a-z_]{1,10}",
    ]
}

fn text() -> impl Strategy<Value = String> {
    prop_oneof![
        prop::sample::select(vec![
            "/rca:on",
            "/rca:off",
            "rca:on",
            "rca:off",
            "$rca:on",
            "s1",
            "s2",
            "Bash",
            "Edit",
            "Read",
            "Write",
            "MultiEdit",
            "apply_patch",
            "default",
            "bypassPermissions",
            "plan",
            "acceptEdits",
            "/tmp/p/a.rs",
            "../../etc/x",
            "",
            "image",
            "exit",
            "[rca:on](/x/skills/on/SKILL.md)",
        ])
        .prop_map(str::to_owned),
        "\\PC{0,40}",
    ]
}

fn json() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        any::<i64>().prop_map(Value::from),
        any::<f64>().prop_map(Value::from),
        text().prop_map(Value::String),
    ];
    leaf.prop_recursive(3, 32, 6, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..5).prop_map(Value::Array),
            prop::collection::btree_map(key(), inner, 0..6)
                .prop_map(|m| Value::Object(m.into_iter().collect())),
        ]
    })
}

/// One hook: the agent, a shape to start from (or none), the event (or the shape's own),
/// and changes to the input: a key, then its new value or its removal, at the top level or
/// in `tool_input`.
#[derive(Debug, Clone)]
struct Step {
    codex: bool,
    shape: Option<usize>,
    event: Option<usize>,
    session: usize,
    changes: Vec<(bool, String, Option<Value>)>,
}

fn step() -> impl Strategy<Value = Step> {
    (
        any::<bool>(),
        prop::option::weighted(0.8, 0usize..12),
        prop::option::weighted(0.3, 0usize..EVENTS.len()),
        0usize..3,
        prop::collection::vec((any::<bool>(), key(), prop::option::of(json())), 0..4),
    )
        .prop_map(|(codex, shape, event, session, changes)| Step {
            codex,
            shape,
            event,
            session,
            changes,
        })
}

fn input_of(s: &Step, claude: &[Value]) -> (Agent, String, Value) {
    let agent = if s.codex { Agent::Codex } else { Agent::Claude };
    let mut input = match s.shape {
        Some(i) if s.codex => codex_fixture(CODEX[i % CODEX.len()]),
        Some(i) => claude[i % claude.len()].clone(),
        None => json!({}),
    };
    if let Some(obj) = input.as_object_mut() {
        obj.insert("session_id".into(), json!(["s1", "s2", "s3"][s.session]));
    }
    for (nested, k, v) in &s.changes {
        let target = if *nested {
            match input.get_mut("tool_input") {
                Some(t) => t,
                None => continue,
            }
        } else {
            &mut input
        };
        if let Some(obj) = target.as_object_mut() {
            match v {
                Some(v) => {
                    obj.insert(k.clone(), v.clone());
                }
                None => {
                    obj.remove(k);
                }
            }
        }
    }
    // The transcript and rollout paths are never read here.
    if let Some(obj) = input.as_object_mut()
        && obj.contains_key("transcript_path")
    {
        obj.insert(
            "transcript_path".into(),
            json!("/nonexistent/rollout.jsonl"),
        );
    }
    let event = match s.event {
        Some(i) => EVENTS[i].to_owned(),
        None => input["hook_event_name"]
            .as_str()
            .unwrap_or("Stop")
            .to_owned(),
    };
    (agent, event, input)
}

proptest! {
    #![proptest_config(cases(64))]

    #[test]
    fn any_hook_sequence(steps in prop::collection::vec(step(), 1..10)) {
        let claude = claude_shapes();
        let mut e = engine();
        for s in &steps {
            let (agent, event, input) = input_of(s, &claude);
            let _ = e.transcript_wanted(agent, &event, &input);
            let _ = e.sandbox_wanted(agent, &event, &input);
            let _ = e.base_wanted(agent, &event, &input);
            let _ = Engine::read_check_wanted(&event, &input);
            let _ = e.hook(HookCall {
                agent,
                event,
                input,
                diff: None,
                diff_token: None,
                sandbox: None,
                transcript: None,
                turn_gen: None,
                base: None,
                arrival: None,
            });
        }
    }

    #[test]
    fn arbitrary_hook_input(codex in any::<bool>(), event in 0usize..EVENTS.len(), input in json()) {
        let agent = if codex { Agent::Codex } else { Agent::Claude };
        let mut e = engine();
        let _ = e.hook(HookCall {
            agent,
            event: EVENTS[event].into(),
            input,
            diff: None,
            diff_token: None,
            sandbox: None,
            transcript: None,
            turn_gen: None,
            base: None,
            arrival: None,
        });
    }
}

proptest! {
    #![proptest_config(cases(256))]

    /// The transcript and rollout readers on files of any content, from any offset.
    #[test]
    fn transcripts_and_rollouts(
        lines in prop::collection::vec(prop_oneof![json().prop_map(|v| v.to_string()), "\\PC{0,60}"], 0..8),
        offset in 0u64..400,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        std::fs::write(&path, lines.join("\n")).unwrap();
        let p = path.to_str().unwrap();
        let _ = transcript::read_new_assistant_texts(p, offset);
        let _ = transcript::last_exchange(p);
        let _ = crate::codex::sandbox(p);
    }

    #[test]
    fn prompts_and_turn_contexts(prompt in "\\PC{0,80}", tc in json()) {
        let _ = crate::codex::skill_link(&prompt);
        let _ = crate::codex::skill_link(&format!("[$rca:on]({prompt})"));
        let _ = crate::codex::of_turn_context(&tc);
        let _ = serde_json::from_value::<crate::control::LocalRequest>(tc.clone());
        let _ = crate::launch::is_marked(&prompt);
    }
}
