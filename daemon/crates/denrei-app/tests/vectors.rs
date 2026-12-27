//! The messages of the shared vectors (`protocol/vectors/denrei-1.json`), as the daemon writes them,
//! read as the apps do: both are on this crate for what a message says of sessions and launches.
//! The scenarios say what is made of them; here every field has the name and shape it is sent with.

use denrei_app::{Host, ask};
use serde_json::{Value, json};

const CLAUDE: &str = "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c";
const CODEX: &str = "codex:019b2c4d-0000-7000-8000-000000000002";

fn vector(name: &str) -> Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../protocol/vectors/denrei-1.json"
    );
    let all: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    all["messages"][name].clone()
}

/// An app with one session of each agent, idle.
struct App(Host);

impl App {
    fn new() -> Self {
        let mut app = App(Host::default());
        let mut welcome = vector("welcome_revisions");
        welcome["sessions"] = [CLAUDE, CODEX]
            .map(|id| {
                json!({"id": id, "agent": id.split(':').next(), "cwd": "/w", "surface": "launched",
                    "rc": true, "status": "active", "turn": "idle", "launch": {"id": "l"}})
            })
            .into();
        app.call(json!({"message": welcome}));
        app.call(json!({"message": {"t": "caught_up"}}));
        app
    }

    fn call(&mut self, mut call: Value) -> Value {
        call["now"] = 1_765_700_000_000_i64.into();
        serde_json::from_slice(&self.0.call(&call.to_string()).unwrap()).unwrap()
    }

    /// What the message changed in its session.
    fn told(&mut self, name: &str) -> Value {
        self.call(json!({"message": vector(name)}))["changes"][0].take()
    }

    fn does(&mut self, s: &str, what: &str, with: Value) -> Value {
        self.call(json!({"s": s, "do": {what: with}}))
    }
}

/// Whether `is` has all of `expected`: an object may have more.
fn has(is: &Value, expected: &Value) -> bool {
    match (is, expected) {
        (Value::Object(is), Value::Object(expected)) => expected
            .iter()
            .all(|(key, value)| has(is.get(key).unwrap_or(&Value::Null), value)),
        (Value::Array(is), Value::Array(expected)) => {
            is.len() == expected.len() && is.iter().zip(expected).all(|(is, e)| has(is, e))
        }
        _ => is == expected,
    }
}

#[track_caller]
fn expect(is: &Value, expected: Value) {
    assert!(has(is, &expected), "{is:#}\n\nhas not all of {expected:#}");
}

#[test]
fn sessions() {
    let mut app = App::new();
    let defaults = app.told("session_defaults");
    expect(
        &defaults["set"],
        json!({
            "title": {"text": "write the release notes"}, "last_seq": 12, "last_activity": 1_765_700_000_456_i64,
            "runs": {"model": "claude-opus-5-6", "effort": "high", "mode": "auto"},
            "may": {"launch": "k3v7q2xa", "open_at_mac": false},
            "summary": {"surface": "launched", "queue": 1, "launch": {"held": "released"}},
        }),
    );
    expect(
        &App::new().told("session_restarting")["set"]["summary"]["launch"],
        json!({"held": "daemon", "restarting": true, "restart_reason": "settings",
            "settings": {"model": "opus", "effort": "high", "mode": "plan"}}),
    );
    expect(
        &App::new().told("session_compacting")["set"]["summary"]["launch"],
        json!({"restarting": true, "restart_reason": "compact"}),
    );
    expect(
        &App::new().told("session_archived")["set"]["may"],
        json!({"archived": true}),
    );
    expect(
        &App::new().told("session_at_mac")["set"],
        json!({
            "activity": "waiting_at_mac", "activity_since": 1_765_700_000_000_i64, "may": {"open_at_mac": true},
            "summary": {"launch": {"held": "mac", "mac": {"place": "terminal", "state": "waiting",
                "take_over": true, "hold": "q3ZkX0pXb1mY2tq0b1cJ5g", "remote": true}}},
        }),
    );
    // A subagent asks for something: no turn runs that could be stopped.
    expect(
        &App::new().told("session_running")["set"],
        json!({
            "activity": "approval",
            "summary": {"turn": "awaiting_approval", "aside": true, "turn_at_mac": true,
                "background": [
                    {"id": "a1e745a84c9b23f96", "kind": "subagent", "agent_type": "Explore", "by": "mac"},
                    {"id": "b5k2x9", "kind": "shell", "description": "npm run dev"},
                ],
                "subagents": [{"id": "a1e745a84c9b23f96", "agent_type": "Explore"}]},
        }),
    );
    let mut app = App::new();
    expect(
        &app.told("session_disconnected")["rows"],
        json!([{"add": {"notice": {"text": {"key": "Session ended from %@", "with": ["iPhone"]}}}}]),
    );
}

