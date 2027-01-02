//! What runs in Claude Code's background: a Stop leaves it, a device looks at it and ends it,
//! and a background subagent works beside the turn.

use denrei_proto::{TaskInfo, TaskLog, TaskOutput, TasksList};

use super::*;

/// A session with its first turn begun, whose process isn't let go of.
async fn begun_for_long() -> (Rig, Fake) {
    let mut rig = Rig::new(Duration::from_secs(600));
    rig.launch("go");
    let mut p = rig.proc().await;
    p.read().await.unwrap();
    p.write(init(&rig.repo)).await;
    rig.until("the turn runs", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    (rig, p)
}

fn shell(id: &str) -> Value {
    json!({"task_id": id, "task_type": "local_bash", "description": "Serve the site",
        "start_time": 1798034118465i64})
}

fn agent(id: &str) -> Value {
    json!({"task_id": id, "task_type": "local_agent", "subagent_type": "Explore",
        "description": "Look around", "start_time": 1798034118657i64})
}

impl Fake {
    /// Command `id` goes to the background, as Claude Code tells it: listed first.
    async fn serves(&mut self, id: &str) {
        self.write(
            json!({"type": "assistant", "parent_tool_use_id": null, "message": {"content": [
            {"type": "tool_use", "id": "toolu_s", "name": "Bash",
             "input": {"command": "npm run dev", "description": "Serve the site"}}]}}),
        )
        .await;
        self.tasks(json!([shell(id)]), Value::Null).await;
        self.write(
            json!({"type": "system", "subtype": "task_started", "task_id": id,
            "tool_use_id": "toolu_s", "task_type": "local_bash", "is_backgrounded": true}),
        )
        .await;
    }

    async fn notified(&mut self, id: &str, status: &str, summary: &str) {
        self.write(
            json!({"type": "system", "subtype": "task_notification", "task_id": id,
            "status": status, "summary": summary}),
        )
        .await;
    }

    async fn answers(&mut self, m: &Value, response: Value) {
        self.write(
            json!({"type": "control_response", "response": {"subtype": "success",
            "request_id": m["request_id"], "response": response}}),
        )
        .await;
    }

    /// Subagent `id` asks to run a command.
    async fn asks(&mut self, id: &str, request: &str) {
        self.write(
            json!({"type": "control_request", "request_id": request, "request": {
            "subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "make"},
            "tool_use_id": format!("toolu_{request}"), "agent_id": id}}),
        )
        .await;
    }
}

/// A command about the tasks, beside what the test's process does meanwhile.
fn ask(rig: &Rig, op: CommandOp) -> tokio::task::JoinHandle<CommandResult> {
    let engine = rig.engine.clone();
    let id = uuid::Uuid::now_v7().to_string();
    tokio::spawn(async move { crate::tasks::command(&engine, &id, &op).await })
}

async fn list(rig: &Rig) -> Vec<TaskInfo> {
    let r = ask(rig, CommandOp::TasksList { s: SID.into() })
        .await
        .unwrap();
    serde_json::from_value::<TasksList>(r.data.unwrap())
        .unwrap()
        .tasks
}

fn output(rig: &Rig, id: &str) -> tokio::task::JoinHandle<CommandResult> {
    ask(
        rig,
        CommandOp::TaskOutput {
            s: SID.into(),
            task: id.into(),
        },
    )
}

fn stop_task(rig: &Rig, id: Option<&str>) -> tokio::task::JoinHandle<CommandResult> {
    ask(
        rig,
        CommandOp::TaskStop {
            s: SID.into(),
            task: id.map(str::to_owned),
            mac: false,
        },
    )
}

fn read(r: CommandResult) -> TaskOutput {
    assert!(r.ok, "{r:?}");
    serde_json::from_value(r.data.unwrap()).unwrap()
}

async fn until_background(rig: &Rig, n: usize) {
    rig.until("what runs is shown", |e| {
        e.session(SID).unwrap().background.len() == n
    })
    .await;
}

fn decide(rig: &Rig, n: i64, decision: Decision) {
    let r = rig.command(CommandOp::ApprovalDecide {
        s: SID.into(),
        n,
        decision,
        reason: None,
        digest: None,
    });
    assert!(r.ok, "{r:?}");
}

#[tokio::test]
async fn a_commands_output_is_read_as_it_runs_and_kept_once_it_ended() {
    let (rig, mut p) = begun_for_long().await;
    p.serves("b1").await;
    p.write(result("It runs.")).await;
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    let all = list(&rig).await;
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(
        (all[0].title.as_str(), all[0].command.as_deref()),
        ("Serve the site", Some("npm run dev"))
    );
    assert!(all[0].can_stop && all[0].started_at == Some(1798034118465));
    let shown = output(&rig, "b1");
    let m = p.read().await.unwrap();
    assert_eq!(
        m["request"],
        json!({"subtype": "get_task_output", "task_id": "b1"})
    );
    p.answers(
        &m,
        json!({"output": "\u{1b}[1mready\u{1b}[0m\n", "truncated": false}),
    )
    .await;
    let o = read(shown.await.unwrap());
    assert_eq!((o.text.as_str(), o.state.as_str()), ("ready", "running"));
    // One Claude Code refuses to tell of is said to be unread, and its next is asked anew.
    let shown = output(&rig, "b1");
    let m = p.read().await.unwrap();
    p.write(
        json!({"type": "control_response", "response": {"subtype": "error",
        "request_id": m["request_id"], "error": "no such task"}}),
    )
    .await;
    assert_eq!(shown.await.unwrap().code.as_deref(), Some("unavailable"));
    // It ends by itself.
    p.notified(
        "b1",
        "failed",
        "Background command \"Serve the site\" failed with exit code 2",
    )
    .await;
    p.tasks(json!([]), Value::Null).await;
    let m = p.read().await.unwrap();
    assert_eq!(m["request"]["subtype"], "get_task_output");
    p.answers(
        &m,
        json!({"output": "ready\nEADDRINUSE\n\n[exited with code 2]\n", "truncated": false}),
    )
    .await;
    until_background(&rig, 0).await;
    let end = Instant::now() + WAIT;
    loop {
        let r = output(&rig, "b1").await.unwrap();
        if r.ok {
            let o = read(r);
            assert_eq!(
                (o.text.as_str(), o.state.as_str()),
                ("ready\nEADDRINUSE", "failed")
            );
            break;
        }
        assert!(Instant::now() < end, "{r:?}");
    }
    let all = list(&rig).await;
    assert_eq!((all[0].state.as_str(), all[0].exit), ("failed", Some(2)));
    rig.driver.abort();
}

#[tokio::test]
async fn a_task_is_stopped_from_the_device_or_said_to_run_on() {
    let (rig, mut p) = begun_for_long().await;
    p.serves("b1").await;
    p.tasks(json!([shell("b1"), agent("a1")]), Value::Null)
        .await;
    until_background(&rig, 2).await;
    let stopped = stop_task(&rig, Some("b1"));
    let m = p.read().await.unwrap();
    assert_eq!(
        m["request"],
        json!({"subtype": "stop_task", "task_id": "b1"})
    );
    p.answers(&m, json!({})).await;
    let r = stopped.await.unwrap();
    assert_eq!(r.code.as_deref(), Some("still_runs"), "{r:?}");
    // All at once.
    let stopped = stop_task(&rig, None);
    let mut asked = Vec::new();
    for _ in 0..2 {
        let m = p.read().await.unwrap();
        asked.push(m["request"]["task_id"].as_str().unwrap().to_owned());
    }
    asked.sort_unstable();
    assert_eq!(asked, ["a1", "b1"]);
    p.notified("b1", "stopped", "Serve the site").await;
    p.tasks(json!([agent("a1")]), Value::Null).await;
    p.notified("a1", "stopped", "Look around").await;
    p.tasks(json!([]), Value::Null).await;
    assert!(stopped.await.unwrap().ok);
    let all = list(&rig).await;
    assert!(
        all.len() == 2 && all.iter().all(|t| t.state == "stopped"),
        "{all:?}"
    );
    let r = stop_task(&rig, Some("b1")).await.unwrap();
    assert!(r.ok && r.detail.unwrap()["code"] == "task_over");
    // The process gone, so is what runs in it.
    p.tasks(json!([shell("b2")]), Value::Null).await;
    until_background(&rig, 1).await;
    p.exit(Some(Text::plain("killed")));
    until_background(&rig, 0).await;
    let all = list(&rig).await;
    assert!(all.iter().any(|t| t.id == "b2" && t.state == "stopped"));
    rig.driver.abort();
}

/// Claude Code leaves the background subagents only when it is told that each can be stopped by
/// itself. One goes on working after a Stop: it isn't denied anything, and starts no turn.
#[tokio::test]
async fn stop_leaves_a_background_subagent_at_work() {
    let mut rig = Rig::new(Duration::from_secs(600));
    rig.launch("go");
    let mut p = rig.proc_raw().await;
    let m = p.read().await.unwrap();
    assert_eq!(m["request"]["perTaskStopAffordance"], true);
    p.write(initialized(&m, "2.1.354", "default")).await;
    p.read().await.unwrap();
    p.write(init(&rig.repo)).await;
    p.tasks(json!([agent("a1")]), Value::Null).await;
    until_background(&rig, 1).await;
    let stop = CommandOp::TurnStop {
        s: SID.into(),
        generation: None,
    };
    assert!(rig.command(stop.clone()).ok);
    let m = p.read().await.unwrap();
    assert_eq!(m["request"], json!({"subtype": "interrupt"}));
    let call = |id: &str| {
        json!({"type": "control_request", "request_id": format!("hook-{id}"), "request": {
            "subtype": "hook_callback", "callback_id": PRE_TOOL_HOOK, "input": {
            "hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_use_id": id,
            "tool_input": {"command": "ls"}, "agent_id": "a1"}}})
    };
    p.write(call("t1")).await;
    let m = p.read().await.unwrap();
    assert_eq!(m["response"]["response"], json!({}), "denied by the stop");
    p.write(result("")).await;
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    p.write(call("t2")).await;
    p.read().await.unwrap();
    assert_eq!(rig.turn(), TurnState::Idle);
    assert_eq!(list(&rig).await[0].state, "running");

    // What it asks for between turns is asked as ever; an instruction waits for the answer.
    p.asks("a1", "r1").await;
    rig.until("it is asked", |e| {
        e.session(SID).unwrap().turn == TurnState::AwaitingApproval
    })
    .await;
    let r = rig.send("next");
    assert!(r.ok && r.detail.unwrap()["code"] == "queued_behind");
    decide(&rig, 1, Decision::Allow);
    let both = [p.read().await.unwrap(), p.read().await.unwrap()];
    assert!(
        both.iter()
            .any(|m| m["response"]["response"]["behavior"] == "allow"),
        "{both:?}"
    );
    assert!(
        both.iter().any(|m| user_text(m) == Some("next")),
        "{both:?}"
    );
    p.write(init(&rig.repo)).await;

    // Asked during a turn, it still waits as the turn ends, by itself or stopped.
    p.asks("a1", "r2").await;
    rig.until("it is asked", |e| {
        e.session(SID).unwrap().turn == TurnState::AwaitingApproval
    })
    .await;
    assert!(rig.command(stop.clone()).ok);
    let m = p.read().await.unwrap();
    assert_eq!(m["request"]["subtype"], "interrupt", "{m}");
    p.write(result("")).await;
    rig.until("it is still asked", |e| {
        e.session(SID).unwrap().turn == TurnState::AwaitingApproval
    })
    .await;
    // There is no turn to stop then: neither what is asked nor what is queued goes.
    assert!(lock(&rig.engine).session(SID).unwrap().aside);
    assert!(rig.send("later").ok);
    let r = rig.command(stop);
    assert!(r.ok && r.detail.unwrap()["code"] == "nothing_running");
    let s = lock(&rig.engine).session(SID).unwrap();
    assert!(s.queue == 1 && s.turn == TurnState::AwaitingApproval);
    decide(&rig, 2, Decision::Deny);
    let both = [p.read().await.unwrap(), p.read().await.unwrap()];
    assert!(
        both.iter()
            .any(|m| m["response"]["response"]["behavior"] == "deny"),
        "{both:?}"
    );
    assert!(both.iter().any(|m| user_text(m) == Some("later")));
    assert!(!lock(&rig.engine).session(SID).unwrap().aside);
    p.write(init(&rig.repo)).await;
    p.write(result("")).await;
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    assert_eq!(list(&rig).await[0].state, "running");

    // It ends, and Claude Code goes on with it in a turn of its own.
    p.notified("a1", "completed", "Look around").await;
    p.tasks(json!([]), Value::Null).await;
    p.write(init(&rig.repo)).await;
    rig.until("its own turn runs", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    let r = rig.send("after");
    assert!(r.ok && r.detail.unwrap()["code"] == "queued_behind");
    p.write(result("Here is what it found.")).await;
    assert_eq!(user_text(&p.read().await.unwrap()), Some("after"));
    rig.driver.abort();
}

/// What a background subagent asks for is shown in its turn, and nothing is left waiting for one
/// that can't be shown.
#[tokio::test]
async fn a_background_subagents_request_never_holds_up_the_session_unseen() {
    let (rig, mut p) = begun_for_long().await;
    p.tasks(json!([agent("a1")]), Value::Null).await;
    until_background(&rig, 1).await;
    // Held behind one of the turn's own as the turn ends: shown then.
    p.write(
        json!({"type": "control_request", "request_id": "own", "request": {
        "subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "ls"},
        "tool_use_id": "toolu_own"}}),
    )
    .await;
    rig.until("the turn's is asked", |e| {
        e.session(SID).unwrap().turn == TurnState::AwaitingApproval
    })
    .await;
    p.asks("a1", "r1").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut events = lock(&rig.engine).subscribe();
    p.write(result("")).await;
    let shown = tokio::time::timeout(WAIT, async {
        loop {
            if let EventBody::ApprovalRequested { n, command, .. } =
                events.recv().await.unwrap().body
            {
                return (n, command);
            }
        }
    })
    .await
    .expect("never shown");
    assert_eq!(shown, (2, Some("make".into())));
    decide(&rig, 2, Decision::Deny);
    rig.until("it is over", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    // One too large to show is denied, and leaves no turn that waits for it.
    p.write(
        json!({"type": "control_request", "request_id": "big", "request": {
        "subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "x".repeat(4 << 20)},
        "tool_use_id": "toolu_big", "agent_id": "a1"}}),
    )
    .await;
    loop {
        let m = p.read().await.unwrap();
        if m["response"]["request_id"] == "big" {
            assert_eq!(m["response"]["response"]["behavior"], "deny");
            break;
        }
    }
    assert_eq!(rig.turn(), TurnState::Idle);
    assert!(rig.send("next").ok);
    assert_eq!(user_text(&p.read().await.unwrap()), Some("next"));
    rig.driver.abort();
}

/// What waits for the agent holds up nothing on the channel: a stop sent after it is taken at
/// once, and one that names an earlier turn stops none.
#[tokio::test]
async fn a_stop_overtakes_what_waits_for_the_agent() {
    use tokio::io::AsyncWriteExt;
    let (rig, mut p) = begun_for_long().await;
    p.serves("b1").await;
    until_background(&rig, 1).await;
    let turn_gen = lock(&rig.engine).session(SID).unwrap().turn_gen;
    let (near, far) = tokio::net::UnixStream::pair().unwrap();
    let (rd, wr) = near.into_split();
    let lines = crate::control::Lines::new(rd);
    let served = crate::control::client(rig.engine.clone(), "phone".into(), lines, wr);
    let served = tokio::spawn(served);
    let (rd, mut wr) = far.into_split();
    let mut lines = crate::control::Lines::new(rd);
    let now = crate::util::now_ms();
    let cmd = |id: &str, more: Value| {
        let mut m = json!({"t": "cmd", "id": id, "command_id": id, "sent_at": now, "s": SID});
        for (k, v) in more.as_object().unwrap() {
            m[k] = v.clone();
        }
        m
    };
    for m in [
        json!({"t": "hello", "app": {"version": "0"}, "clock": 0}),
        cmd("read", json!({"op": "task.output", "task": "b1"})),
        cmd("old", json!({"op": "turn.stop", "gen": turn_gen - 1})),
        cmd("stop", json!({"op": "turn.stop", "gen": turn_gen})),
    ] {
        wr.write_all(format!("{m}\n").as_bytes()).await.unwrap();
    }
    let mut results = Vec::new();
    while results.len() < 2 {
        let m: Value = serde_json::from_str(&lines.next().await.unwrap().unwrap()).unwrap();
        if m["t"] == "result" {
            results.push((m["id"].as_str().unwrap().to_owned(), m["ok"] == true));
        }
    }
    assert_eq!(results, [("old".into(), false), ("stop".into(), true)]);
    // The answer comes when the agent gives it, under its own id.
    let mut asks = [p.read().await.unwrap(), p.read().await.unwrap()];
    asks.sort_by_key(|m| m["request"]["subtype"] == "interrupt");
    let [ask, interrupt] = asks;
    assert_eq!(ask["request"]["subtype"], "get_task_output");
    assert_eq!(interrupt["request"], json!({"subtype": "interrupt"}));
    p.answers(&ask, json!({"output": "ready", "truncated": false}))
        .await;
    loop {
        let m: Value = serde_json::from_str(&lines.next().await.unwrap().unwrap()).unwrap();
        if m["t"] == "result" {
            assert_eq!(
                (&m["id"], &m["data"]["text"]),
                (&json!("read"), &json!("ready"))
            );
            break;
        }
    }
    drop((lines, wr));
    let _ = served.await;
    rig.driver.abort();
}

/// A turn Claude Code has begun by the time its wakeups are to be cancelled isn't interrupted
/// for that: they are cancelled once it is over.
#[tokio::test]
async fn cancelling_wakeups_waits_for_a_turn_that_has_just_begun() {
    let (rig, mut p) = begun_for_long().await;
    let mut wakeup = cron("w1", false, "Go on");
    wakeup["loop"] = json!(true);
    p.stop(json!([wakeup])).await;
    until_background(&rig, 1).await;
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    // Both at the driver at once.
    let both = async {
        p.write(init(&rig.repo)).await;
        rig.command(CommandOp::ScheduleCancel {
            s: SID.into(),
            task: "w1".into(),
        })
    };
    assert!(both.await.ok);
    let early = tokio::time::timeout(Duration::from_millis(200), p.input.next_line()).await;
    assert!(early.is_err(), "{early:?}");
    p.write(result("")).await;
    let m = p.read().await.unwrap();
    assert_eq!(m["request"]["cancel_loop_wakeups"], true);
    rig.driver.abort();
}

#[tokio::test]
async fn schedules_are_cancelled_together_or_by_asking_claude() {
    let (rig, mut p) = begun_for_long().await;
    let mut wakeup = cron("w1", false, "Go on");
    wakeup["loop"] = json!(true);
    let daily = cron("c1", true, "Check the build");
    // `stop`, but the turn goes on: what is scheduled is told before its end.
    p.write(
        json!({"type": "control_request", "request_id": "s", "request": {
        "subtype": "hook_callback", "callback_id": STOP_HOOK,
        "input": {"session_crons": [wakeup, daily]}}}),
    )
    .await;
    p.read().await.unwrap();
    until_background(&rig, 2).await;
    let all = list(&rig).await;
    let cancels: Vec<_> = all
        .iter()
        .map(|t| (t.id.as_str(), t.cancel.as_deref().unwrap(), t.recurring))
        .collect();
    assert_eq!(cancels, [("w1", "together", false), ("c1", "ask", true)]);
    assert_eq!(all[0].next_at, Some(1798017848983));
    let cancel = |id: &str| {
        rig.command(CommandOp::ScheduleCancel {
            s: SID.into(),
            task: id.into(),
        })
    };
    assert_eq!(cancel("nope").code.as_deref(), Some("not_found"));
    // The request that cancels wakeups interrupts a turn too: it waits for its end.
    let r = cancel("w1");
    assert!(r.ok && r.detail.unwrap()["code"] == "schedule_after_turn");
    p.write(result("done")).await;
    let m = p.read().await.unwrap();
    assert_eq!(
        m["request"],
        json!({"subtype": "interrupt", "cancel_loop_wakeups": true})
    );
    p.answers(&m, json!({"still_queued": []})).await;
    // Then asked what is left.
    let m = p.asked().await;
    assert!(
        !lock(&rig.engine)
            .session(SID)
            .unwrap()
            .background
            .is_empty()
    );
    p.says(&m, 0, json!([daily])).await;
    until_background(&rig, 1).await;
    // The other is Claude's to cancel, in a turn.
    assert!(cancel("c1").ok);
    let m = p.read().await.unwrap();
    assert_eq!(
        user_text(&m),
        Some(
            "Cancel the scheduled task c1 with the CronDelete tool, and reply with one short line."
        )
    );
    p.write(init(&rig.repo)).await;
    p.stop(json!([])).await;
    until_background(&rig, 0).await;
    rig.driver.abort();
}

/// A subagent the turn waits for: what it does is counted and read from its transcript, and it
/// stays in the list once it has ended.
#[tokio::test]
async fn a_subagent_the_turn_waits_for_is_followed_and_kept() {
    let (rig, mut p) = begun_for_long().await;
    p.write(
        json!({"type": "system", "subtype": "task_started", "task_id": "a1",
        "tool_use_id": "toolu_a", "task_type": "local_agent", "subagent_type": "Explore",
        "description": "Look around"}),
    )
    .await;
    p.write(
        json!({"type": "control_request", "request_id": "hook-t1", "request": {
        "subtype": "hook_callback", "callback_id": PRE_TOOL_HOOK, "input": {
        "hook_event_name": "PreToolUse", "tool_name": "Grep", "tool_use_id": "t1",
        "tool_input": {"pattern": "x"}, "agent_id": "a1"}}}),
    )
    .await;
    p.read().await.unwrap();
    let all = list(&rig).await;
    assert_eq!(all[0].title, "Look around");
    assert!(all[0].started_at.is_some() && !all[0].can_stop);
    assert_eq!(
        (all[0].calls, all[0].tool.as_deref()),
        (Some(1), Some("Grep"))
    );

    let path = lock(&rig.engine).agent_transcript(SID, "a1").unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let told = json!({"type": "user", "message": {"content": "Find x"}});
    std::fs::write(&path, format!("{told}\n")).unwrap();
    let op = || CommandOp::TaskLog {
        s: SID.into(),
        task: "a1".into(),
        after: None,
        before: None,
    };
    let log = |r: CommandResult| -> TaskLog { serde_json::from_value(r.data.unwrap()).unwrap() };
    let l = log(ask(&rig, op()).await.unwrap());
    assert_eq!((l.items.len(), l.state.as_str()), (1, "running"));
    p.notified("a1", "completed", "").await;
    rig.until("it has ended", |e| {
        e.session(SID).unwrap().subagents.is_empty()
    })
    .await;
    let all = list(&rig).await;
    assert_eq!((all.len(), all[0].state.as_str()), (1, "done"), "{all:?}");
    assert_eq!(all[0].title, "Look around");
    let l = log(ask(&rig, op()).await.unwrap());
    assert_eq!(
        (l.items[0].kind.as_str(), l.state.as_str()),
        ("prompt", "done")
    );
    rig.driver.abort();
}

/// The subagents of a terminal at the Mac, which tells the daemon nothing of them: read from
/// their files, listed and followed, and over with the terminal.
#[tokio::test]
async fn subagents_at_the_mac_are_listed_and_followed() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let p = after_a_turn(&mut rig).await;
    let file = at_mac(&rig, "cli", "busy");
    let watcher = tokio::spawn(watch_mac(
        rig.engine.clone(),
        file.parent().unwrap().to_owned(),
    ));
    rig.until("it is open at the Mac", |e| {
        e.owned_watch_list().iter().any(|w| w.at_mac)
    })
    .await;
    let log = lock(&rig.engine).agent_transcript(SID, "m1").unwrap();
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    let call = json!({"type": "assistant", "message": {"content": [
        {"type": "tool_use", "id": "t1", "name": "Grep", "input": {"pattern": "x"}}]}});
    let told = json!({"type": "user", "timestamp": "2026-12-24T01:02:03Z",
        "message": {"content": "Find x"}});
    std::fs::write(&log, format!("{told}\n{call}\n")).unwrap();
    let meta = log.with_extension("meta.json");
    let mut said = json!({"agentType": "Explore", "description": "Look around"});
    std::fs::write(&meta, said.to_string()).unwrap();
    rig.until("the summary names it", |e| {
        let s = e.session(SID).unwrap();
        s.background.len() == 1 && s.background[0].description == "Look around"
    })
    .await;
    let all = list(&rig).await;
    assert_eq!(
        (all.len(), all[0].state.as_str()),
        (1, "running"),
        "{all:?}"
    );
    assert_eq!(
        (all[0].calls, all[0].tool.as_deref()),
        (Some(1), Some("Grep"))
    );
    assert!(!all[0].can_stop);
    let follow = || {
        ask(
            &rig,
            CommandOp::TaskLog {
                s: SID.into(),
                task: "m1".into(),
                after: None,
                before: None,
            },
        )
    };
    let of = |r: CommandResult| -> TaskLog { serde_json::from_value(r.data.unwrap()).unwrap() };
    let l = of(follow().await.unwrap());
    assert_eq!((l.items.len(), l.state.as_str()), (2, "running"));
    assert!(l.items[1].open);

    // A command it left in the background, with what that writes.
    let own = lock(&rig.engine).agents_place(SID).unwrap().log;
    let project = own.parent().unwrap().file_name().unwrap();
    let wrote = rig._dir.path().join("tmp").join(project).join(UUID);
    let wrote = wrote.join("tasks/b7.output");
    std::fs::create_dir_all(wrote.parent().unwrap()).unwrap();
    std::fs::write(&wrote, "listening").unwrap();
    let now = "2026-12-24T01:02:04Z";
    let lines = [
        json!({"type": "assistant", "timestamp": now, "message": {"content": [
            {"type": "tool_use", "id": "t7", "name": "Bash", "input": {"command": "npm run dev"}}]}}),
        json!({"type": "user", "timestamp": now, "message": {"content": [
            {"type": "tool_result", "tool_use_id": "t7", "content": ""}]},
            "toolUseResult": {"backgroundTaskId": "b7", "backgroundOutputPath": wrote}}),
    ];
    let mut text = std::fs::read_to_string(&own).unwrap();
    text.extend(lines.iter().map(|l| format!("{l}\n")));
    std::fs::write(&own, text).unwrap();
    rig.until("the summary names both", |e| {
        e.session(SID).unwrap().background.len() == 2
    })
    .await;
    let o = read(output(&rig, "b7").await.unwrap());
    assert_eq!(
        (o.text.as_str(), o.state.as_str()),
        ("listening", "running")
    );

    said["finished"] = json!(true);
    std::fs::write(&meta, said.to_string()).unwrap();
    rig.until("it is over", |e| {
        let left = e.session(SID).unwrap().background;
        left.len() == 1 && left[0].id == "b7"
    })
    .await;
    assert_eq!(list(&rig).await[1].state, "done");
    // It goes on with more, and the terminal is closed meanwhile.
    std::fs::write(&meta, json!({"description": "Look around"}).to_string()).unwrap();
    rig.until("it runs again", |e| {
        e.session(SID).unwrap().background.len() == 2
    })
    .await;
    std::fs::remove_file(file).unwrap();
    rig.until("nothing runs there", |e| {
        e.session(SID).unwrap().background.is_empty()
    })
    .await;
    assert_eq!(list(&rig).await[0].state, "ended");
    assert_eq!(of(follow().await.unwrap()).state, "ended");
    drop(p);
    watcher.abort();
    rig.driver.abort();
}

/// A background subagent's call that runs as the turn ends has its result told when it comes,
/// and one still without as the subagent ends is told of as lost.
#[tokio::test]
async fn a_background_subagents_call_outlives_the_turn() {
    let (rig, mut p) = begun_for_long().await;
    let calls = |id: &str, parent: Value| {
        json!({"type": "assistant", "parent_tool_use_id": parent, "message": {"content": [
            {"type": "tool_use", "id": id, "name": "Grep", "input": {"pattern": "cart"}}]}})
    };
    p.tasks(json!([agent("a1")]), Value::Null).await;
    p.write(
        json!({"type": "system", "subtype": "task_started", "task_id": "a1",
        "tool_use_id": "toolu_a", "task_type": "local_agent", "subagent_type": "Explore",
        "description": "Look around", "is_backgrounded": true}),
    )
    .await;
    p.write(calls("own", Value::Null)).await;
    p.write(calls("t1", json!("toolu_a"))).await;
    p.write(calls("t2", json!("toolu_a"))).await;
    until_background(&rig, 1).await;
    let mut events = lock(&rig.engine).subscribe();
    p.write(result("")).await;
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    // Off the list before its last result and its end are told.
    p.tasks(json!([]), Value::Null).await;
    p.write(
        json!({"type": "user", "parent_tool_use_id": "toolu_a", "message": {"content": [
        {"type": "tool_result", "tool_use_id": "t1", "content": "src/cart.ts"}]}}),
    )
    .await;
    p.notified("a1", "completed", "Done").await;
    let mut told = Vec::new();
    tokio::time::timeout(WAIT, async {
        while told.len() < 2 {
            if let EventBody::ToolFinished {
                tool_use_id, lost, ..
            } = events.recv().await.unwrap().body
            {
                told.push((tool_use_id.unwrap(), lost));
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("only {told:?}"));
    assert_eq!(told, [("t1".to_owned(), false), ("t2".to_owned(), true)]);
    assert_eq!(rig.turn(), TurnState::Idle);
    rig.driver.abort();
}
