use super::*;
use crate::engine::{HookCall, HookReply};
use crate::push::tests::{Device, Fixture, binding};
use denrei_proto::push::{Address, DEVICE_ADDRESS_LIFETIME, Purpose, PushBody, RequestBody};
use denrei_proto::{Command, CommandOp, Origin};

const S: &str = "claude:s1";
const T: u64 = 1_765_700_000;

fn ev(seq: i64, at: u64, body: EventBody) -> Event {
    Event {
        s: S.into(),
        seq,
        at: (at * 1000) as i64,
        body,
    }
}

fn turn(seq: i64, at: u64, state: TurnState, generation: i64) -> Event {
    ev(
        seq,
        at,
        EventBody::TurnUpdated {
            state,
            generation,
            origin: Origin::Pc,
        },
    )
}

fn tool(seq: i64, at: u64, id: &str, name: &str) -> Event {
    ev(
        seq,
        at,
        EventBody::ToolStarted {
            tool_use_id: Some(id.into()),
            name: name.into(),
            summary: String::new(),
            input: json!({}),
            diff: None,
            diff_detail: None,
            subagent: false,
        },
    )
}

fn finished(seq: i64, at: u64, id: &str) -> Event {
    ev(
        seq,
        at,
        EventBody::ToolFinished {
            tool_use_id: Some(id.into()),
            ok: true,
            excerpt: None,
            image: None,
        },
    )
}

fn session(turn: TurnState, approval: Option<i64>) -> LiveSession {
    LiveSession {
        agent: Agent::Claude,
        label: Some("Session 1".into()),
        dir: "my-repo".into(),
        rc: true,
        turn,
        turn_gen: 12,
        approval,
        approvals_pending: approval.is_some(),
        queued: 0,
    }
}

fn content(state: LiveState, since: u64) -> Content {
    let running = matches!(state, LiveState::Running | LiveState::NeedsYou);
    Content {
        v: 1,
        agent: Agent::Claude,
        label: Some("Session 1".into()),
        state,
        since,
        started: running.then_some(T),
        generation: running.then_some(12),
        dir: None,
        tool: None,
    }
}

#[test]
fn facts_follow_the_turn_the_approvals_and_the_tool() {
    let mut f = Facts::default();
    f.fold(&ev(
        1,
        T - 100,
        EventBody::SessionConnected {
            by: Origin::Pc,
            last_prompt: None,
            last_reply: None,
        },
    ));
    f.fold(&turn(2, T, TurnState::Running, 12));
    f.fold(&tool(3, T + 5, "t1", "Bash"));
    assert_eq!(f.tool(), Some("Bash"));
    // Another tool's end leaves it; its own clears it.
    f.fold(&finished(4, T + 6, "t0"));
    assert_eq!(f.tool(), Some("Bash"));
    f.fold(&finished(5, T + 7, "t1"));
    assert_eq!(f.tool(), None);
    // The same event again changes nothing.
    f.fold(&tool(5, T + 8, "t2", "Read"));
    assert_eq!(f.tool(), None);
    // Of two running, the latest shows; when it ends, the other again.
    f.fold(&tool(51, T + 8, "a", "Bash"));
    f.fold(&tool(52, T + 8, "b", "Read"));
    assert_eq!(f.tool(), Some("Read"));
    f.fold(&finished(53, T + 8, "b"));
    assert_eq!(f.tool(), Some("Bash"));
    f.fold(&finished(54, T + 8, "a"));
    assert_eq!(f.tool(), None);
    f.fold(&turn(60, T + 9, TurnState::AwaitingApproval, 12));
    assert_eq!((f.turn_gen, f.turn_started, f.idle), (Some(12), T, false));
    f.fold(&turn(70, T + 60, TurnState::Idle, 12));
    f.fold(&turn(80, T + 61, TurnState::Idle, 12));
    assert_eq!(
        (f.idle, f.idle_since, f.connected_at),
        (true, T + 60, T - 100)
    );
}

#[test]
fn facts_missing_from_the_events_are_taken_from_the_session() {
    let mut f = Facts::default();
    f.sync(&session(TurnState::Running, Some(3)), T);
    assert_eq!(
        (f.turn_gen, f.turn_started, f.approval_at),
        (Some(12), T, T)
    );
    // The turn's own event, read late, says when it started.
    f.fold(&turn(9, T - 30, TurnState::Running, 12));
    assert_eq!(f.turn_started, T - 30);
    f.sync(&session(TurnState::Idle, None), T + 10);
    assert_eq!((f.idle, f.idle_since), (true, T + 10));
    f.sync(&session(TurnState::Idle, None), T + 20);
    assert_eq!(f.idle_since, T + 10);
    // Idle after a turn whose events haven't come yet: newly idle.
    let later = LiveSession {
        turn_gen: 13,
        ..session(TurnState::Idle, None)
    };
    f.sync(&later, T + 4000);
    assert_eq!((f.idle_since, f.turn_gen), (T + 4000, Some(13)));
    // Its events, when they come, say when.
    f.fold(&turn(10, T + 3990, TurnState::Running, 13));
    f.fold(&turn(11, T + 3995, TurnState::Idle, 13));
    assert_eq!((f.idle, f.idle_since), (true, T + 3995));
}

