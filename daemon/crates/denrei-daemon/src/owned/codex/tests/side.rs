//! Side chats of a Codex session: an ephemeral fork of its thread, on a connection of its own.

use super::*;
use denrei_proto::{SidePartial, SideState};

const SIDE: &str = "5f0c1a3e-0000-4000-8000-000000000001";
/// The ephemeral fork of the thread, and a subagent a turn of it starts.
pub(super) const FORK: &str = "019b2c4d-0000-7000-8000-0000000000ff";
pub(super) const KID: &str = "019b2c4d-0000-7000-8000-0000000000fe";

impl Rig {
    fn ask(&self, text: &str) {
        let r = self.command(CommandOp::SideAsk {
            s: SID.into(),
            side: SIDE.into(),
            text: text.into(),
        });
        assert!(r.ok, "{r:?}");
    }

    fn said(&self) -> Vec<(SideState, Option<String>)> {
        lock(&self.engine)
            .events_page(SID, 0)
            .into_iter()
            .filter_map(|ev| match ev.body {
                EventBody::SideUpdated {
                    state,
                    question,
                    answer,
                    reason,
                    ..
                } => Some((state, question.or(answer).or(reason))),
                _ => None,
            })
            .collect()
    }

    /// The question asked last.
    fn last_asked(&self) -> String {
        let evs = lock(&self.engine).events_page(SID, 0);
        let asked = evs.into_iter().rev().find_map(|ev| match ev.body {
            EventBody::SideUpdated {
                state: SideState::Asking,
                command_id,
                ..
            } => Some(command_id),
            _ => None,
        });
        asked.unwrap()
    }

    /// What the launch keeps of what its thread's turns started.
    fn work_kept(&self) -> Vec<crate::store::CodexWork> {
        lock(&self.engine).launch_work(SID)
    }

    async fn until_said(&self, n: usize) -> (SideState, Option<String>) {
        let end = Instant::now() + WAIT;
        while self.said().len() < n {
            assert!(Instant::now() < end, "never said: {:?}", self.said());
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        self.said()[n - 1].clone()
    }
}

impl Server {
    fn on_fork(&self, method: &str, mut p: Value) {
        p["threadId"] = json!(FORK);
        self.note(method, p);
    }

    /// `turn/start` on the fork, answered: the text it was given.
    async fn asked_in(&mut self, turn: &str) -> String {
        let (id, p) = self.call("turn/start").await;
        assert_eq!(p["threadId"], FORK);
        assert_eq!(p["approvalPolicy"], "never");
        assert_eq!(p["permissions"], "denrei-side");
        assert_eq!(p["effort"], "high");
        assert!(p.get("sandboxPolicy").is_none());
        self.reply(&id, json!({"turn": {"id": turn, "status": "inProgress"}}));
        self.on_fork("turn/started", json!({"turn": {"id": turn}}));
        p["input"][0]["text"].as_str().unwrap().to_owned()
    }

    fn says(&self, turn: &str, text: &str) {
        self.on_fork(
            "item/completed",
            json!({"turnId": turn, "item": {"type": "agentMessage", "id": "m", "text": text}}),
        );
        self.on_fork(
            "turn/completed",
            json!({"turn": {"id": turn, "status": "completed"}}),
        );
    }

    /// What is read before the fork: the thread's model and effort, and the configuration of the
    /// app-server, which has the limits and names the MCP servers.
    async fn read_for_fork(&mut self) {
        self.read_with(limits()).await;
    }

    async fn read_with(&mut self, config: Value) {
        let (id, p) = self.call("thread/read").await;
        assert_eq!(p, json!({"threadId": THREAD, "includeTurns": false}));
        self.reply(
            &id,
            json!({"thread": {"id": THREAD, "model": "gpt-test", "reasoningEffort": "high"}}),
        );
        let (id, _) = self.call("config/read").await;
        self.reply(&id, json!({"config": config}));
    }

    /// `thread/fork`, answered with a fork that is limited as asked. What was asked.
    async fn fork_made(&mut self) -> Value {
        let (id, p) = self.call("thread/fork").await;
        assert_eq!(p["threadId"], THREAD);
        self.reply(&id, limited_fork());
        p
    }

