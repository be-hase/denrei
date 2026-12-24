//! What a thread runs beside its turns: a Stop leaves it, and a device looks at it and ends it.

use denrei_proto::{TaskInfo, TaskLog, TaskOutput, TasksList};

use super::*;

async fn ask(rig: &Rig, op: CommandOp) -> CommandResult {
    let id = uuid::Uuid::now_v7().to_string();
    tokio::time::timeout(WAIT, crate::tasks::command(&rig.engine, &id, &op))
        .await
        .expect("no answer")
}

async fn list(rig: &Rig) -> Vec<TaskInfo> {
    let r = ask(rig, CommandOp::TasksList { s: SID.into() }).await;
    assert!(r.ok, "{r:?}");
    serde_json::from_value::<TasksList>(r.data.unwrap())
        .unwrap()
        .tasks
}

/// Each task's id and state.
async fn states(rig: &Rig) -> Vec<(String, String)> {
    let all = list(rig).await;
    all.into_iter().map(|t| (t.id, t.state)).collect()
}

async fn output(rig: &Rig, id: &str) -> TaskOutput {
    let r = ask(
        rig,
        CommandOp::TaskOutput {
            s: SID.into(),
            task: id.into(),
        },
    )
    .await;
    assert!(r.ok, "{r:?}");
    serde_json::from_value(r.data.unwrap()).unwrap()
}

async fn stop_task(rig: &Rig, id: Option<&str>, mac: bool) -> CommandResult {
    ask(
        rig,
        CommandOp::TaskStop {
            s: SID.into(),
            task: id.map(str::to_owned),
            mac,
        },
    )
    .await
}

fn wrote(rig: &Rig, item: &str, text: &str) {
    rig.work().tell(
        "item/commandExecution/outputDelta",
        json!({"threadId": THREAD, "turnId": "t1", "itemId": item, "delta": text}),
    );
}

/// Codex handed the turn what its calls gave: a command that runs on is in the background.
fn yielded(rig: &Rig, turn: &str) {
    rig.work().tell(
        "thread/tokenUsage/updated",
        json!({"threadId": THREAD, "turnId": turn, "tokenUsage": {}}),
    );
}

fn stop(rig: &Rig) {
    let r = rig.command(CommandOp::TurnStop {
        s: SID.into(),
        generation: None,
    });
    assert!(r.ok, "{r:?}");
}

/// Stop ends the turn and the command it was waiting for. What it has in the background goes on,
/// a server and a subagent of that turn's own included, and is shown.
#[tokio::test]
async fn stop_ends_the_turn_and_leaves_what_is_in_the_background() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("first", "t1").await;
    rig.command_runs("t1", "server");
    c.completed("t1");
    rig.until_background(1).await;
    rig.send("second");
    let p = c.turn("t2").await;
    rig.runs("t2", p["clientUserMessageId"].clone());
    c.note(
        "item/completed",
        json!({"threadId": THREAD, "turnId": "t2", "item": {"type": "userMessage", "id": "u2",
            "clientId": p["clientUserMessageId"], "content": [{"type": "text", "text": "second"}]}}),
    );
    rig.command_runs("t2", "dev");
    rig.subagent_runs("t2", "kid");
    // Still waited for: not in the background yet.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(lock(&rig.engine).session(SID).unwrap().background.len(), 1);
    yielded(&rig, "t2");
    rig.until_background(3).await;
    rig.command_runs("t2", "test");
    let mut events = lock(&rig.engine).subscribe();
    stop(&rig);
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    let end_at = Instant::now() + WAIT;
    while rig.work().ended.len() < 2 {
        assert!(Instant::now() < end_at, "{:?}", rig.work().ended);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(rig.work().ended, ["t2", "test"]);
    assert!(states(&rig).await.iter().all(|t| t.0 != "test"));
    let s = lock(&rig.engine).session(SID).unwrap();
    let mut shown: Vec<&str> = s.background.iter().map(|t| t.id.as_str()).collect();
    shown.sort_unstable();
    assert_eq!(shown, ["dev", "kid", "server"]);
    let evs = drain(&mut events);
    for code in ["turn.stop_failed", "background.done"] {
        assert!(notices(&evs, code).is_empty(), "{evs:?}");
    }
    // What was left runs at no turn's cost: a device ends all of it at once.
    assert!(stop_task(&rig, None, false).await.ok);
    rig.until_background(0).await;
    let mut ended = rig.work().ended.clone();
    ended.sort_unstable();
    assert_eq!(ended, ["dev", "kid", "kid-turn", "server", "t2", "test"]);
    let left = states(&rig).await;
    assert!(left.iter().all(|t| t.1 == "stopped"), "{left:?}");
    rig.driver.abort();
}