#[test]
fn what_an_activity_shows() {
    let mut f = Facts::default();
    f.fold(&turn(1, T, TurnState::Running, 12));
    f.fold(&tool(2, T + 5, "t1", "Bash"));
    let running = session(TurnState::Running, None);
    let tool = Some("Bash".to_owned());
    assert_eq!(
        desired(Some(&running), &f, tool.clone(), "minimal", T + 10),
        Desired::Show(content(LiveState::Running, T))
    );
    // Standard adds the directory and the tool.
    let Desired::Show(c) = desired(Some(&running), &f, tool.clone(), "standard", T + 10) else {
        panic!()
    };
    assert_eq!(
        (c.dir.as_deref(), c.tool.as_deref()),
        (Some("my-repo"), Some("Bash"))
    );
    assert_eq!(
        serde_json::to_string(&c).unwrap(),
        r#"{"v":1,"agent":"claude","label":"Session 1","state":"running","since":1765700000,"started":1765700000,"gen":12,"dir":"my-repo","tool":"Bash"}"#
    );
    // An approval waiting on devices, then resolved.
    f.fold(&ev(
        3,
        T + 20,
        EventBody::ApprovalResolved {
            n: 1,
            decision: denrei_proto::ApprovalResolution::Allow,
            by: None,
        },
    ));
    let mut asking = session(TurnState::AwaitingApproval, Some(2));
    f.approval_at = T + 30;
    let Desired::Show(c) = desired(Some(&asking), &f, tool.clone(), "standard", T + 40) else {
        panic!()
    };
    assert_eq!(
        (c.state, c.since, c.tool),
        (LiveState::NeedsYou, T + 30, None)
    );
    asking.approval = None;
    let Desired::Show(c) = desired(Some(&asking), &f, None, "minimal", T + 40) else {
        panic!()
    };
    assert_eq!((c.state, c.since), (LiveState::Running, T + 20));
    // Idle, without the turn; ended after 30 minutes with nothing pending.
    f.fold(&turn(4, T + 100, TurnState::Idle, 12));
    let mut idle = session(TurnState::Idle, None);
    let Desired::Show(c) = desired(Some(&idle), &f, None, "minimal", T + 200) else {
        panic!()
    };
    assert_eq!(
        serde_json::to_string(&c).unwrap(),
        r#"{"v":1,"agent":"claude","label":"Session 1","state":"idle","since":1765700100}"#
    );
    assert_eq!(
        desired(Some(&idle), &f, None, "minimal", T + 100 + IDLE_END),
        Desired::End
    );
    idle.queued = 1;
    assert!(matches!(
        desired(Some(&idle), &f, None, "minimal", T + 100 + IDLE_END),
        Desired::Show(_)
    ));
    // Gone, rc off, or Live Activities turned off.
    assert_eq!(desired(None, &f, None, "minimal", T), Desired::End);
    let off = LiveSession {
        rc: false,
        ..session(TurnState::Idle, None)
    };
    assert_eq!(desired(Some(&off), &f, None, "minimal", T), Desired::End);
    assert_eq!(desired(Some(&running), &f, None, "off", T), Desired::End);
    // Long labels are cut to 40 characters; none, left out.
    let long = LiveSession {
        label: Some("x".repeat(50)),
        ..session(TurnState::Idle, None)
    };
    let Desired::Show(c) = desired(Some(&long), &f, None, "minimal", T + 200) else {
        panic!()
    };
    assert_eq!(c.label.unwrap().chars().count(), 40);
}

fn sent(c: Content, at: u64) -> Sent {
    Sent {
        content: c,
        at,
        urgent: VecDeque::new(),
        sig: None,
    }
}