    /// What Codex says the fork has on: all it was asked for off but `features`, and MCP servers
    /// with their status.
    async fn has_on(&mut self, features: &[&str], servers: &[(&str, &str)]) {
        let (id, p) = self.call("experimentalFeature/list").await;
        assert_eq!(p["threadId"], FORK);
        let names = p["names"].as_array().unwrap();
        let data: Vec<Value> = names
            .iter()
            .map(|n| json!({"name": n, "enabled": features.contains(&n.as_str().unwrap())}))
            .collect();
        self.reply(&id, json!({"data": data, "nextCursor": null}));
        let (id, _) = self.call("hooks/list").await;
        self.reply(&id, json!({"data": [{"cwd": "/", "hooks": []}]}));
        if !features.is_empty() {
            return;
        }
        let (id, _) = self.call("mcpServerStatus/list").await;
        let data: Vec<Value> = servers
            .iter()
            .map(|(name, status)| json!({"name": name, "runtimeStatus": status}))
            .collect();
        self.reply(&id, json!({"data": data, "nextCursor": null}));
    }

    async fn forked(&mut self) {
        self.read_for_fork().await;
        let p = self.fork_made().await;
        assert_eq!(p["model"], "gpt-test");
        assert_eq!(
            (&p["ephemeral"], &p["excludeTurns"]),
            (&json!(true), &json!(true))
        );
        assert_eq!(p["approvalPolicy"], "never");
        let c = &p["config"];
        assert_eq!(c["mcp_servers"], json!({"od.d name": {"enabled": false}}));
        assert_eq!(
            (&c["web_search"], &c["notify"]),
            (&json!("disabled"), &json!([]))
        );
        for f in ["features.apps", "features.hooks", "features.plugins"] {
            assert_eq!(c[f], false, "{f}");
        }
        assert_eq!(c["agents"]["enabled"], false);
        let profile = &c["permissions"][c["default_permissions"].as_str().unwrap()];
        assert_eq!(profile["network"]["enabled"], false);
        assert_eq!(profile["filesystem"][":root"], "read");
        // Without it, a command the user's rules allow would run outside the sandbox.
        let denies = profile["filesystem"].as_object().unwrap();
        assert!(denies.values().any(|v| v == "deny"), "{denies:?}");
        self.has_on(&[], &[("od.d name", "disabled")]).await;
    }

    /// The look at what commands `thread` has running, answered with `n` of them.
    async fn commands_of(&mut self, thread: &str, n: usize) {
        let (id, p) = self.call("thread/backgroundTerminals/list").await;
        assert_eq!(p["threadId"], thread);
        let data: Vec<Value> = (0..n).map(|i| json!({"itemId": i.to_string()})).collect();
        self.reply(&id, json!({"data": data, "nextCursor": null}));
    }

    /// `turn/interrupt` of `turn` in `thread`, answered, and the turn over.
    async fn interrupted(&mut self, thread: &str, turn: &str) {
        let (id, p) = self.call("turn/interrupt").await;
        assert_eq!(p, json!({"threadId": thread, "turnId": turn}));
        self.reply(&id, json!({}));
        self.note(
            "turn/completed",
            json!({"threadId": thread, "turn": {"id": turn, "status": "interrupted"}}),
        );
    }

    /// The fork's app-server ends: its input closes, with nothing more asked than what runs.
    async fn ended(&mut self) {
        while let Some(text) = tokio::time::timeout(WAIT, self.rx.recv())
            .await
            .expect("it goes on")
        {
            let m: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(m["method"], "thread/backgroundTerminals/list");
            self.reply(&m["id"], json!({"data": []}));
        }
    }

