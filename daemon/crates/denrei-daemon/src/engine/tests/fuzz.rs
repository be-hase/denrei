//! Property tests of hook input handling (docs/spec/06-security.md#fuzzing): sequences of
//! hooks from both agents, made from the recorded Codex inputs and Claude-shaped ones with
//! keys removed, replaced or added, and from arbitrary JSON. Whatever the input, the
//! engine never panics, and the readers of transcripts, rollouts and prompts don't either.
//!
//! The engine doesn't read files here: the transcript reads it asks for are left out (as
//! when they don't finish in time), a Codex sandbox it asks for reads as safe (so Codex
//! sessions get turned on), and the parsers of the files' contents are run apart, on
//! temporary files. `PROPTEST_CASES` runs more cases.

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
            json!({"command_name": "denrei:on", "prompt": "/denrei:on", "prompt_id": "p0"}),
        ),
        base(
            "UserPromptSubmit",
            json!({"prompt": "/denrei:on", "prompt_id": "p0"}),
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
            "denrei_image",
            "denrei_omitted",
            "agent_id",
        ])
        .prop_map(str::to_owned),
        "[a-z_]{1,10}",
    ]
}

fn text() -> impl Strategy<Value = String> {
    prop_oneof![
        prop::sample::select(vec![
            "/denrei:on",
            "/denrei:off",
            "denrei:on",
            "denrei:off",
            "$denrei:on",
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
            "[denrei:on](/x/skills/on/SKILL.md)",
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

/// A `turn_context` payload with the sandbox settings the reader looks at, in their shapes
/// or not, and arbitrary values among them.
fn turn_context() -> impl Strategy<Value = Value> {
    let kind = prop_oneof![
        prop::sample::select(vec![
            "danger-full-access",
            "workspace-write",
            "read-only",
            "disabled",
            "restricted",
            "unrestricted",
            "special",
            "path",
        ])
        .prop_map(|t| json!(t)),
        json(),
    ];
    let entry = (
        prop::sample::select(vec!["write", "read", "none", "deny", "x"]),
        prop::sample::select(vec![
            "root",
            "current_working_directory",
            "project_roots",
            "tmpdir",
        ]),
        prop::sample::select(vec!["special", "path"]),
        text(),
    )
        .prop_map(|(access, special, kind, path)| {
            if kind == "special" {
                json!({"access": access, "path": {"type": "special", "value": {"kind": special}}})
            } else {
                json!({"access": access, "path": {"type": "path", "path": path}})
            }
        });
    (
        prop::option::of(kind.clone()),
        prop::option::of(kind.clone()),
        prop::option::of(kind),
        prop::collection::vec(prop_oneof![entry, json()], 0..4),
        prop::option::of(text()),
    )
        .prop_map(|(policy, profile, fs, entries, cwd)| {
            let mut tc = json!({});
            if let Some(p) = policy {
                tc["sandbox_policy"] = json!({"type": p});
            }
            if let Some(p) = profile {
                tc["permission_profile"] = json!({"type": p,
                    "file_system": {"type": fs.clone().unwrap_or(json!("restricted")), "entries": entries.clone()}});
            }
            if let Some(f) = fs {
                tc["file_system_sandbox_policy"] = json!({"kind": f, "entries": entries});
            }
            if let Some(c) = cwd {
                tc["cwd"] = json!(c);
            }
            tc
        })
}

/// A transcript or rollout record of a shape the readers look for, with arbitrary values.
fn record() -> impl Strategy<Value = String> {
    (0u8..6, json(), text(), turn_context()).prop_map(|(kind, v, t, tc)| {
        match kind {
            0 => json!({"type": "assistant", "message": {"content": [{"type": "text", "text": t}, v]}}),
            1 => json!({"type": "user", "message": {"content": v}}),
            2 => json!({"type": "response_item", "payload": {"type": "message", "role": "assistant",
                "content": [{"type": "output_text", "text": t}, v]}}),
            3 => json!({"type": "turn_context", "payload": v}),
            4 => json!({"type": "turn_context", "payload": tc}),
            _ => json!({"type": "assistant", "message": v}),
        }
        .to_string()
    })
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
            let sandbox = e
                .sandbox_wanted(agent, &event, &input)
                .map(|path| (path, crate::codex::Sandbox::Safe));
            let _ = e.base_wanted(agent, &event, &input);
            let _ = Engine::read_check_wanted(&event, &input);
            let _ = e.hook(HookCall {
                agent,
                event,
                input,
                diff: None,
                diff_token: None,
                sandbox,
                transcript: None,
                turn_gen: None,
                base: None,
                arrival: None,
                owned: false,
            });
        }
    }

    #[test]
    fn arbitrary_hook_input(
        codex in any::<bool>(),
        event in 0usize..EVENTS.len(),
        mut input in json(),
        session in prop::option::of(prop::sample::select(vec!["s1", "s2"])),
    ) {
        let agent = if codex { Agent::Codex } else { Agent::Claude };
        // Mostly with a valid session id, so the input gets past it.
        if let (Some(sid), Some(obj)) = (session, input.as_object_mut()) {
            obj.insert("session_id".into(), json!(sid));
        }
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
            owned: false,
        });
    }
}