#[test]
fn pushes_go_on_state_changes_and_coalesce_the_rest() {
    let running = content(LiveState::Running, T);
    let show = Desired::Show(running.clone());
    // Nothing pushed yet: at once.
    assert_eq!(
        plan(&show, None, Agent::Claude, T, false),
        Step::Push(Push::Update {
            content: running.clone(),
            priority: 5
        })
    );
    // The same content: again after 40 minutes, while running.
    let last = sent(running.clone(), T);
    assert_eq!(
        plan(&show, Some(&last), Agent::Claude, T + 60, false),
        Step::Wait(Some(T + KEEPALIVE))
    );
    assert!(matches!(
        plan(&show, Some(&last), Agent::Claude, T + KEEPALIVE, false),
        Step::Push(Push::Update { priority: 5, .. })
    ));
    // Another tool: at most every 15 s.
    let other = Desired::Show(Content {
        tool: Some("Read".into()),
        ..running.clone()
    });
    assert_eq!(
        plan(&other, Some(&last), Agent::Claude, T + 3, false),
        Step::Wait(Some(T + 15))
    );
    assert!(matches!(
        plan(&other, Some(&last), Agent::Claude, T + 15, false),
        Step::Push(_)
    ));
    // Needs you: at once, priority 10 while the hour's budget lasts.
    let asking = Desired::Show(content(LiveState::NeedsYou, T + 5));
    assert!(matches!(
        plan(&asking, Some(&last), Agent::Claude, T + 5, false),
        Step::Push(Push::Update { priority: 10, .. })
    ));
    let mut spent = last.clone();
    spent.urgent = (0..6).map(|i| T - 100 + i).collect();
    assert!(matches!(
        plan(&asking, Some(&spent), Agent::Claude, T + 5, false),
        Step::Push(Push::Update { priority: 5, .. })
    ));
    assert!(matches!(
        plan(&asking, Some(&spent), Agent::Claude, T - 100 + HOUR, false),
        Step::Push(Push::Update { priority: 10, .. })
    ));
    // Idle waits for its end.
    let idle = content(LiveState::Idle, T + 100);
    let last_idle = sent(idle.clone(), T + 100);
    assert_eq!(
        plan(
            &Desired::Show(idle.clone()),
            Some(&last_idle),
            Agent::Claude,
            T + 200,
            false
        ),
        Step::Wait(Some(T + 100 + IDLE_END))
    );
    // Past it, kept by something pending: nothing until an event.
    assert_eq!(
        plan(
            &Desired::Show(idle.clone()),
            Some(&last_idle),
            Agent::Claude,
            T + 100 + IDLE_END + 5,
            false
        ),
        Step::Wait(None)
    );
    // A new address gets the same content at once; a state change into needs you on it
    // keeps the budget of the address before.
    assert_eq!(
        plan(
            &Desired::Show(idle.clone()),
            Some(&last_idle),
            Agent::Claude,
            T + 200,
            true
        ),
        Step::Push(Push::Update {
            content: idle,
            priority: 5
        })
    );
    assert!(matches!(
        plan(&asking, Some(&spent), Agent::Claude, T + 5, true),
        Step::Push(Push::Update { priority: 5, .. })
    ));
    // An end carries the last content, ended.
    assert_eq!(
        plan(&Desired::End, Some(&last), Agent::Claude, T + 300, false),
        Step::Push(Push::End {
            content: Content {
                state: LiveState::Ended,
                since: T + 300,
                started: None,
                generation: None,
                ..running.clone()
            }
        })
    );
    // Without what only `standard` shows, whatever the level was.
    let detailed = Content {
        dir: Some("my-repo".into()),
        tool: Some("Bash".into()),
        ..running.clone()
    };
    let Step::Push(Push::End { content: end }) = plan(
        &Desired::End,
        Some(&sent(detailed.clone(), T)),
        Agent::Claude,
        T + 300,
        false,
    ) else {
        panic!()
    };
    assert_eq!((end.dir, end.tool), (None, None));
    // Less detail (the level went down) goes at once; more waits its 15 s.
    assert!(matches!(
        plan(
            &show,
            Some(&sent(detailed.clone(), T)),
            Agent::Claude,
            T + 1,
            false
        ),
        Step::Push(Push::Update { priority: 5, .. })
    ));
    assert_eq!(
        plan(
            &Desired::Show(detailed),
            Some(&last),
            Agent::Claude,
            T + 1,
            false
        ),
        Step::Wait(Some(T + 15))
    );
    let Step::Push(Push::End { content: bare }) = plan(&Desired::End, None, Agent::Codex, T, false)
    else {
        panic!()
    };
    assert_eq!(
        serde_json::to_string(&bare).unwrap(),
        r#"{"v":1,"agent":"codex","state":"ended","since":1765700000}"#
    );
}

#[test]
fn the_payloads_of_each_event() {
    let running = content(LiveState::Running, T);
    let update = payload(
        &Push::Update {
            content: running.clone(),
            priority: 5,
        },
        T + 1,
    );
    assert_eq!(
        update,
        json!({"event": "update", "timestamp": T + 1, "content-state": running, "priority": 5,
               "stale": T + 1 + 3600, "relevance": 75})
    );
    let ended = running.ended(T + 2);
    assert_eq!(
        payload(
            &Push::End {
                content: ended.clone()
            },
            T + 2
        ),
        json!({"event": "end", "timestamp": T + 2, "content-state": ended, "priority": 5, "dismiss": T + 2})
    );
    let asking = content(LiveState::NeedsYou, T);
    assert_eq!(
        start_payload(&asking, "hostid", "cmVm", T + 3),
        json!({"event": "start", "timestamp": T + 3, "content-state": asking, "priority": 10,
               "stale": T + 3 + 3600, "relevance": 100, "attributes-type": "DenreiActivityAttributes",
               "attributes": {"host": "hostid", "ref": "cmVm"},
               "alert": {"title": "Claude", "body": {"loc-key": "%@ needs you", "loc-args": ["Session 1"]}}, "input-push-token": true})
    );
    let unnamed = Content {
        label: None,
        agent: Agent::Codex,
        ..asking
    };
    assert_eq!(
        start_payload(&unnamed, "h", "r", T)["alert"],
        json!({"title": "Codex", "body": {"loc-key": "A session needs you"}})
    );
}