    async fn let_go(&mut self) {
        let (id, p) = self.call("thread/unsubscribe").await;
        assert_eq!(p["threadId"], FORK);
        self.reply(&id, json!({"status": "unsubscribed"}));
    }
}

/// The configuration of a side chat's app-server, as `config/read` gives it.
fn limits() -> Value {
    let features: serde_json::Map<_, _> = crate::side::codex::arguments()
        .windows(2)
        .filter(|w| w[0] == "--disable")
        .map(|w| (w[1].clone(), json!(false)))
        .collect();
    json!({
        "web_search": "disabled", "notify": [], "agents": {"enabled": false, "max_depth": null},
        "default_permissions": "denrei-side", "features": features,
        "permissions": {"denrei-side": {
            "filesystem": {"glob_scan_max_depth": null, ":root": "read",
                "/private/var/empty/denrei-side": "deny"},
            "network": {"enabled": false, "mode": null}}},
        "mcp_servers": {"od.d name": {"command": "x"}},
    })
}

fn limited_fork() -> Value {
    json!({"thread": {"id": FORK, "ephemeral": true}, "approvalPolicy": "never",
        "sandbox": {"type": "readOnly", "networkAccess": false},
        "activePermissionProfile": {"id": "denrei-side", "extends": null}})
}

#[tokio::test]
async fn a_side_chat_doesnt_read_what_the_users_own_profile_denies() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let _main = rig.running("build it", "t1").await;
    let mut config = limits();
    config["permissions"]["base"] = json!({"extends": ":workspace",
        "filesystem": {"~/.aws": "deny", "~/out": "write"}});
    config["permissions"]["mine"] = json!({"extends": "base", "network": {"enabled": true},
        "filesystem": {"glob_scan_max_depth": 3, ":workspace_roots": {".": "write", "**/*.env": "deny"}}});
    let layers = json!([
        {"name": {"type": "sessionFlags"}, "config": {"default_permissions": "denrei-side"}},
        {"name": {"type": "project"}, "config": {}},
        {"name": {"type": "user"}, "config": {"default_permissions": "mine"}},
    ]);
    rig.ask("what now?");
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    let (id, _) = c.call("thread/read").await;
    c.reply(&id, json!({"thread": {"id": THREAD, "model": "gpt-test"}}));
    let (id, p) = c.call("config/read").await;
    assert_eq!(p["includeLayers"], true);
    c.reply(&id, json!({"config": config, "layers": layers}));
    let p = c.fork_made().await;
    let profile = &p["config"]["permissions"]["denrei-side"];
    assert_eq!(profile["network"]["enabled"], false);
    assert_eq!(
        profile["filesystem"],
        json!({":root": "read", "/private/var/empty/denrei-side": "deny", "~/.aws": "deny",
            "~/out": "read", "glob_scan_max_depth": 3,
            ":workspace_roots": {".": "read", "**/*.env": "deny"}})
    );
    rig.driver.abort();
}

#[tokio::test]
async fn a_side_question_is_answered_on_a_fork_as_it_is_written() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (main, _) = rig.running("build it", "t1").await;
    let mut partials = lock(&rig.engine).subscribe_side();
    rig.ask("what runs?");
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    c.forked().await;
    let text = c.asked_in("s1").await;
    assert!(text.starts_with("This is a side chat"), "{text}");
    assert!(text.ends_with("\n\nwhat runs?"), "{text}");
    let delta = |item: &str, text: &str| {
        c.on_fork(
            "item/agentMessage/delta",
            json!({"turnId": "s1", "itemId": item, "delta": text}),
        );
    };
    // What it says on the way isn't the answer, and its last word waits.
    delta("m0", "Let me look.\n");
    delta("m1", "It builds, with ghp_abcdefghijklmnopq");
    let shown: SidePartial = tokio::time::timeout(WAIT, partials.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (shown.side.as_str(), shown.text.as_str()),
        (SIDE, "It builds, with ")
    );
    // Nothing of a side chat asks anyone, and no other turn runs in it.
    c.ask(
        9,
        "item/commandExecution/requestApproval",
        json!({"threadId": FORK, "turnId": "s1"}),
    );
    c.error(9).await;
    c.on_fork("turn/started", json!({"turn": {"id": "goal"}}));
    c.interrupted(FORK, "goal").await;
    c.says("s1", "It builds, with ghp_abcdefghijklmnopqrstuvwxyz0123");
    assert_eq!(
        rig.until_said(2).await,
        (
            SideState::Answered,
            Some("It builds, with [REDACTED]".into())
        )
    );
    assert_eq!(
        lock(&rig.engine).session_approvals(SID),
        0,
        "an approval was shown"
    );
    c.commands_of(FORK, 0).await;
    // The next one goes to the same fork.
    rig.ask("why?");
    assert_eq!(c.asked_in("s2").await, "why?");
    c.says("s2", "To test it.");
    rig.until_said(4).await;
    c.commands_of(FORK, 0).await;
    // Once the conversation has gone on, to a new one, which is told of both.
    main.reply_text("t1", "Built.");
    main.completed("t1");
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    rig.ask("and?");
    c.ended().await;
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    c.forked().await;
    let text = c.asked_in("s3").await;
    assert!(
        text.contains("Q: why?\nA: To test it.\n\nThe question now:\n\nand?"),
        "{text}"
    );
    c.says("s3", "Done.");
    rig.until_said(6).await;
    rig.driver.abort();
}