/// A command's output is read as it runs, and kept, with how it ended, once it has.
#[tokio::test]
async fn a_commands_output_is_shown_while_it_runs_and_after() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    rig.command_runs("t1", "server");
    wrote(&rig, "server", "\u{1b}[32mlistening\u{1b}[0m\r\n");
    rig.command_runs("t1", "broken");
    c.completed("t1");
    rig.until_background(2).await;
    let all = list(&rig).await;
    assert_eq!(
        all.iter()
            .map(|t| (t.kind.as_str(), t.title.as_str(), t.can_stop))
            .collect::<Vec<_>>(),
        [("shell", "run broken", true), ("shell", "run server", true)]
    );
    assert_eq!(output(&rig, "server").await.text, "listening");
    assert_eq!(output(&rig, "server").await.state, "running");
    wrote(&rig, "server", &format!("key ghp_{}\r\n", "a".repeat(36)));
    let end_at = Instant::now() + WAIT;
    while output(&rig, "server").await.text != "listening\nkey [REDACTED]" {
        assert!(Instant::now() < end_at);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // One ends by itself, the other from the device: neither says it did what it did not.
    {
        let mut w = rig.work();
        w.terminals.retain(|t| t.0 != "broken");
        w.finish("broken", "t1", "run broken", 3);
    }
    rig.until_background(1).await;
    assert!(stop_task(&rig, Some("server"), false).await.ok);
    let all = list(&rig).await;
    assert_eq!(
        all.iter()
            .map(|t| (t.id.as_str(), t.state.as_str(), t.exit))
            .collect::<Vec<_>>(),
        [("server", "stopped", None), ("broken", "failed", Some(3))]
    );
    assert!(all.iter().all(|t| t.ended_at.is_some() && !t.can_stop));
    let kept = output(&rig, "server").await;
    assert_eq!(
        (kept.text.as_str(), kept.state.as_str()),
        ("listening\nkey [REDACTED]", "stopped")
    );
    // Once more: it is over.
    let r = stop_task(&rig, Some("server"), false).await;
    assert!(r.ok && r.detail.unwrap()["code"] == "task_over");
    let r = ask(
        &rig,
        CommandOp::TaskOutput {
            s: SID.into(),
            task: "nope".into(),
        },
    )
    .await;
    assert_eq!(r.code.as_deref(), Some("not_found"));
    rig.driver.abort();
}

/// What the Mac started, or may have, is said to be, and ends only when it is asked for by
/// itself, knowing that.
#[tokio::test]
async fn what_may_be_the_macs_is_stopped_only_by_itself() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    rig.command_runs("t1", "ours");
    c.completed("t1");
    rig.mac_turn_runs("t2");
    rig.command_runs("t2", "macs");
    rig.work().turn = None;
    c.completed("t2");
    // Listed, and never heard to start.
    rig.work()
        .terminals
        .push(("other".into(), "t0".into(), "run other".into()));
    rig.work().tell(
        "item/completed",
        json!({"threadId": THREAD, "turnId": "t1", "item": {"type": "commandExecution", "id": "x"}}),
    );
    rig.until_background(3).await;
    let by: Vec<_> = list(&rig).await.into_iter().map(|t| (t.id, t.by)).collect();
    assert_eq!(
        by,
        [
            ("macs".into(), Some("mac".into())),
            ("other".into(), Some("unsure".into())),
            ("ours".into(), None)
        ]
    );
    assert!(stop_task(&rig, None, false).await.ok);
    assert_eq!(rig.work().ended, ["ours"]);
    let r = stop_task(&rig, None, false).await;
    assert_eq!(r.code.as_deref(), Some("of_mac"));
    let r = stop_task(&rig, Some("macs"), false).await;
    assert_eq!(r.code.as_deref(), Some("of_mac"));
    assert!(stop_task(&rig, Some("macs"), true).await.ok);
    assert!(stop_task(&rig, Some("other"), true).await.ok);
    assert_eq!(rig.work().ended, ["ours", "macs", "other"]);
    rig.driver.abort();
}