#[test]
fn starts_are_limited_per_session_and_device() {
    let rec = |device: &str, sid: &str, at: u64| LiveStartRec {
        device_id: device.into(),
        ref_id: format!("{sid}{at}"),
        session_id: sid.into(),
        created_at: at,
        activity: Some("A".into()),
    };
    assert!(may_start("d", S, &[], &[], T));
    let one = [rec("d", S, T - 100)];
    assert!(!may_start("d", S, &[], &one, T), "one per session an hour");
    assert!(may_start("d", S, &[], &one, T - 100 + HOUR));
    assert!(may_start("other", S, &[], &one, T));
    let four: Vec<_> = (0..4)
        .map(|i| rec("d", &format!("claude:{i}"), T - 10))
        .collect();
    assert!(!may_start("d", S, &[], &four, T), "four per device an hour");
    // A device that tracks the session already doesn't get one.
    let tracked = LiveRec {
        device_id: "d".into(),
        activity: "A".into(),
        session_id: S.into(),
        address: Some(Signed {
            body: "b".into(),
            sig: "s".into(),
        }),
        generation: 1,
        expires: T + 100,
        replaced: false,
        ended: false,
        sent: None,
        created_at: T,
    };
    assert!(!may_start("d", S, std::slice::from_ref(&tracked), &[], T));
    let gone = LiveRec {
        address: None,
        ..tracked
    };
    // Waiting for a new token, it still tracks it.
    assert!(!may_start("d", S, std::slice::from_ref(&gone), &[], T));
    // Ended by the device, replaced, or past iOS's 8 hours: it doesn't.
    for other in [
        LiveRec {
            ended: true,
            ..gone.clone()
        },
        LiveRec {
            replaced: true,
            ..gone.clone()
        },
        LiveRec {
            created_at: T - LIVE_LIFETIME,
            ..gone.clone()
        },
    ] {
        assert!(may_start("d", S, &[other], &[], T));
    }
    // Room for another activity, those still waiting for their tokens counted.
    let full: Vec<LiveRec> = (0..15)
        .map(|i| LiveRec {
            activity: format!("F{i}"),
            session_id: format!("claude:f{i}"),
            ..gone.clone()
        })
        .collect();
    assert!(may_start("d", S, &full, &[], T));
    let waiting = LiveStartRec {
        activity: None,
        ..rec("d", "claude:w", T - 10)
    };
    assert!(!may_start("d", S, &full, &[waiting], T));
}

// ---------------------------------------------------------------- the task, end to end

fn hook(e: &mut Engine, event: &str, extra: Value) -> HookReply {
    let mut input = json!({"session_id": "s1", "cwd": "/tmp/my-repo", "prompt_id": "p0",
                           "permission_mode": "default"});
    for (k, v) in extra.as_object().unwrap() {
        input[k] = v.clone();
    }
    let transcript = e
        .transcript_wanted(Agent::Claude, event, &input)
        .map(crate::transcript::Want::read);
    e.hook(HookCall {
        agent: Agent::Claude,
        event: event.into(),
        input,
        diff: None,
        diff_token: None,
        sandbox: None,
        transcript,
        turn_gen: None,
        base: None,
        arrival: None,
    })
}

fn cmd(op: CommandOp) -> Command {
    Command {
        id: None,
        command_id: uuid::Uuid::now_v7().to_string(),
        sent_at: crate::util::now_ms(),
        op,
    }
}

/// rc on for `claude:s1`, with its Stop hook waiting.
fn rc_on(fx: &Fixture) -> HookReply {
    let mut e = fx.e();
    hook(
        &mut e,
        "UserPromptExpansion",
        json!({"command_name": "denrei:on", "prompt": "/denrei:on"}),
    );
    hook(&mut e, "UserPromptSubmit", json!({"prompt": "/denrei:on"}));
    hook(
        &mut e,
        "Stop",
        json!({"last_assistant_message": "Remote control is on."}),
    )
}

fn la_address(fx: &Fixture, d: &Device, app: &str, token: &str, generation: u64) -> Signed {
    let owner = b64(&denrei_proto::ids::pub_bytes(d.sign.verifying_key()));
    Address::issue(
        &d.sign,
        binding(token, app, &owner, fx.now()),
        fx.keys.sign.verifying_key(),
        Purpose::Peer,
        generation,
        fx.now() + DEVICE_ADDRESS_LIFETIME,
    )
    .unwrap()
}

/// A permission request from `claude:s1`, left waiting.
fn ask(fx: &Fixture) -> HookReply {
    let mut e = fx.e();
    let reply = hook(
        &mut e,
        "PermissionRequest",
        json!({"tool_name": "Bash", "tool_input": {"command": "make deploy"}}),
    );
    assert!(matches!(reply, HookReply::PermWait(_)));
    reply
}

/// The `liveactivity` push the gateway got first, if any: the token its binding names, and
/// its payload.
fn take_push(fx: &Fixture) -> Option<(String, RequestBody)> {
    let v = fx.gw.take("/v1/push").into_iter().next()?;
    let body: PushBody = serde_json::from_value(v).unwrap();
    let req: RequestBody = body
        .request
        .open(
            fx.keys.sign.verifying_key(),
            denrei_proto::push::CTX_REQUEST,
        )
        .unwrap();
    let a = Address::open(&body.address).unwrap();
    Some((a.binding.token.clone(), req))
}

/// How long a test waits for something the push loop does, however loaded the machine.
const PATIENCE: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(10);

/// Waits for the next `liveactivity` push.
async fn next_push(fx: &Fixture) -> (String, RequestBody) {
    let start = tokio::time::Instant::now();
    while start.elapsed() < PATIENCE {
        if let Some(p) = take_push(fx) {
            return p;
        }
        tokio::time::sleep(POLL).await;
    }
    panic!("no push came");
}