#[tokio::test]
async fn a_question_given_up_leaves_nothing_running() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let _main = rig.running("build it", "t1").await;
    rig.ask("a long story?");
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    c.forked().await;
    c.asked_in("s1").await;
    // A subagent of its turn's runs a turn and a command (it is to have none); another client's
    // thread starts a turn too.
    for (thread, turn, root) in [(KID, "k1", "s1"), ("another", "x1", "x0")] {
        c.note(
            "turn/started",
            json!({"threadId": thread, "turn": {"id": turn, "rootTurnId": root}}),
        );
    }
    assert!(
        rig.command(CommandOp::SideCancel {
            s: SID.into(),
            side: SIDE.into(),
            asked: rig.last_asked(),
        })
        .ok
    );
    assert_eq!(rig.said().last().unwrap().0, SideState::Cancelled);
    let mut ended = Vec::new();
    for _ in 0..2 {
        let (id, p) = c.call("turn/interrupt").await;
        c.reply(&id, json!({}));
        c.note(
            "turn/completed",
            json!({"threadId": p["threadId"], "turn": {"id": p["turnId"], "status": "interrupted"}}),
        );
        ended.push(p["turnId"].as_str().unwrap().to_owned());
    }
    ended.sort();
    assert_eq!(ended, ["k1", "s1"]);
    c.commands_of(KID, 1).await;
    let (id, p) = c.call("thread/backgroundTerminals/clean").await;
    assert_eq!(p["threadId"], KID);
    c.reply(&id, json!({}));
    c.commands_of(FORK, 0).await;
    // Looked at again until nothing is left.
    c.commands_of(KID, 0).await;
    c.commands_of(FORK, 0).await;
    assert_eq!(rig.turn(), TurnState::Running);
    // The fork answers the next one.
    rig.ask("a short one?");
    assert_eq!(c.asked_in("s2").await, "a short one?");
    c.says("s2", "Yes.");
    rig.until_said(4).await;
    rig.driver.abort();
}

/// End while an answer is on its way: the side chat ends with the session, and End neither
/// waits for it nor finds it among what the session left.
#[tokio::test]
async fn end_ends_the_side_chat_too() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut main, p) = rig.running("build it", "t1").await;
    let mut events = lock(&rig.engine).subscribe();
    rig.ask("what runs?");
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    c.forked().await;
    rig.runs("t1", p["clientUserMessageId"].clone());
    c.asked_in("s1").await;
    // A command of the side chat's isn't the session's: it isn't in what the launch keeps.
    c.on_fork(
        "item/started",
        json!({"turnId": "s1", "item": {"type": "commandExecution", "id": "side-command",
            "command": "cat x", "source": "unifiedExecStartup", "status": "inProgress"}}),
    );
    end(&rig);
    assert_eq!(
        rig.said().last().unwrap(),
        &(
            SideState::Failed,
            Some(Text::session_ending().english().to_owned())
        )
    );
    c.interrupted(FORK, "s1").await;
    c.commands_of(FORK, 0).await;
    c.ended().await;
    rig.until_ended().await;
    assert_eq!(rig.work().ended, ["t1"]);
    assert!(rig.work_kept().is_empty());
    main.call("thread/unsubscribe").await;
    let evs = drain(&mut events);
    for code in [
        "launch.stop_failed",
        "session.left_at_mac",
        "turn.stop_failed",
    ] {
        assert!(notices(&evs, code).is_empty(), "{evs:?}");
    }
    rig.driver.abort();
}

/// A side chat has a thread of its own: the session's is let go of when idle all the same.
#[tokio::test]
async fn a_side_question_doesnt_keep_the_thread() {
    let mut rig = Rig::new(Duration::from_millis(200));
    let (mut main, _) = rig.running("build it", "t1").await;
    main.completed("t1");
    rig.ask("slow?");
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    c.forked().await;
    c.asked_in("s1").await;
    main.call("thread/unsubscribe").await;
    c.says("s1", "Yes.");
    rig.until_said(2).await;
    rig.driver.abort();
}