/// A repeat of a stop of all ends nothing that has begun since; and what End left, and devices
/// were told of, is still maybe the Mac's to one.
#[tokio::test]
async fn a_stop_of_all_ends_what_was_the_sessions_as_it_was_asked() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("first", "t1").await;
    rig.command_runs("t1", "ours");
    c.completed("t1");
    rig.until_background(1).await;
    let all = CommandOp::TaskStop {
        s: SID.into(),
        task: None,
        mac: false,
    };
    assert!(crate::tasks::command(&rig.engine, "stop-1", &all).await.ok);
    rig.send("second");
    let p = c.turn("t2").await;
    c.note(
        "item/completed",
        json!({"threadId": THREAD, "turnId": "t2", "item": {"type": "userMessage", "id": "u2",
            "clientId": p["clientUserMessageId"], "content": [{"type": "text", "text": "second"}]}}),
    );
    rig.command_runs("t2", "later");
    c.completed("t2");
    rig.until_background(1).await;
    let r = crate::tasks::command(&rig.engine, "stop-1", &all).await;
    assert!(r.ok && r.detail.unwrap()["code"] == "task_over");
    assert_eq!(rig.work().ended, ["ours"]);

    rig.work().answers = true;
    rig.work()
        .terminals
        .push(("other".into(), "t0".into(), "run other".into()));
    let mut events = lock(&rig.engine).subscribe();
    super::end(&rig);
    rig.until_left(&mut events).await;
    rig.until("only that is left", |e| {
        let left = e.session(SID).unwrap().background;
        left.len() == 1 && left[0].id == "other"
    })
    .await;
    assert_eq!(list(&rig).await[0].by.as_deref(), Some("unsure"));
    let r = stop_task(&rig, None, false).await;
    assert_eq!(r.code.as_deref(), Some("of_mac"));
    assert_eq!(rig.work().ended, ["ours", "later"]);
    rig.driver.abort();
}

/// A subagent is stopped with its command; one Codex doesn't end is said to run on.
#[tokio::test]
async fn a_subagent_is_stopped_with_what_it_runs() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    rig.subagent_runs("t1", "kid");
    c.completed("t1");
    rig.until_background(1).await;
    rig.work().stuck = true;
    let r = stop_task(&rig, Some("kid"), false).await;
    assert_eq!(r.code.as_deref(), Some("still_runs"), "{r:?}");
    assert_eq!(states(&rig).await, [("kid".into(), "running".into())]);
    rig.work().stuck = false;
    assert!(stop_task(&rig, Some("kid"), false).await.ok);
    assert_eq!(states(&rig).await, [("kid".into(), "stopped".into())]);
    rig.driver.abort();
}

/// A model with Codex's other collaboration tools: the call that spawned a subagent names it as
/// it completes, and the subagent has no path to be called by.
#[tokio::test]
async fn a_subagent_told_of_by_the_call_that_spawned_it_is_the_turns() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    rig.work().kids.push(Kid {
        id: "kid".into(),
        parent: THREAD.into(),
        turn: Some("kid-turn".into()),
        root: "t1".into(),
        commands: 0,
    });
    c.note(
        "item/completed",
        json!({"threadId": THREAD, "turnId": "t1", "item": {"type": "collabAgentToolCall",
            "id": "call", "tool": "spawnAgent", "status": "completed",
            "receiverThreadIds": ["kid"]}}),
    );
    c.completed("t1");
    rig.until_background(1).await;
    assert_eq!(list(&rig).await[0].by, None);
    assert_eq!(
        super::super::work::name_of(&json!({"id": "k", "preview": "\nLook around\nand report",
            "source": {"subAgent": {"thread_spawn": {"agent_path": null}}}}))
        .as_deref(),
        Some("Look around")
    );
    rig.driver.abort();
}