#[test]
fn launches() {
    let mut app = App::new();
    let mut told = |name| {
        app.call(json!({"message": vector(name)}))["launches"]["launches"]["k3v7q2xa"].take()
    };
    expect(
        &told("launch_updated"),
        json!({
            "agent": "claude", "path": "/Users/u/src/my-repo", "worktree": false, "state": "bound", "device": "iPhone",
            "session": CLAUDE, "attach_hint": "claude --resume b3372839-fda9-47d8-b7f2-3e6aa5b5761c",
            "command_id": "0193b2c4-0000-7000-8000-000000000001",
            "settings": {"model": "opus", "effort": "high", "mode": "plan"},
        }),
    );
    expect(
        &told("launch_failed"),
        json!({"state": "failed", "detail": {"code": "command_not_found", "agent": "codex"}}),
    );
}

#[test]
fn rows() {
    let row = |name| App::new().told(name)["rows"][0]["add"].take();
    let command = "0193b2c4-0000-7000-8000-000000000001";
    expect(
        &row("message_user_device"),
        json!({"id": "13", "command_id": command, "user": {"text": "run the tests", "device": true, "attachments": []}}),
    );
    expect(
        &row("message_user_command"),
        json!({"command_id": command, "command": {"name": "hello", "args": "Carol"}, "user": {"text": "/hello Carol"}}),
    );
    expect(
        &row("message_assistant_files"),
        json!({"assistant": {"final": true, "files": {"seq": 16, "files": [
            {"path": "/Users/u/src/my-repo/reports/november.html", "mime": "text/html", "bytes": 6120},
            {"path": "/Users/u/src/my-repo/reports/chart.png", "mime": "image/png", "bytes": 240_000},
        ]}}}),
    );
    expect(
        &row("command_output"),
        json!({"output": {"name": "context", "title": null, "format": null}}),
    );
    expect(
        &row("command_output_btw"),
        json!({"output": {"name": "btw", "title": "which file holds the config?"}}),
    );
    expect(
        &row("command_output_diff"),
        json!({"output": {"name": "diff", "format": "diff"}}),
    );
    expect(
        &row("notice_compacted"),
        json!({"notice": {"level": "info", "text": {"with": ["27.7k", "6.8k"]}}}),
    );
    expect(
        &row("notice_settings_failed"),
        json!({"notice": {"level": "warn", "text": {"with": ["exit status 1", "claude attach b3372839"]}}}),
    );
    expect(
        &row("prompt_discarded"),
        json!({"notice": {"text": {"key": "Discarded: %@", "with": [{"key": "ended from %@", "with": ["iPhone"]}]}}}),
    );
}

#[test]
fn what_waits_and_what_was_lost() {
    let mut app = App::new();
    let queued = app.told("prompt_queued");
    expect(
        &queued["set"]["pending"],
        json!([{"command_id": "0193b2c4-0000-7000-8000-000000000001", "text": "/review-pr 42", "partial": true,
            "images": 1, "command": {"name": "review-pr", "args": "42"}, "delivery": {"queued": 2}}]),
    );
    // Its code has the words that came with it.
    let why = json!({"text": vector("prompt_queued")["detail"]}).to_string();
    let why: Value = serde_json::from_slice(&ask(why.as_bytes()).unwrap()).unwrap();
    assert_eq!(why["key"], vector("prompt_queued")["reason"]);
    // Delivered, it waits no more.
    assert_eq!(app.told("prompt_delivered")["set"]["pending"], json!([]));
    let mut app = App::new();
    app.call(
        json!({"message": {"t": "event", "s": CLAUDE, "seq": 1, "at": 1, "kind": "tool.started",
        "tool_use_id": "toolu_1", "name": "Bash", "summary": "Bash: ls", "input": {}}}),
    );
    let lost = app.told("tool_lost");
    expect(
        &lost["rows"],
        json!([{"tool": [0, {"ok": null, "untold": true}]}]),
    );
    expect(
        &App::new().told("approval_diff_unavailable")["set"]["approval"],
        json!({"n": 3, "tool": "Write", "options": ["allow", "allow_session", "deny"], "displayable": true,
            "diff_partial": true, "diff_detail": {"code": "diff_unavailable"}, "wait_until": 1_765_700_300_000_i64}),
    );
}