#[tokio::test]
async fn a_failed_turn_and_a_lost_connection_say_why() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let _main = rig.running("build it", "t1").await;
    rig.ask("one?");
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    c.forked().await;
    c.asked_in("s1").await;
    c.on_fork(
        "turn/completed",
        json!({"turn": {"id": "s1", "status": "failed", "error": {"message": "usage limit"}}}),
    );
    assert_eq!(
        rig.until_said(2).await,
        (SideState::Failed, Some("usage limit".into()))
    );
    c.commands_of(FORK, 0).await;
    rig.ask("two?");
    c.asked_in("s2").await;
    drop(c);
    let (state, why) = rig.until_said(4).await;
    assert_eq!(state, SideState::Failed);
    assert_eq!(
        why,
        Some(Text::codex_connection_lost().english().to_owned())
    );
    // The next question gets a fork of its own.
    rig.ask("three?");
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    c.forked().await;
    c.asked_in("s3").await;
    c.says("s3", "Yes.");
    rig.until_said(6).await;
    c.commands_of(FORK, 0).await;
    // Lost with nothing running: nothing is asked for it.
    drop(c);
    assert!(
        tokio::time::timeout(Duration::from_millis(300), rig.conns.recv())
            .await
            .is_err()
    );
    rig.driver.abort();
}

#[tokio::test]
async fn a_conversation_with_nothing_said_yet_is_no_error() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let _main = rig.running("build it", "t1").await;
    rig.ask("hello?");
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    c.read_for_fork().await;
    let (id, forked) = c.call("thread/fork").await;
    c.fail(&id, "no rollout found for thread id x");
    let (id, p) = c.call("thread/start").await;
    // Limited as a fork is.
    assert_eq!(p["config"], forked["config"]);
    assert_eq!(p["ephemeral"], true);
    c.reply(&id, limited_fork());
    c.has_on(&[], &[("od.d name", "disabled")]).await;
    c.asked_in("s1").await;
    c.says("s1", "Hello.");
    assert_eq!(
        rig.until_said(2).await,
        (SideState::Answered, Some("Hello.".into()))
    );
    rig.driver.abort();
}