/// Waits for a push tried again: moves the clock past the longest backoff and wakes the
/// loop with `nudge`, and does so again while none comes. The failure of the push before
/// may be taken only after the clock moved, which puts its retry a backoff past that.
async fn next_retry(fx: &Fixture, nudge: impl Fn()) -> (String, RequestBody) {
    let start = tokio::time::Instant::now();
    let mut moved = None;
    while start.elapsed() < PATIENCE {
        if moved.is_none_or(|at: tokio::time::Instant| at.elapsed() >= Duration::from_millis(500)) {
            fx.advance(61);
            nudge();
            moved = Some(tokio::time::Instant::now());
        }
        if let Some(p) = take_push(fx) {
            return p;
        }
        tokio::time::sleep(POLL).await;
    }
    panic!("no push came");
}

/// Waits until `done` holds, or the test's patience runs out.
async fn until(done: impl Fn() -> bool) {
    let start = tokio::time::Instant::now();
    while !done() && start.elapsed() < PATIENCE {
        tokio::time::sleep(POLL).await;
    }
}

async fn quiet(fx: &Fixture) {
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(fx.gw.take("/v1/push").is_empty(), "nothing more is pushed");
}

const LA_TOKEN: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const START_TOKEN: &str = "2222222222222222222222222222222222222222222222222222222222222222";

#[tokio::test]
async fn an_activity_follows_its_session_until_rc_off() {
    let fx = Fixture::new().await;
    let d = fx.pair("phone");
    let HookReply::StopWait(stop) = rc_on(&fx) else {
        panic!("expected a wait")
    };
    tokio::spawn(run(fx.push.clone()));
    tokio::time::sleep(Duration::from_millis(50)).await;

    let address = la_address(&fx, &d, "ios-liveactivity", LA_TOKEN, 1);
    let r = fx.e().device_command(
        "phone",
        &d.rec.id,
        &cmd(CommandOp::LiveActivityToken {
            activity: "A".into(),
            s: S.into(),
            address: serde_json::to_value(&address).unwrap(),
            reference: None,
        }),
    );
    assert!(r.ok, "{r:?}");
    // The new token gets the content at once.
    let (token, req) = next_push(&fx).await;
    assert_eq!(
        (token.as_str(), req.kind.as_str()),
        (LA_TOKEN, "liveactivity")
    );
    assert!(req.from.is_none() && req.urgent.is_none());
    let p = req.payload.unwrap();
    assert_eq!(p["event"], "update");
    assert_eq!(p["priority"], 5);
    assert_eq!(p["relevance"], 25);
    assert_eq!(p["content-state"]["state"], "idle");
    assert_eq!(p["content-state"]["agent"], "claude");
    assert_eq!(p["stale"], json!(p["timestamp"].as_u64().unwrap() + 3600));
    quiet(&fx).await;

    // An instruction from the device starts a turn: running.
    let out = fx.e().device_command(
        "phone",
        &d.rec.id,
        &cmd(CommandOp::PromptSend {
            s: S.into(),
            text: "run the tests".into(),
            attachments: vec![],
            epoch: None,
            after_seq: None,
        }),
    );
    assert!(out.ok, "{out:?}");
    // The waiting Stop hook takes it.
    {
        let mut e = fx.e();
        let crate::engine::StopPoll::Deliver(del) = e.stop_poll(&stop.sid, stop.waiter) else {
            panic!("expected a delivery")
        };
        e.confirm_delivery(&del).unwrap();
    }
    let (_, req) = next_push(&fx).await;
    let p = req.payload.unwrap();
    assert_eq!(p["content-state"]["state"], "running", "{p}");
    assert!(p["content-state"]["gen"].is_i64());
    // An approval: needs you, at priority 10.
    let _asking = ask(&fx);
    let (_, req) = next_push(&fx).await;
    let p = req.payload.unwrap();
    assert_eq!(
        (p["content-state"]["state"].as_str(), p["priority"].as_u64()),
        (Some("needs_you"), Some(10))
    );
    assert_eq!(p["relevance"], 100);

    // rc off: the end, dismissed at once, and the activity is forgotten.
    assert!(
        fx.e()
            .command("dev", &cmd(CommandOp::SessionRcOff { s: S.into() }))
            .ok
    );
    let (_, req) = next_push(&fx).await;
    let p = req.payload.unwrap();
    assert_eq!(p["event"], "end");
    assert_eq!(p["content-state"]["state"], "ended");
    assert_eq!(p["dismiss"], p["timestamp"]);
    until(|| fx.e().live_activities().iter().all(|a| a.ended)).await;
    let kept = fx.e().live_activities();
    assert!(kept.len() == 1 && kept[0].ended && kept[0].address.is_none());
    quiet(&fx).await;
    // A late token for it, with rc on again, doesn't bring it back.
    let _stop = rc_on(&fx);
    let address = la_address(&fx, &d, "ios-liveactivity", START_TOKEN, 2);
    let r = fx.e().device_command(
        "phone",
        &d.rec.id,
        &cmd(CommandOp::LiveActivityToken {
            activity: "A".into(),
            s: S.into(),
            address: serde_json::to_value(&address).unwrap(),
            reference: None,
        }),
    );
    assert_eq!(r.code.as_deref(), Some("ended"));
    quiet(&fx).await;
}