#[test]
fn side_chats() {
    let mut app = App::new();
    let question = "0193b2c4-0000-7000-8000-000000000005";
    expect(
        &app.told("side_asking")["set"]["side"],
        json!([{"id": question, "side": "5f0c1a3e-0000-4000-8000-000000000001", "question": "which test covers this?"}]),
    );
    let state = |changed: Value| changed["set"]["side"][0]["state"].clone();
    assert_eq!(
        state(app.told("side_partial")),
        json!({"asking": "`parses_dates` in"})
    );
    assert_eq!(
        state(app.told("side_answered")),
        json!({"answered": "`parses_dates` in `date.rs`."})
    );
    assert_eq!(app.told("side_cleared")["set"]["side"], json!([]));
    let mut app = App::new();
    app.told("side_asking");
    let failed = state(app.told("side_failed"));
    assert!(failed["failed"].is_object(), "{failed}");
}

#[test]
fn what_an_agent_takes() {
    let catalog = |agent: &str, name: &str| -> Value {
        let question =
            json!({"settings": {"catalog": {"agent": agent, "data": vector(name)["data"]}}});
        serde_json::from_slice(&ask(question.to_string().as_bytes()).unwrap()).unwrap()
    };
    let claude = ["manual", "acceptEdits", "plan", "auto", "dontAsk"];
    expect(
        &catalog("codex", "launch_models_result"),
        json!({"modes": ["manual", "plan", "auto"], "models": [
            {"model": "gpt-5.2-codex", "name": "GPT-5.2-Codex", "default_effort": "medium",
                "efforts": ["low", "medium", "high", "xhigh", "persistent"]},
            {"model": "gpt-5.2", "name": "GPT-5.2", "efforts": ["low", "high"]},
            {"model": "gpt-5.2-mini", "name": "GPT-5.2-Mini", "efforts": []},
        ]}),
    );
    expect(
        &catalog("claude", "launch_models_claude_result"),
        json!({"modes": claude, "models": [{"model": "claude-opus-5-5", "name": "Opus 5.5"}]}),
    );
    // Without a list of modes, as from an older Mac: Claude Code's own.
    expect(
        &catalog("claude", "launch_models_claude_default_result"),
        json!({"modes": claude, "models": [
            {"model": "claude-opus-5-5", "default": true}, {"model": "claude-sonnet-5-5", "older": true},
        ]}),
    );
}

/// What isn't a value of its kind is left out, and the rest is read: a newer Mac may say more.
#[test]
fn what_is_off_is_left_out() {
    let settings = |question: Value| -> Value {
        let question = json!({"settings": question}).to_string();
        serde_json::from_slice(&ask(question.as_bytes()).unwrap()).unwrap()
    };
    let data = json!({
        "permission_modes": ["auto", "bypassPermissions", "--x", "auto"],
        "models": [
            {"model": "a", "name": " ", "default_effort": "max", "efforts": ["low", "BAD", 1, "low"], "default": "yes"},
            {"model": "b", "default": true, "default_effort": "low", "efforts": ["low"]},
            {"model": "-x"}, {"name": "no model"}, "odd", {"model": "a", "name": "again"},
            {"model": "c", "default": true},
        ],
    });
    let catalog = settings(json!({"catalog": {"agent": "codex", "data": data}}));
    expect(
        &catalog,
        json!({"modes": ["auto"], "models": [
            {"model": "a", "name": "a", "default_effort": null, "efforts": ["low"], "default": false},
            {"model": "b", "default": true, "default_effort": "low"},
            {"model": "c", "default": false, "efforts": []},
        ]}),
    );
    let none = settings(json!({"catalog": {"agent": "codex", "data": {"models": "x"}}}));
    assert_eq!((&none["models"], &none["modes"]), (&json!([]), &json!([])));
    expect(
        &settings(
            json!({"defaults": {"model": "claude-opus-5-6", "effort": "Not this", "mode": "auto"}}),
        ),
        json!({"model": "claude-opus-5-6", "effort": null, "mode": "auto"}),
    );

    let mut app = App::new();
    let mut event = |seq: u32, mut event: Value| {
        for (key, value) in [
            ("t", json!("event")),
            ("s", CLAUDE.into()),
            ("seq", seq.into()),
        ] {
            event[key] = value;
        }
        app.call(json!({"message": event}))["changes"][0]["rows"].take()
    };
    let image = json!({"id": "a1", "mime": "image/jpeg", "bytes": 10, "width": 4, "height": 3});
    let said = event(
        1,
        json!({"kind": "message.user", "origin": "device", "text": "", "attachments": [image, {"mime": "x"}]}),
    );
    expect(
        &said,
        json!([{"add": {"user": {"attachments": [{"id": "a1"}]}}}]),
    );
    // A kind it doesn't know, or one without what it is about, shows nothing.
    assert_eq!(
        event(2, json!({"kind": "future.kind", "x": 1})),
        Value::Null
    );
    assert_eq!(
        event(3, json!({"kind": "message.user", "origin": "mac"})),
        Value::Null
    );
    assert_eq!(
        event(4, json!({"kind": "launch.updated", "state": "x"})),
        Value::Null
    );
}