/// A command goes on over a restart of the daemon, and is known by when it started; what it
/// wrote before isn't. One that ended meanwhile is said to have ended, no more.
#[tokio::test]
async fn what_ran_over_a_restart_is_known_again() {
    let (lab, mut rig) = Restarts::new();
    let (c, _) = rig.running("first", "t1").await;
    for item in ["server", "build"] {
        rig.work()
            .terminals
            .push((item.into(), "t1".into(), format!("run {item}")));
        rig.work().tell(
            "item/started",
            json!({"threadId": THREAD, "turnId": "t1", "item": {"type": "commandExecution",
                "id": item, "command": format!("run {item}"), "startedAtMs": 1000}}),
        );
    }
    wrote(&rig, "server", "listening\n");
    c.completed("t1");
    rig.until_background(2).await;
    let mut rig = lab.restart(rig, false).await;
    rig.work().terminals.retain(|t| t.0 == "server");
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (rid, _) = c.call("thread/resume").await;
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "idle"));
    rig.until_background(1).await;
    let all = list(&rig).await;
    let seen: Vec<_> = all
        .iter()
        .map(|t| (t.id.as_str(), t.state.as_str(), t.started_at))
        .collect();
    assert_eq!(
        seen,
        [
            ("server", "running", Some(1000)),
            ("build", "ended", Some(1000))
        ]
    );
    let o = output(&rig, "server").await;
    assert!(o.text.is_empty() && o.truncated);
    wrote(&rig, "server", "GET /\nGET /b\n");
    let end_at = Instant::now() + WAIT;
    while output(&rig, "server").await.text != "GET /b" {
        assert!(Instant::now() < end_at);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    rig.driver.abort();
}

/// A stop ends the work a subagent was shown with: not what it was given before the stop came to
/// it, nor what it goes on with after.
#[tokio::test]
async fn a_stop_of_a_subagent_spares_its_later_work() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    rig.subagent_runs("t1", "kid");
    rig.work().kids[0].commands = 0;
    c.completed("t1");
    rig.until_background(1).await;
    rig.work().next = Some("kid-next".into());
    let r = stop_task(&rig, Some("kid"), false).await;
    assert!(r.ok, "{r:?}");
    // Longer than between two looks.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(rig.work().ended, ["kid-turn"]);
    assert_eq!(rig.work().kids[0].commands, 1);
    assert_eq!(states(&rig).await, [("kid".into(), "running".into())]);
    // Work it took up unheard of: only the command it was shown with goes.
    rig.work().kids[0].turn = Some("kid-other".into());
    let r = stop_task(&rig, Some("kid"), false).await;
    assert_eq!(rig.work().kids[0].turn.as_deref(), Some("kid-other"));
    assert!(r.ok && rig.work().ended == ["kid-turn", "kid"], "{r:?}");
    rig.driver.abort();
}

/// A subagent idle but for a command is over as that ends, in the middle of the turn too.
#[tokio::test]
async fn a_subagent_is_over_as_its_last_command_ends_during_a_turn() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    rig.subagent_runs("t1", "kid");
    let idle = json!({"threadId": "kid", "status": {"type": "idle"}});
    rig.work().kids[0].turn = None;
    c.note("thread/status/changed", idle);
    rig.until_background(1).await;
    rig.work().kids[0].commands = 0;
    c.note(
        "item/completed",
        json!({"threadId": "kid", "turnId": "kid-turn", "item": {"type": "commandExecution",
            "id": "kid-0", "command": "make", "status": "completed", "exitCode": 0}}),
    );
    rig.until_background(0).await;
    assert_eq!(rig.turn(), TurnState::Running);
    assert_eq!(states(&rig).await, [("kid".into(), "done".into())]);
    rig.driver.abort();
}

/// A secret is masked before a tool call's summary is cut.
#[test]
fn a_subagents_calls_are_masked_whole() {
    let token = format!("ghp_{}", "a".repeat(36));
    let command = format!("echo {} {token}", "x".repeat(180));
    let items = [json!({"type": "commandExecution", "id": "c", "command": command})];
    let redactor = crate::redact::Redactor::new(&[]).unwrap();
    let raw = super::super::work::said_in(&items, &redactor);
    assert!(raw.text.starts_with("Bash: echo x"), "{}", raw.text);
    assert!(!raw.text.contains("ghp_"), "{}", raw.text);
}

async fn log(rig: &Rig, id: &str, after: Option<&str>, before: Option<&str>) -> TaskLog {
    let r = ask(
        rig,
        CommandOp::TaskLog {
            s: SID.into(),
            task: id.into(),
            after: after.map(str::to_owned),
            before: before.map(str::to_owned),
        },
    )
    .await;
    assert!(r.ok, "{r:?}");
    serde_json::from_value(r.data.unwrap()).unwrap()
}

fn shown(log: &TaskLog) -> Vec<String> {
    let text = |i: &denrei_proto::LogItem| i.text.clone().or(i.summary.clone()).unwrap();
    log.items.iter().map(text).collect()
}