#[tokio::test]
async fn a_gone_token_is_not_used_again_and_a_revoked_device_gets_ends() {
    let fx = Fixture::new().await;
    let d = fx.pair("phone");
    let _stop = rc_on(&fx);
    tokio::spawn(run(fx.push.clone()));
    tokio::time::sleep(Duration::from_millis(50)).await;
    let give = |activity: &str, token: &str, generation: u64| {
        let address = la_address(&fx, &d, "ios-liveactivity", token, generation);
        let r = fx.e().device_command(
            "phone",
            &d.rec.id,
            &cmd(CommandOp::LiveActivityToken {
                activity: activity.into(),
                s: S.into(),
                address: serde_json::to_value(&address).unwrap(),
                reference: None,
            }),
        );
        assert!(r.ok, "{r:?}");
    };
    fx.gw.answer(|path, _| {
        (path == "/v1/push").then(|| (410, None, json!({"error": "Unregistered"})))
    });
    give("A", LA_TOKEN, 1);
    next_push(&fx).await;
    until(|| fx.e().live_activities()[0].address.is_none()).await;
    assert!(fx.e().live_activities()[0].address.is_none());
    quiet(&fx).await;

    // A newer token works again; revoking the device ends it with that address.
    fx.gw.answer_normally();
    give("A", START_TOKEN, 2);
    let (token, _) = next_push(&fx).await;
    assert_eq!(token, START_TOKEN);
    fx.e().revoke_device("phone").unwrap();
    let (token, req) = next_push(&fx).await;
    assert_eq!(token, START_TOKEN);
    assert_eq!(req.payload.unwrap()["event"], "end");
    quiet(&fx).await;
}

#[tokio::test]
async fn a_session_that_needs_you_starts_an_activity_where_wanted() {
    let fx = Fixture::new().await;
    let d = fx.pair("phone");
    let _stop = rc_on(&fx);
    // The device wants remote starts, and has a push-to-start address.
    let prefs = fx.e().device_command(
        "phone",
        &d.rec.id,
        &cmd(CommandOp::PushPrefs {
            prefs: json!({"live_activity_start": true}),
        }),
    );
    assert!(prefs.ok);
    let start = la_address(&fx, &d, "ios-start", START_TOKEN, 1);
    let acks = fx.e().accept_device_addresses(
        &d.rec.id,
        &std::collections::BTreeMap::from([(
            "ios-start".to_owned(),
            serde_json::to_value(&start).unwrap(),
        )]),
        fx.now(),
    );
    assert_eq!(acks, vec![("ios-start".to_owned(), 1)]);
    tokio::spawn(run(fx.push.clone()));
    tokio::time::sleep(Duration::from_millis(50)).await;

    let _asking = ask(&fx);
    let (token, req) = next_push(&fx).await;
    assert_eq!(token, START_TOKEN);
    let p = req.payload.unwrap();
    assert_eq!(p["event"], "start");
    assert_eq!(p["priority"], 10);
    assert_eq!(p["attributes-type"], "DenreiActivityAttributes");
    assert_eq!(p["input-push-token"], true);
    assert_eq!(
        p["alert"],
        json!({"title": "Claude", "body": {"loc-key": "A session needs you"}})
    );
    assert_eq!(p["content-state"]["state"], "needs_you");
    let attrs = &p["attributes"];
    assert_eq!(attrs["host"], fx.keys.id_text());
    // The reference opens on the device only.
    let sealed = denrei_proto::ids::unb64(attrs["ref"].as_str().unwrap()).unwrap();
    let plain = sealed::open(
        Kind::Push,
        &fx.keys.id,
        &denrei_proto::ids::id_of(d.sign.verifying_key()),
        fx.keys.sign.verifying_key(),
        &d.boxk.to_bytes(),
        &sealed,
    )
    .unwrap();
    let r: Value = serde_json::from_slice(&plain).unwrap();
    assert_eq!(
        (r["t"].as_str(), r["s"].as_str()),
        (Some("liveactivity.start"), Some(S))
    );
    let ref_id = r["id"].as_str().unwrap().to_owned();
    // The started activity's token comes with the reference.
    let address = la_address(&fx, &d, "ios-liveactivity", LA_TOKEN, 2);
    let r = fx.e().device_command(
        "phone",
        &d.rec.id,
        &cmd(CommandOp::LiveActivityToken {
            activity: "R".into(),
            s: S.into(),
            address: serde_json::to_value(&address).unwrap(),
            reference: Some(ref_id),
        }),
    );
    assert!(r.ok, "{r:?}");
    let (token, req) = next_push(&fx).await;
    assert_eq!(token, LA_TOKEN);
    assert_eq!(req.payload.unwrap()["event"], "update");
    // Ended on the device; another request in the same hour doesn't start one again.
    let r = fx.e().device_command(
        "phone",
        &d.rec.id,
        &cmd(CommandOp::LiveActivityEnd {
            activity: "R".into(),
        }),
    );
    assert!(r.ok, "{r:?}");
    assert!(fx.e().live_activities().iter().all(|a| a.ended));
    let _again = ask(&fx);
    quiet(&fx).await;
}