#[test]
fn commands_and_tasks() {
    let mut app = App::new();
    let data = |name| json!({"data": vector(name)["data"]});
    let listed = app.does(CLAUDE, "commands_listed", data("commands_list_result"));
    // The app's own follow those of the Mac.
    let commands = listed["changes"][0]["set"]["commands"].as_array().unwrap();
    expect(
        &commands[..4].into(),
        json!([
            {"name": "compact", "run": "daemon", "hint": "<optional custom summarization instructions>"},
            {"name": "model", "run": "none", "about": {"key": "Only in sessions started from the app"}},
            {"name": "hello", "run": "agent", "about": "Say hello to someone", "tag": {"key": "Project"}},
            {"name": "sub:deep", "run": "none", "tag": "tools", "about": {"key": "Can be run only at the Mac"}},
        ]),
    );
    let n = app.does(CLAUDE, "tasks_opened", json!({}))["answer"].take();
    let mut does = |what: &str, with| {
        app.does(CLAUDE, "tasks", json!({"n": n, "what": {what: with}}))["answer"].take()
    };
    let at = |s: i64| 1_765_700_000_000 + s * 1000;
    expect(
        &does("listed", data("tasks_list_result"))["sheet"]["listed"],
        json!([
            {"id": "b6u4pbyg1", "kind": "command", "state": "running", "name": "Start the dev server",
                "command": "npm run dev", "started_at": at(0), "can_stop": true},
            {"id": "a5e462e0472933f12", "kind": "subagent", "state": "running", "name": "Find the parser",
                "work": [{"with": [12]}, {"with": ["Grep"]}]},
            {"id": "exec-1", "kind": "command", "name": "make watch", "by": "mac"},
            {"id": "402d7b4d", "kind": "schedule", "state": "scheduled", "name": "Check the build",
                "next_at": at(3600), "recurring": true, "cancel": "ask"},
            {"id": "ac5e462e0472933f1", "kind": "subagent", "state": "stopped", "agent_type": "Explore",
                "started_at": at(-1000), "ended_at": at(-940)},
            {"id": "bhxvyhm81", "kind": "command", "state": "failed", "goes": {"with": [101]}},
        ]),
    );
    expect(
        &does("output", data("task_output_result"))["read"]["output"],
        json!({"text": "listening on 3000", "truncated": true, "state": "running"}),
    );
    let asked = does(
        "ask_log",
        json!({"task": "a5e462e0472933f12", "part": "new"}),
    );
    let log = vector("task_log_result")["data"].to_string();
    let read = does("log", json!({"asked": asked["asked"], "data": log}));
    expect(
        &read,
        json!({"read": {"logged": "running"}, "log": {"earlier": true, "then": [
            {"id": "0.0", "at": at(0), "user": {"text": "Find who parses dates"}},
            {"id": "812.0", "tool": {"name": "Edit", "ok": true, "excerpt": "updated",
                "diff": "--- a//r/date.rs\n+++ b//r/date.rs\n@@ -1 +1 @@\n-a\n+b\n"}},
            {"id": "1024.0", "assistant": {"markdown": "`date.rs` does."}},
            {"id": "1390.0", "tool": {"name": "Bash", "ok": null, "input": r#"{"command":"cargo test date"}"#}},
        ]}}),
    );
}