proptest! {
    #![proptest_config(cases(256))]

    /// The transcript and rollout readers on files of any content, from any offset: records
    /// of the shapes they look for (Claude's assistant and user messages, Codex's response
    /// items and `turn_context`) with arbitrary values in them, and arbitrary lines. Offsets
    /// fall at line boundaries and inside lines.
    #[test]
    fn transcripts_and_rollouts(
        lines in prop::collection::vec(prop_oneof![
            3 => record(),
            1 => json().prop_map(|v| v.to_string()),
            1 => "\\PC{0,60}",
        ], 0..8),
        at_line in any::<usize>(),
        within in 0u64..40,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        let text = lines.join("\n");
        std::fs::write(&path, &text).unwrap();
        let p = path.to_str().unwrap();
        let starts: Vec<u64> = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(i, _)| i as u64 + 1))
            .collect();
        let offset = starts[at_line % starts.len()] + within % 3;
        let (_, end) = transcript::read_new_assistant_texts(p, offset);
        prop_assert!(end <= text.len() as u64 || end == offset);
        let _ = transcript::read_new_assistant_texts(p, starts[at_line % starts.len()]);
        let _ = transcript::last_exchange(p);
        let _ = crate::codex::sandbox(p);
    }

    #[test]
    fn prompts_and_turn_contexts(
        prompt in "\\PC{0,80}",
        tc in prop_oneof![json(), turn_context()],
        kind in prop::sample::select(vec![
            "hook", "cli", "app", "client", "ack", "pair", "pair_confirm", "x",
        ]),
        agent in prop::sample::select(vec!["claude", "codex", "x"]),
    ) {
        let _ = crate::codex::skill_link(&prompt);
        let _ = crate::codex::skill_link(&format!("[$denrei:on]({prompt})"));
        let _ = crate::codex::of_turn_context(&tc);
        let _ = serde_json::from_value::<crate::control::LocalRequest>(tc.clone());
        // The request kinds the control socket takes, with arbitrary fields.
        let mut req = json!({"type": kind, "agent": agent, "event": "Stop", "input": {},
            "cmd": "status", "promptId": "p0", "ok": true});
        if let (Some(obj), Some(extra)) = (req.as_object_mut(), tc.as_object()) {
            for (k, v) in extra {
                obj.insert(k.clone(), v.clone());
            }
        }
        let _ = serde_json::from_value::<crate::control::LocalRequest>(req);
        let _ = crate::launch::is_marked(&prompt);
    }
}

/// The sequences reach a Codex session that is on: its `denrei:on` prompt, with the sandbox
/// read as safe, turns it on.
#[test]
fn a_codex_session_gets_turned_on() {
    let claude = claude_shapes();
    let mut e = engine();
    let on = Step {
        codex: true,
        shape: Some(
            CODEX
                .iter()
                .position(|n| *n == "user_prompt_submit_on")
                .unwrap(),
        ),
        event: None,
        session: 0,
        changes: Vec::new(),
    };
    let (agent, event, input) = input_of(&on, &claude);
    let sandbox = e
        .sandbox_wanted(agent, &event, &input)
        .map(|path| (path, crate::codex::Sandbox::Safe));
    assert!(sandbox.is_some());
    let _ = e.hook(HookCall {
        agent,
        event,
        input,
        diff: None,
        diff_token: None,
        sandbox,
        transcript: None,
        turn_gen: None,
        base: None,
        arrival: None,
        owned: false,
    });
    assert!(e.session("codex:s1").is_some_and(|s| s.rc));
}