/// A fork that has more than commands in its sandbox, or may have, is asked nothing.
#[tokio::test]
async fn nothing_is_asked_of_a_fork_that_isnt_limited() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let _main = rig.running("build it", "t1").await;
    let not = Text::side_not_limited().english().to_owned();
    let mut n = 0;
    let mut wrong: Vec<Value> = Vec::new();
    for (key, value) in [
        ("sandbox", json!({"type": "workspaceWrite"})),
        ("approvalPolicy", json!("on-request")),
        ("activePermissionProfile", json!(null)),
    ] {
        let mut fork = limited_fork();
        fork[key] = value;
        wrong.push(fork);
    }
    let mut wrong = wrong.into_iter();
    for case in 0..6 {
        rig.ask("what now?");
        let mut c = rig.conn().await;
        c.hello("0.180.0").await;
        c.read_for_fork().await;
        match case {
            0..3 => {
                let (id, _) = c.call("thread/fork").await;
                c.reply(&id, wrong.next().unwrap());
            }
            3 => {
                let (id, _) = c.call("thread/fork").await;
                c.fail(&id, "failed to load configuration: not allowed here");
            }
            // A feature an administrator requires.
            4 => {
                c.fork_made().await;
                c.has_on(&["hooks"], &[]).await;
            }
            // An MCP server that stays on, also once it is turned off by its name.
            _ => {
                c.fork_made().await;
                c.has_on(&[], &[("od.d name", "disabled"), ("late", "notStarted")])
                    .await;
                c.let_go().await;
                let p = c.fork_made().await;
                assert_eq!(
                    p["config"]["mcp_servers"],
                    json!({"od.d name": {"enabled": false}, "late": {"enabled": false}})
                );
                c.has_on(&[], &[("od.d name", "disabled"), ("late", "connected")])
                    .await;
                c.let_go().await;
            }
        }
        n += 2;
        assert_eq!(
            rig.until_said(n).await,
            (SideState::Failed, Some(not.clone())),
            "{case}"
        );
        assert!(!c.asked("turn/start"), "{case}");
    }
    // What the app-server's configuration doesn't say, or says otherwise, isn't taken for so.
    for (at, value) in [
        ("/web_search", json!("live")),
        ("/web_search", json!(null)),
        ("/notify", json!(["program"])),
        ("/notify", json!(null)),
        ("/agents/enabled", json!(true)),
        ("/default_permissions", json!(":workspace")),
        (
            "/permissions/denrei-side/filesystem/~1private~1var~1empty~1denrei-side",
            json!(null),
        ),
        ("/permissions/denrei-side/filesystem/:root", json!("write")),
        ("/permissions/denrei-side/network/enabled", json!(null)),
        ("/features/hooks", json!(true)),
        ("/features/apps", json!(null)),
        ("", json!({})),
    ] {
        let mut config = limits();
        *config.pointer_mut(at).unwrap() = value;
        rig.ask("what now?");
        let mut c = rig.conn().await;
        c.hello("0.180.0").await;
        c.read_with(config).await;
        n += 2;
        assert_eq!(
            rig.until_said(n).await,
            (SideState::Failed, Some(not.clone())),
            "{at}"
        );
        assert!(!c.asked("thread/fork"), "{at}");
    }
    // Nor is what isn't listed for the fork: a feature, a hook, an MCP server.
    let feature = json!([{"name": "apps", "enabled": false}]);
    for (features, hooks) in [(Some(feature), None), (None, Some(json!([]))), (None, None)] {
        rig.ask("what now?");
        let mut c = rig.conn().await;
        c.hello("0.180.0").await;
        c.read_for_fork().await;
        c.fork_made().await;
        let all = limits()["features"].as_object().unwrap().clone();
        let all: Vec<Value> = all
            .iter()
            .map(|(name, on)| json!({"name": name, "enabled": on}))
            .collect();
        let (id, _) = c.call("experimentalFeature/list").await;
        c.reply(&id, json!({"data": features.unwrap_or(json!(all))}));
        let (id, _) = c.call("hooks/list").await;
        let none = json!([{"cwd": "/", "hooks": []}]);
        c.reply(&id, json!({"data": hooks.unwrap_or(none)}));
        let next = tokio::time::timeout(Duration::from_millis(300), c.rx.recv()).await;
        if let Ok(Some(text)) = next {
            let m: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(m["method"], "mcpServerStatus/list");
            c.reply(&m["id"], json!({"data": []}));
        }
        n += 2;
        assert_eq!(
            rig.until_said(n).await,
            (SideState::Failed, Some(not.clone()))
        );
        assert!(!c.asked("turn/start"));
    }
    rig.driver.abort();
}

/// An item of a tool that is to be off ends the question: what it was for isn't waited for.
#[tokio::test]
async fn a_tool_that_is_to_be_off_ends_the_question() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let _main = rig.running("build it", "t1").await;
    rig.ask("look it up?");
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    c.forked().await;
    c.asked_in("s1").await;
    c.on_fork(
        "item/started",
        json!({"turnId": "s1", "item": {"type": "mcpToolCall", "id": "i"}}),
    );
    assert_eq!(rig.until_said(2).await.0, SideState::Failed);
    // The fork goes, and its app-server with all it runs; the next question gets another.
    c.ended().await;
    rig.ask("and now?");
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    c.forked().await;
    c.asked_in("s2").await;
    c.says("s2", "Yes.");
    rig.until_said(4).await;
    c.commands_of(FORK, 0).await;
    // So it does when that comes between two questions.
    c.on_fork("hook/started", json!({"turnId": null, "run": {}}));
    rig.ask("and then?");
    c.ended().await;
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    c.forked().await;
    rig.driver.abort();
}

/// A fork that has answered enough, or whose prompt has grown, isn't asked again.
#[tokio::test]
async fn a_fork_that_has_grown_is_replaced() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let _main = rig.running("build it", "t1").await;
    rig.ask("one?");
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    c.forked().await;
    for (turn, tokens) in [("s1", 14_000), ("s2", 65_000)] {
        c.asked_in(turn).await;
        c.on_fork(
            "thread/tokenUsage/updated",
            json!({"turnId": turn, "tokenUsage": {"last": {"inputTokens": tokens}}}),
        );
        c.says(turn, "Yes.");
        c.commands_of(FORK, 0).await;
        rig.ask("more?");
    }
    c.ended().await;
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    c.forked().await;
    let text = c.asked_in("s3").await;
    assert!(text.contains("Q: one?\nA: Yes."), "{text}");
    rig.driver.abort();
}