/// What a subagent did and said, with the command it waits for, which Codex lists only once it
/// is over; also once the session has let go of the thread.
#[tokio::test]
async fn a_subagents_log_is_followed_as_it_works_and_read_once_it_ended() {
    let mut rig = Rig::new(Duration::from_millis(300));
    let (mut c, _) = rig.running("first", "t1").await;
    let launch = lock(&rig.engine).session(SID).unwrap().launch.unwrap().id;
    rig.subagent_runs("t1", "kid");
    let item = |n: i64, item: Value| json!({"threadId": "kid", "turnId": "kid-turn", "startedAtMs": n, "item": item});
    let said = |n: i64| {
        item(
            n,
            json!({"type": "agentMessage", "id": format!("m{n}"), "text": format!("said {n}")}),
        )
    };
    let command = |status: &str| {
        item(
            50,
            json!({"type": "commandExecution", "id": "c", "command": "make", "status": status,
                "aggregatedOutput": "built", "exitCode": 0}),
        )
    };
    let items: Vec<Value> = (0..45).map(said).collect();
    rig.work().items.insert("kid".into(), items);
    rig.work().tell("item/started", command("inProgress"));
    let active = json!({"threadId": "kid", "status": {"type": "active"}});
    c.note("thread/status/changed", active);
    rig.until("the call is counted", |e| {
        let all = e.tasks_list(SID).unwrap();
        all.iter()
            .any(|t| t.calls == Some(1) && t.tool.as_deref() == Some("Bash"))
    })
    .await;
    let first = log(&rig, "kid", None, None).await;
    assert_eq!((first.items.len(), first.earlier), (40, true));
    assert_eq!(first.state, "running");
    let [.., last, call] = &first.items[..] else {
        panic!()
    };
    assert_eq!(call.summary.as_deref(), Some("Bash: make"));
    assert!(call.open && call.ok.is_none(), "{call:?}");
    let before = log(&rig, "kid", None, Some(&first.items[0].id)).await;
    assert_eq!(shown(&before)[5], "said 5");
    assert_eq!((before.items.len(), before.earlier), (6, false));

    {
        let mut w = rig.work();
        let all = w.items.get_mut("kid").unwrap();
        all.extend([command("completed"), said(60)]);
        w.tell("item/completed", command("completed"));
    }
    // Taken in by the driver.
    rig.until("the call is over", |e| {
        e.tasks_list(SID).unwrap().iter().all(|t| t.tool.is_none())
    })
    .await;
    let next = log(&rig, "kid", Some(&last.id), None).await;
    assert_eq!(shown(&next), ["Bash: make", "said 60"]);
    assert_eq!(next.items[0].id, call.id);
    assert_eq!(next.items[0].excerpt.as_deref(), Some("built"));
    assert!(next.items[0].ok == Some(true) && !next.gap);

    // Over, and the thread let go of: asked on a connection of its own.
    rig.work().kids[0].turn = None;
    rig.work().kids[0].commands = 0;
    rig.work().tell(
        "turn/completed",
        json!({"threadId": "kid", "turn": {"id": "kid-turn", "status": "completed"}}),
    );
    c.completed("t1");
    let (id, _) = c.call("thread/unsubscribe").await;
    c.reply(&id, json!({"status": "unsubscribed"}));
    rig.until("released", |e| e.launch_held(&launch) == Some("released"))
        .await;
    let engine = rig.engine.clone();
    let op = CommandOp::TaskLog {
        s: SID.into(),
        task: "kid".into(),
        after: Some(next.items[0].id.clone()),
        before: None,
    };
    let read = tokio::spawn(async move { crate::tasks::command(&engine, "log", &op).await });
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    let r = read.await.unwrap();
    let last: TaskLog = serde_json::from_value(r.data.unwrap()).unwrap();
    assert_eq!(
        (shown(&last), last.state.as_str()),
        (vec!["said 60".into()], "done")
    );
    rig.driver.abort();
}

/// Only what is a subagent of the session has a log.
#[tokio::test]
async fn a_command_has_no_log() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    rig.command_runs("t1", "serve");
    c.completed("t1");
    rig.until_background(1).await;
    for task in ["serve", "other"] {
        let op = CommandOp::TaskLog {
            s: SID.into(),
            task: task.into(),
            after: None,
            before: None,
        };
        let r = ask(&rig, op).await;
        assert_eq!(r.code.as_deref(), Some("not_found"), "{task}");
    }
    rig.driver.abort();
}