#[tokio::test]
async fn a_sealed_token_is_acknowledged_by_push() {
    let fx = Fixture::new().await.bound().await;
    let d = fx.pair("phone");
    fx.push.tick().await;
    let ios = d.address(&fx.keys, "ios", 3, fx.now());
    fx.e().accept_device_addresses(
        &d.rec.id,
        &std::collections::BTreeMap::from([(
            "ios".to_owned(),
            serde_json::to_value(&ios).unwrap(),
        )]),
        fx.now(),
    );
    let _stop = rc_on(&fx);
    fx.gw.take("/v1/push");

    let address = la_address(&fx, &d, "ios-liveactivity", LA_TOKEN, 4);
    let msg = json!({"t": "cmd", "command_id": uuid::Uuid::now_v7().to_string(),
                     "sent_at": crate::util::now_ms(), "op": "liveactivity.token",
                     "activity": "A", "s": S, "address": address});
    fx.push.dispatch(d.push(&fx.keys, &msg)).await;
    let r = fx
        .e()
        .stored_result(msg["command_id"].as_str().unwrap())
        .unwrap();
    assert!(r.ok, "{r:?}");
    assert_eq!(r.data, Some(json!({"activity": "A", "gen": 4})));
    // The acknowledgement goes to the device's own address, for the activity's slot.
    let pushes = fx.gw.take("/v1/push");
    assert_eq!(pushes.len(), 1);
    assert_eq!(pushes[0]["address"], serde_json::to_value(&ios).unwrap());
    let (_, ack) = d.open(&fx.keys, &pushes[0]);
    assert_eq!(
        (ack["t"].as_str(), ack["slot"].as_str(), ack["gen"].as_u64()),
        (Some("address.ack"), Some("liveactivity:A"), Some(4))
    );
    assert_eq!(fx.e().live_activities().len(), 1);
}

#[tokio::test]
async fn an_end_that_didnt_go_keeps_the_activity_for_its_next_address() {
    let fx = Fixture::new().await;
    let d = fx.pair("phone");
    let _stop = rc_on(&fx);
    tokio::spawn(run(fx.push.clone()));
    tokio::time::sleep(Duration::from_millis(50)).await;
    let give = |token: &str, generation: u64| {
        let address = la_address(&fx, &d, "ios-liveactivity", token, generation);
        fx.e().device_command(
            "phone",
            &d.rec.id,
            &cmd(CommandOp::LiveActivityToken {
                activity: "A".into(),
                s: S.into(),
                address: serde_json::to_value(&address).unwrap(),
                reference: None,
            }),
        )
    };
    assert!(give(LA_TOKEN, 1).ok);
    next_push(&fx).await;
    // APNs refuses the end: the activity stays, and the end isn't sent again.
    fx.gw.answer(|path, _| {
        (path == "/v1/push").then(|| (502, None, json!({"error": "APNs", "reason": "BadTopic"})))
    });
    let prefs = fx.e().device_command(
        "phone",
        &d.rec.id,
        &cmd(CommandOp::PushPrefs {
            prefs: json!({"live_activity": "off"}),
        }),
    );
    assert!(prefs.ok);
    let (_, req) = next_push(&fx).await;
    assert_eq!(req.payload.unwrap()["event"], "end");
    quiet(&fx).await;
    let kept = fx.e().live_activities();
    assert!(kept.len() == 1 && !kept[0].ended && kept[0].address.is_some());
    // A newer address gets the end, which goes: then it is ended for good.
    fx.gw.answer_normally();
    assert!(give(START_TOKEN, 2).ok);
    let (token, req) = next_push(&fx).await;
    assert_eq!(
        (token.as_str(), req.payload.unwrap()["event"].as_str()),
        (START_TOKEN, Some("end"))
    );
    until(|| fx.e().live_activities().iter().all(|a| a.ended)).await;
    assert!(fx.e().live_activities()[0].ended);
    assert_eq!(give(START_TOKEN, 3).code.as_deref(), Some("ended"));
    quiet(&fx).await;
}

#[tokio::test]
async fn an_idle_end_holds_only_for_the_turn_it_was_made_after() {
    let fx = Fixture::new().await;
    let d = fx.pair("phone");
    let _stop = rc_on(&fx);
    let e = fx.e();
    let s = e.live_session(S).unwrap();
    assert_eq!(s.turn, TurnState::Idle);
    assert!(end_due(&e, &d.rec.id, S, Some(s.turn_gen)));
    // A turn ran since: the session is newly idle.
    assert!(!end_due(&e, &d.rec.id, S, Some(s.turn_gen - 1)));
    // Made for another reason (rc off, say) that no longer holds.
    assert!(!end_due(&e, &d.rec.id, S, None));
    assert!(end_due(&e, &d.rec.id, "claude:gone", None));
}