/// Two sessions' side chats with one id are two; nothing of one is told to the other.
#[tokio::test]
async fn a_side_chat_is_its_sessions() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let _main = rig.running("build it", "t1").await;
    let chat = |sid: &str| crate::side::Chat::Side {
        sid: sid.into(),
        side: SIDE.into(),
    };
    assert_ne!(chat("codex:a"), chat("codex:b"));
    rig.ask("one?");
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    c.forked().await;
    c.asked_in("s1").await;
    // `/btw` has a fork of its own, though it is named as the side chat is.
    let r = lock(&rig.engine).command(
        "phone",
        &Command {
            command_id: SIDE.into(),
            ..cmd(CommandOp::SessionCommand {
                s: SID.into(),
                name: "btw".into(),
                args: Some("two?".into()),
            })
        },
    );
    assert!(r.ok, "{r:?}");
    let mut other = rig.conn().await;
    other.hello("0.180.0").await;
    other.forked().await;
    assert!(other.asked_in("b1").await.ends_with("two?"));
    other.says("b1", "2");
    other.commands_of(FORK, 0).await;
    other.ended().await;
    c.says("s1", "1");
    assert_eq!(
        rig.until_said(2).await,
        (SideState::Answered, Some("1".into()))
    );
    rig.driver.abort();
}

/// A question that reaches a side chat's task as that ends is given back, not lost; one given
/// up by then isn't.
#[tokio::test]
async fn a_question_that_comes_as_the_task_ends_is_given_back() {
    let rig = Rig::new(Duration::from_secs(600));
    let ask = |id: &str, chat: crate::side::Chat| crate::side::Ask {
        command_id: id.into(),
        sid: SID.into(),
        chat,
        agent: Agent::Codex,
        conversation: THREAD.into(),
        // Not there: the first question fails at once, and the task ends after it.
        cwd: "/nowhere/at/all".into(),
        dir: None,
        question: "q".into(),
        history: vec![],
        run: None,
        moved: 0,
    };
    let once = |id: &str| crate::side::Chat::Once(id.into());
    let (tx, rx) = mpsc::unbounded_channel();
    for id in ["a", "b", "c"] {
        let say = crate::side::codex::Say::Ask(Box::new(ask(id, once("a"))));
        assert!(tx.send(say).is_ok());
    }
    let cancel = crate::side::codex::Say::Cancel {
        command_id: "b".into(),
    };
    assert!(tx.send(cancel).is_ok());
    let left = crate::side::codex::chat(rig.engine.clone(), rig.fake.clone(), rx).await;
    let ids: Vec<_> = left.iter().map(|a| a.command_id.as_str()).collect();
    assert_eq!(ids, ["c"]);
    rig.driver.abort();
}

/// Whatever becomes of who was to answer it, a question doesn't stay on its way.
#[tokio::test]
async fn a_question_nobody_answers_expires() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let _main = rig.running("build it", "t1").await;
    rig.ask("hello?");
    let id = rig.last_asked();
    lock(&rig.engine).side_expired(&id);
    assert_eq!(
        rig.said().last().unwrap(),
        &(
            SideState::Failed,
            Some(Text::command_slow().english().to_owned())
        )
    );
    // What still comes of it is past.
    lock(&rig.engine).side_done(&id, Ok("late".into()));
    assert_eq!(rig.said().len(), 2);
    rig.driver.abort();
}

/// The daemon stops while Codex hasn't answered the start of a turn: the app-server the turn
/// would run on ends all the same.
#[tokio::test]
async fn a_stop_of_the_daemon_ends_a_question_being_started() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let _main = rig.running("build it", "t1").await;
    rig.ask("what now?");
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    c.forked().await;
    c.call("turn/start").await;
    lock(&rig.engine).stop_side_runner();
    let end = Instant::now() + Duration::from_secs(3);
    while c.rx.recv().await.is_some() {
        assert!(Instant::now() < end, "it goes on");
    }
    assert!(Instant::now() < end, "it took too long");
    rig.driver.abort();
}