#[tokio::test]
async fn an_end_is_tried_again_until_the_gateway_takes_it() {
    let fx = Fixture::new().await;
    let d = fx.pair("phone");
    let _stop = rc_on(&fx);
    let set = |prefs: Value| {
        let r = fx
            .e()
            .device_command("phone", &d.rec.id, &cmd(CommandOp::PushPrefs { prefs }));
        assert!(r.ok, "{r:?}");
    };
    set(json!({"live_activity": "standard"}));
    tokio::spawn(run(fx.push.clone()));
    tokio::time::sleep(Duration::from_millis(50)).await;
    let address = la_address(&fx, &d, "ios-liveactivity", LA_TOKEN, 1);
    let r = fx.e().device_command(
        "phone",
        &d.rec.id,
        &cmd(CommandOp::LiveActivityToken {
            activity: "A".into(),
            s: S.into(),
            address: serde_json::to_value(&address).unwrap(),
            reference: None,
        }),
    );
    assert!(r.ok, "{r:?}");
    let (_, req) = next_push(&fx).await;
    let first = req.payload.unwrap();
    assert!(first["content-state"]["dir"].is_string(), "{first}");

    // The gateway fails: the end may not have gone, so the activity stays.
    fx.gw.answer(|path, _| {
        (path == "/v1/push").then(|| (503, None, json!({"error": "unavailable"})))
    });
    set(json!({"live_activity": "off"}));
    let (_, req) = next_push(&fx).await;
    let p = req.payload.unwrap();
    assert_eq!(p["event"], "end");
    assert!(p["content-state"].get("dir").is_none(), "{p}");
    assert!(p["timestamp"].as_u64() > first["timestamp"].as_u64());
    quiet(&fx).await;
    assert!(!fx.e().live_activities()[0].ended);
    // Tried again once due, past the tries an update gets.
    for _ in 0..7 {
        let (_, req) = next_retry(&fx, || set(json!({"live_activity": "off"}))).await;
        assert_eq!(req.payload.unwrap()["event"], "end");
        assert!(!fx.e().live_activities()[0].ended);
    }
    // Taken: ended for good.
    fx.gw.answer_normally();
    let (_, req) = next_retry(&fx, || set(json!({"live_activity": "off"}))).await;
    assert_eq!(req.payload.unwrap()["event"], "end");
    until(|| fx.e().live_activities()[0].ended).await;
    assert!(fx.e().live_activities()[0].ended);
    fx.advance(61);
    set(json!({"live_activity": "off"}));
    quiet(&fx).await;
}

#[tokio::test]
async fn the_compact_read_of_the_log_gives_the_same_facts() {
    let fx = Fixture::new().await;
    let _stop = rc_on(&fx);
    {
        let mut e = fx.e();
        hook(
            &mut e,
            "UserPromptSubmit",
            json!({"prompt": "run the tests"}),
        );
        hook(
            &mut e,
            "PreToolUse",
            json!({"tool_name": "Bash", "tool_input": {"command": "make"}, "tool_use_id": "t1"}),
        );
        hook(
            &mut e,
            "PreToolUse",
            json!({"tool_name": "Read", "tool_input": {"file_path": "/x"}, "tool_use_id": "t2"}),
        );
        hook(
            &mut e,
            "PostToolUse",
            json!({"tool_name": "Read", "tool_input": {"file_path": "/x"}, "tool_use_id": "t2",
                   "tool_response": "ok"}),
        );
    }
    let _asking = ask(&fx);
    let e = fx.e();
    let mut full = Facts::default();
    for ev in e.events_page(S, 0) {
        full.fold(&ev);
    }
    let mut compact = Facts::default();
    for r in e.live_facts(S, FACTS_FROM_LOG).iter().rev() {
        compact.fold_row(r);
    }
    compact.seq = e.last_seq(S);
    assert_eq!(compact, full);
    assert_eq!(compact.tool(), Some("Bash"));
    assert!(compact.turn_gen.is_some() && compact.approval_at > 0 && compact.connected_at > 0);
}

#[test]
fn a_new_address_keeps_what_went_to_the_one_before() {
    let mut kept = sent(content(LiveState::Running, T), T);
    kept.urgent = VecDeque::from([T - 10]);
    kept.sig = Some("a".into());
    let rec = LiveRec {
        device_id: "d".into(),
        activity: "A".into(),
        session_id: S.into(),
        address: None,
        generation: 2,
        expires: T + 3600,
        replaced: false,
        ended: false,
        sent: Some(serde_json::to_string(&kept).unwrap()),
        created_at: T,
    };
    let mut rt = Runtime::new(&rec, "b".into());
    assert!(rt.fresh);
    // A priority-10 update to "a" whose result came before "b" was kept.
    let mut newer = sent(content(LiveState::NeedsYou, T + 5), T + 5);
    newer.urgent = VecDeque::from([T - 10, T + 5]);
    newer.sig = Some("a".into());
    rt.carry(newer.clone());
    let last = rt.last.as_ref().unwrap();
    assert_eq!((&last.content, last.at), (&newer.content, T + 5));
    assert_eq!(last.urgent, VecDeque::from([T - 10, T + 5]));
    assert!(rt.fresh);
    // An older one only adds its budget.
    let mut older = sent(content(LiveState::Idle, T - 100), T - 100);
    older.urgent = VecDeque::from([T - 200]);
    rt.carry(older);
    let last = rt.last.as_ref().unwrap();
    assert_eq!(last.at, T + 5);
    assert_eq!(last.urgent, VecDeque::from([T - 200, T - 10, T + 5]));
}
