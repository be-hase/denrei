use super::*;

const SID: &str = "claude:s1";

fn engine() -> Engine {
    Engine::new(Config::default(), Store::open_in_memory().unwrap()).unwrap()
}

/// What the driver says of the process in each input it makes, with `extra`.
fn input(extra: Value) -> Value {
    let mut v = json!({"session_id": "s1", "cwd": "/tmp", "permission_mode": "default"});
    if let (Some(base), Some(extra)) = (v.as_object_mut(), extra.as_object()) {
        for (k, x) in extra {
            base.insert(k.clone(), x.clone());
        }
    }
    v
}

/// Runs what the driver reports of the process as `control::run_hook` does, reading the
/// transcript and the files a permission request would edit first if the engine wants them.
fn hook(e: &mut Engine, event: &str, extra: Value) -> HookReply {
    let input = input(extra);
    let transcript = e
        .transcript_wanted(Agent::Claude, &input)
        .map(transcript::Want::read);
    let base = read_base(e, Agent::Claude, event, &input);
    e.hook(HookCall {
        transcript,
        base,
        ..call(event, input)
    })
}

/// A call of `event` with nothing read for it.
fn call(event: &str, input: Value) -> HookCall {
    HookCall {
        agent: Agent::Claude,
        event: event.into(),
        input,
        diff: None,
        diff_token: None,
        transcript: None,
        turn_gen: None,
        base: None,
    }
}

/// The state of the files a permission request would edit, read as the control socket
/// reads it.
fn read_base(e: &Engine, agent: Agent, event: &str, input: &Value) -> Option<crate::diff::Base> {
    e.base_wanted(agent, event, input).then(|| {
        crate::diff::edit_base(
            input["tool_name"].as_str().unwrap_or_default(),
            &input["tool_input"],
            input["cwd"].as_str(),
        )
    })
}

/// Runs a device command as the control socket does, checking an allow's files first.
fn command(e: &mut Engine, device: &str, cmd: &Command) -> CommandResult {
    let check = e.base_to_check(cmd).map(|mut c| {
        c.run();
        c
    });
    e.set_base_check(check);
    e.command(device, cmd)
}

fn done(r: HookReply) -> Option<Value> {
    match r {
        HookReply::Done(v) => v,
        _ => panic!("expected an immediate answer"),
    }
}

fn cmd(op: CommandOp) -> Command {
    Command {
        id: None,
        command_id: uuid::Uuid::now_v7().to_string(),
        sent_at: now_ms(),
        op,
    }
}

fn send(e: &mut Engine, text: &str) -> CommandResult {
    e.command(
        "dev",
        &cmd(CommandOp::PromptSend {
            s: SID.into(),
            text: text.into(),
            attachments: vec![],
            epoch: None,
            after_seq: None,
            command: None,
        }),
    )
}

fn drain(rx: &mut broadcast::Receiver<Event>) -> Vec<EventBody> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        out.push(ev.body);
    }
    out
}

fn turn(e: &Engine) -> TurnState {
    e.session(SID).unwrap().turn
}

thread_local! {
    /// The directories and histories of the launches a test makes with `launched`.
    static LAB: launching::Lab = launching::Lab::new();
}

/// Session `SID`, launched from a device without an instruction: its process waits for one.
fn launched(e: &mut Engine) -> StopWait {
    launched_as(e, "s1")
}

/// `launched`, of Claude Code conversation `id`.
pub(crate) fn launched_as(e: &mut Engine, id: &str) -> StopWait {
    LAB.with(|lab| launched_in(lab, e, &format!("claude:{id}")))
}

/// `launched`, of session `sid` in `lab`.
fn launched_in(lab: &launching::Lab, e: &mut Engine, sid: &str) -> StopWait {
    e.set_launch_locations(lab.locations());
    set_next_conversation(sid.strip_prefix("claude:").unwrap());
    launching::launch_id(&lab.start(e, Agent::Claude, &lab.repo, ""));
    let run = launching::opened(e).run;
    match launching::started(e, sid, run) {
        HookReply::StopWait(w) => w,
        _ => panic!("expected a wait"),
    }
}

/// Delivers `text` to the waiting process.
fn deliver(e: &mut Engine, w: &mut StopWait, text: &str) {
    assert!(send(e, text).ok);
    assert_eq!(w.rx.try_recv().unwrap(), WaitSignal::Wake);
    let StopPoll::Deliver(d) = e.stop_poll(&w.sid, w.waiter) else {
        panic!("expected a delivery")
    };
    assert!(e.confirm_delivery(&d));
}

/// The turn that runs ends: the process waits for the next instruction.
fn turn_ends(e: &mut Engine) -> StopWait {
    match hook(e, "Stop", json!({"last_assistant_message": "ok"})) {
        HookReply::StopWait(w) => w,
        _ => panic!("expected a wait"),
    }
}

#[test]
fn an_instruction_is_given_to_the_waiting_process() {
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = launched(&mut e);
    let evs = drain(&mut events);
    assert!(
        evs.iter()
            .any(|b| matches!(b, EventBody::SessionConnected { .. }))
    );
    assert_eq!(turn(&e), TurnState::Idle);

    deliver(&mut e, &mut w, "run the tests");
    assert_eq!(turn(&e), TurnState::Running);
    let evs = drain(&mut events);
    assert!(evs.iter().any(|b| matches!(b, EventBody::MessageUser { origin: Origin::Device, text, .. } if text == "run the tests")));
    assert!(evs.iter().any(|b| matches!(
        b,
        EventBody::TurnUpdated {
            origin: Origin::Device,
            state: TurnState::Running,
            ..
        }
    )));

    // What the process reports next confirms the delivery; the final reply is mirrored.
    assert_eq!(
        done(hook(
            &mut e,
            "PreToolUse",
            json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_use_id": "t1"})
        )),
        None
    );
    assert!(e.sessions[SID].rec.delivery_command_id.is_none());
    let HookReply::StopWait(_) = hook(
        &mut e,
        "Stop",
        json!({"last_assistant_message": "All green."}),
    ) else {
        panic!()
    };
    let evs = drain(&mut events);
    assert!(evs.iter().any(|b| matches!(b, EventBody::MessageAssistant { is_final: true, markdown, .. } if markdown == "All green.")));
}

#[test]
fn queued_instruction_is_delivered_at_stop() {
    let mut e = engine();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "first");
    let r = send(&mut e, "next");
    assert!(r.message.unwrap().contains("when the current turn ends"));
    assert_eq!(e.session(SID).unwrap().queue, 1);
    match hook(&mut e, "Stop", json!({"last_assistant_message": "done"})) {
        HookReply::Deliver(d) => {
            assert_eq!(d.text, "next");
            assert!(e.confirm_delivery(&d));
        }
        _ => panic!("expected a delivery"),
    }
}

fn permission(e: &mut Engine, tool_use_id: &str, command: &str) -> PermWait {
    let tool_input = json!({"command": command});
    hook(
        e,
        "PreToolUse",
        json!({"tool_name": "Bash", "tool_input": tool_input, "tool_use_id": tool_use_id}),
    );
    let suggestions = json!([{"type": "addRules", "rules": [{"toolName": "Bash", "ruleContent": command}], "behavior": "allow", "destination": "localSettings"}]);
    match hook(
        e,
        "PermissionRequest",
        json!({"tool_name": "Bash", "tool_input": tool_input, "tool_use_id": tool_use_id,
            "permission_suggestions": suggestions}),
    ) {
        HookReply::PermWait(p) => p,
        _ => panic!("expected an approval wait"),
    }
}

#[test]
fn approval_allow_session() {
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "go");
    let mut p = permission(&mut e, "t1", "rm -rf build");
    assert_eq!(turn(&e), TurnState::AwaitingApproval);
    let evs = drain(&mut events);
    assert!(evs.iter().any(|b| matches!(b, EventBody::ApprovalRequested { n: 1, command: Some(c), .. } if c == "rm -rf build")));
    assert_eq!(
        e.sessions[SID].approvals[0].tool_use_id.as_deref(),
        Some("t1")
    );

    let r = e.command(
        "dev",
        &cmd(CommandOp::ApprovalDecide {
            s: SID.into(),
            n: 1,
            decision: Decision::AllowSession,
            reason: None,
            digest: None,
        }),
    );
    assert!(r.ok, "{r:?}");
    let out = permission_output(&p.rx.try_recv().unwrap());
    assert_eq!(out["hookSpecificOutput"]["decision"]["behavior"], "allow");
    assert_eq!(
        out["hookSpecificOutput"]["decision"]["updatedPermissions"][0]["destination"],
        "session"
    );
    assert_eq!(turn(&e), TurnState::Running);
    // A second decision has nothing to act on.
    let r = e.command(
        "dev",
        &cmd(CommandOp::ApprovalDecide {
            s: SID.into(),
            n: 1,
            decision: Decision::Deny,
            reason: None,
            digest: None,
        }),
    );
    assert!(!r.ok);
}

#[test]
fn parallel_approvals_are_held() {
    let mut e = engine();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "go");
    let mut p1 = permission(&mut e, "t1", "a");
    let mut p2 = permission(&mut e, "t2", "b");
    assert_eq!(e.sessions[SID].rec.approval_seq, 1);
    let r = e.command(
        "dev",
        &cmd(CommandOp::ApprovalDecide {
            s: SID.into(),
            n: 1,
            decision: Decision::Deny,
            reason: Some("no".into()),
            digest: None,
        }),
    );
    assert!(r.ok);
    match p1.rx.try_recv().unwrap() {
        PermOutcome::Deny { message } => assert_eq!(message, "Denied from Denrei: no"),
        other => panic!("{other:?}"),
    }
    // The held request is shown next.
    assert_eq!(e.sessions[SID].rec.approval_seq, 2);
    assert_eq!(turn(&e), TurnState::AwaitingApproval);
    let r = e.command(
        "dev",
        &cmd(CommandOp::ApprovalDecide {
            s: SID.into(),
            n: 2,
            decision: Decision::Allow,
            reason: None,
            digest: None,
        }),
    );
    assert!(r.ok);
    assert!(matches!(
        p2.rx.try_recv().unwrap(),
        PermOutcome::Allow {
            updated_permissions: None
        }
    ));
}

#[test]
fn stop_denies_tools_until_confirmed() {
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "go");
    let mut p = permission(&mut e, "t1", "sleep 100");
    assert!(send(&mut e, "queued one").ok);
    let r = e.command(
        "dev",
        &cmd(CommandOp::TurnStop {
            s: SID.into(),
            generation: None,
        }),
    );
    assert!(r.ok);
    assert_eq!(turn(&e), TurnState::Stopping);
    assert_eq!(e.session(SID).unwrap().queue, 0);
    match p.rx.try_recv().unwrap() {
        PermOutcome::Deny { message } => assert_eq!(message, STOP_REASON),
        other => panic!("{other:?}"),
    }
    let out = done(hook(
        &mut e,
        "PreToolUse",
        json!({"tool_name": "Read", "tool_input": {"file_path": "/x"}, "tool_use_id": "t2"}),
    ))
    .unwrap();
    assert_eq!(out["hookSpecificOutput"]["permissionDecision"], "deny");
    let HookReply::StopWait(_) = hook(
        &mut e,
        "Stop",
        json!({"last_assistant_message": "Stopped as asked."}),
    ) else {
        panic!()
    };
    assert_eq!(turn(&e), TurnState::Idle);
    let evs = drain(&mut events);
    assert!(evs.iter().any(|b| matches!(
        b,
        EventBody::PromptState {
            state: PromptState::Discarded,
            ..
        }
    )));
    assert!(
        evs.iter()
            .any(|b| matches!(b, EventBody::Notice { code, .. } if code == "turn.stopped"))
    );
}

#[test]
fn rc_off_releases_waits() {
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "go");
    let mut p = permission(&mut e, "t1", "make");
    let r = e.command("dev", &cmd(CommandOp::SessionRcOff { s: SID.into() }));
    assert!(r.ok, "{r:?}");
    assert!(
        p.rx.try_recv().is_err(),
        "no decision: the driver denies it"
    );
    let evs = drain(&mut events);
    assert!(evs.iter().any(|b| matches!(
        b,
        EventBody::ApprovalResolved {
            decision: ApprovalResolution::Expired,
            ..
        }
    )));
    assert!(
        evs.iter()
            .any(|b| matches!(b, EventBody::SessionDisconnected { .. }))
    );
    let r = send(&mut e, "more");
    assert_eq!(r.code.as_deref(), Some("rc_off"));
    // What its process still reports starts and waits for nothing.
    assert!(matches!(
        hook(&mut e, "Stop", json!({})),
        HookReply::Done(None)
    ));
}

#[test]
fn duplicate_command_has_one_effect() {
    let mut e = engine();
    let _w = launched(&mut e);
    let c = cmd(CommandOp::PromptSend {
        s: SID.into(),
        text: "once".into(),
        attachments: vec![],
        epoch: None,
        after_seq: None,
        command: None,
    });
    let a = e.command("dev", &c);
    let b = e.command("dev", &c);
    assert_eq!(a, b);
    assert_eq!(e.session(SID).unwrap().queue, 1);
}

#[test]
fn rejects_stale_and_old_epoch_commands() {
    let mut e = engine();
    let _w = launched(&mut e);
    let mut c = cmd(CommandOp::PromptSend {
        s: SID.into(),
        text: "x".into(),
        attachments: vec![],
        epoch: None,
        after_seq: None,
        command: None,
    });
    c.sent_at = now_ms() - 3_600_000;
    assert_eq!(e.command("dev", &c).code.as_deref(), Some("stale"));
    let mut c = cmd(CommandOp::PromptSend {
        s: SID.into(),
        text: "x".into(),
        attachments: vec![],
        epoch: None,
        after_seq: None,
        command: None,
    });
    c.sent_at = e.sessions[SID].rec.rc_epoch_at - 1;
    assert_eq!(e.command("dev", &c).code.as_deref(), Some("old_epoch"));
}

#[test]
fn queue_limit() {
    let mut e = engine();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "busy");
    for i in 0..5 {
        assert!(send(&mut e, &format!("{i}")).ok);
    }
    assert_eq!(send(&mut e, "6").code.as_deref(), Some("queue_full"));
}

/// Results and events say by code what their English says, with its values.
/// A pattern across a text's wording and its values masks the English; the detail, whose
/// values alone it doesn't match, goes with it.
#[test]
fn a_masked_text_loses_its_detail() {
    let r = Redactor::new(&["from my i".into()]).unwrap();
    let t = mask_text(&r, &Text::ended_from("my iPhone"));
    assert_eq!(
        t.english(),
        format!("ended {}Phone", crate::redact::REDACTED)
    );
    assert_eq!(t.detail(), None);
    let kept = mask_text(&r, &Text::ended_from("iPad"));
    assert_eq!(kept, Text::ended_from("iPad"));

    let config = Config {
        redact_extra_patterns: vec!["off from a dev".into()],
        ..Config::default()
    };
    let mut e = Engine::new(config, Store::open_in_memory().unwrap()).unwrap();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "busy");
    assert!(send(&mut e, "a").ok);
    let mut events = e.subscribe();
    assert!(
        e.command("dev", &cmd(CommandOp::SessionRcOff { s: SID.into() }))
            .ok
    );
    let evs = drain(&mut events);
    let discarded = evs.iter().find_map(|b| match b {
        EventBody::PromptState {
            state: PromptState::Discarded,
            reason,
            detail,
            ..
        } => Some((reason.clone(), detail.clone())),
        _ => None,
    });
    let (reason, detail) = discarded.expect("a discarded instruction");
    assert!(reason.unwrap().contains(crate::redact::REDACTED));
    assert_eq!(detail, None);
    let (reason, detail) = evs
        .iter()
        .find_map(|b| match b {
            EventBody::SessionDisconnected { reason, detail, .. } => Some((reason, detail)),
            _ => None,
        })
        .expect("session.disconnected");
    assert!(reason.contains(crate::redact::REDACTED));
    assert_eq!(detail, &None);
}

#[test]
fn results_and_events_carry_their_codes() {
    let mut e = engine();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "busy");
    let queued = send(&mut e, "a");
    assert!(queued.ok);
    assert_eq!(
        queued.detail,
        Some(json!({"code": "queued_behind", "position": 1}))
    );
    assert_eq!(
        queued.message.as_deref(),
        Some("queued; will be delivered when the current turn ends (1 in queue)")
    );
    for i in 0..4 {
        assert!(send(&mut e, &format!("{i}")).ok);
    }
    let full = send(&mut e, "6");
    assert_eq!(full.code.as_deref(), Some("queue_full"));
    assert_eq!(
        full.detail,
        Some(json!({"code": "queue_full", "waiting": 5}))
    );

    let mut events = e.subscribe();
    let off = e.command("dev", &cmd(CommandOp::SessionRcOff { s: SID.into() }));
    assert!(off.ok);
    assert_eq!(off.detail, Some(json!({"code": "rc_off"})));
    let evs = drain(&mut events);
    // Each queued instruction is dropped, saying why rc went off.
    let discarded: Vec<_> = evs
        .iter()
        .filter_map(|b| match b {
            EventBody::PromptState {
                state: PromptState::Discarded,
                reason,
                detail,
                ..
            } => Some((reason.clone(), detail.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(discarded.len(), 5);
    assert!(discarded.iter().all(|d| d
        == &(
            Some("rc was turned off (turned off from a device)".into()),
            Some(json!({"code": "rc_turned_off", "reason": {"code": "turned_off_from_device"}}))
        )));
    assert!(evs.iter().any(|b| matches!(
        b,
        EventBody::SessionDisconnected { by: Origin::Device, detail: Some(d), .. }
            if d == &json!({"code": "turned_off_from_device"})
    )));
    let again = e.command("dev", &cmd(CommandOp::SessionRcOff { s: SID.into() }));
    assert_eq!(again.code.as_deref(), Some("rc_off"));
    assert_eq!(again.detail, Some(json!({"code": "session_rc_off"})));
}

#[test]
fn what_is_reported_of_an_unknown_session_makes_none() {
    let mut e = engine();
    for event in ["PreToolUse", "PostToolUse", "PermissionRequest", "Stop"] {
        assert!(matches!(
            hook(&mut e, event, json!({"tool_name": "Bash"})),
            HookReply::Done(None)
        ));
    }
    assert!(e.session(SID).is_none());
}

/// A process that reports a mode the daemon doesn't allow has its session ended (its driver
/// ends it as well).
#[test]
fn an_unsafe_mode_ends_the_session() {
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "go");
    let bypass = json!({"tool_name": "Bash", "tool_input": {"command": "ls"},
        "tool_use_id": "t1", "permission_mode": "bypassPermissions"});
    assert_eq!(done(hook(&mut e, "PreToolUse", bypass)), None);
    assert!(!e.session(SID).unwrap().rc);
    let evs = drain(&mut events);
    assert!(
        evs.iter()
            .any(|b| matches!(b, EventBody::Notice { code, .. } if code == "session.unsafe_mode"))
    );
    assert!(
        !evs.iter()
            .any(|b| matches!(b, EventBody::ToolStarted { .. }))
    );
}

#[test]
fn a_device_closes_a_disconnected_session() {
    let mut e = engine();
    let close = |e: &mut Engine| e.command("dev", &cmd(CommandOp::SessionClose { s: SID.into() }));
    let r = e.command(
        "dev",
        &cmd(CommandOp::SessionClose {
            s: "claude:nope".into(),
        }),
    );
    assert_eq!(r.code.as_deref(), Some("no_session"));
    let _w = launched(&mut e);
    assert_eq!(close(&mut e).code.as_deref(), Some("rc_on"));
    assert!(
        e.command("dev", &cmd(CommandOp::SessionRcOff { s: SID.into() }))
            .ok
    );
    // A stop to be confirmed keeps it; a turn that still shows running doesn't, and
    // counts as ended.
    e.sessions.get_mut(SID).unwrap().rec.turn = TurnState::Stopping;
    assert_eq!(close(&mut e).code.as_deref(), Some("busy"));
    e.sessions.get_mut(SID).unwrap().rec.turn = TurnState::Running;
    let mut events = e.subscribe();
    let r = close(&mut e);
    assert!(r.ok, "{r:?}");
    assert_eq!(r.message.as_deref(), Some(Text::closed().english()));
    let s = e.session(SID).unwrap();
    assert_eq!(s.status, SessionStatus::Closed);
    assert_eq!(s.turn, TurnState::Idle);
    assert!(!s.rc);
    assert!(e.summaries().is_empty());
    // Devices learn it by the session, now closed.
    assert!(drain(&mut events).iter().any(|b| matches!(b,
        EventBody::SessionUpdated(session) if session.status == SessionStatus::Closed)));
    assert_eq!(
        close(&mut e).message.as_deref(),
        Some(Text::already_closed().english())
    );
    // What its process still reports leaves it closed; a launch of it opens it again.
    assert_eq!(done(hook(&mut e, "Stop", json!({}))), None);
    assert_eq!(e.session(SID).unwrap().status, SessionStatus::Closed);
    launched(&mut e);
    let s = e.session(SID).unwrap();
    assert_eq!(s.status, SessionStatus::Active);
    assert!(s.rc);
    // A retry of a close sent before it was opened again doesn't take it off the list
    // once it is disconnected again.
    assert!(
        e.command("dev", &cmd(CommandOp::SessionRcOff { s: SID.into() }))
            .ok
    );
    let mut old = cmd(CommandOp::SessionClose { s: SID.into() });
    old.sent_at = e.sessions[SID].rec.rc_epoch_at - 1;
    assert_eq!(e.command("dev", &old).code.as_deref(), Some("old_epoch"));
    assert_eq!(e.session(SID).unwrap().status, SessionStatus::Active);
    assert!(close(&mut e).ok);
}

#[test]
fn restart_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        let mut w = launched(&mut e);
        deliver(&mut e, &mut w, "go");
        let _p = permission(&mut e, "t1", "make");
        assert!(send(&mut e, "queued").ok);
    }
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    // No process runs it, so what it does is known: nothing.
    let s = e.session(SID).unwrap();
    assert!(s.rc && s.synced);
    assert_eq!(s.turn, TurnState::Idle);
    assert_eq!(s.queue, 0);
    let last = s.last_seq;
    let events = e.events_page(SID, 0);
    assert_eq!(events.last().unwrap().seq, last);
    assert!(events.iter().any(|ev| matches!(
        ev.body,
        EventBody::ApprovalResolved {
            decision: ApprovalResolution::Expired,
            ..
        }
    )));
    assert!(events.iter().any(|ev| matches!(&ev.body, EventBody::PromptState { state: PromptState::Discarded, reason: Some(r), .. } if r.contains("restarted"))));
    assert!(send(&mut e, "x").ok);
}

#[test]
fn a_decision_the_agent_never_took_before_a_restart_is_no_longer_waiting() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let decide = |e: &mut Engine, n| {
        command(
            e,
            "dev",
            &cmd(CommandOp::ApprovalDecide {
                s: SID.into(),
                n,
                decision: Decision::Allow,
                reason: None,
                digest: None,
            }),
        )
    };
    {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        let mut w = launched(&mut e);
        deliver(&mut e, &mut w, "go");
        // Taken by the agent.
        let p = permission(&mut e, "t1", "make");
        assert!(decide(&mut e, 1).ok);
        e.decision_delivered(p.key);
        // Decided and recorded, then the daemon stopped before the agent took it.
        let _p = permission(&mut e, "t2", "make test");
        assert!(decide(&mut e, 2).ok);
    }
    let e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    let resolved: Vec<(i64, ApprovalResolution)> = e
        .events_page(SID, 0)
        .into_iter()
        .filter_map(|ev| match ev.body {
            EventBody::ApprovalResolved { n, decision, .. } => Some((n, decision)),
            _ => None,
        })
        .collect();
    assert_eq!(
        resolved,
        vec![
            (1, ApprovalResolution::Allow),
            (2, ApprovalResolution::Allow),
            (2, ApprovalResolution::Expired)
        ]
    );
    assert!(e.store.undelivered_approvals().unwrap().is_empty());
}

#[test]
fn welcome_resumes_from_cursor() {
    let mut e = engine();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "go");
    let last = e.session(SID).unwrap().last_seq;
    let mut hello = Hello {
        app: Default::default(),
        clock: 0,
        resume: Default::default(),
        want: Default::default(),
        rev: None,
        min_rev: None,
    };
    // No cursor: the latest events when asked for history, none otherwise.
    let (_, replay, _) = e.welcome(&hello);
    assert!(replay.is_empty());
    hello.want.history = 3;
    let (_, replay, cursors) = e.welcome(&hello);
    assert_eq!(replay, vec![(SID.to_owned(), last - 3)]);
    assert_eq!(cursors[SID], last - 3);
    hello.want.history = 0;
    hello.resume.sessions.insert(SID.into(), last - 2);
    let (w, replay, cursors) = e.welcome(&hello);
    assert_eq!(w.sessions.len(), 1);
    assert!(w.gaps.is_empty());
    assert_eq!(replay, vec![(SID.to_owned(), last - 2)]);
    assert_eq!(cursors[SID], last - 2);
    assert_eq!(e.events_page(SID, last - 2).len(), 2);

    // A cursor from another history starts over and says so.
    hello.resume.sessions.insert(SID.into(), last + 10);
    let (w, replay, cursors) = e.welcome(&hello);
    assert_eq!(w.gaps[SID], "reset");
    assert_eq!(replay, vec![(SID.to_owned(), 0)]);
    assert_eq!(cursors[SID], 0);
}

#[test]
fn masks_secrets_in_events() {
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = launched(&mut e);
    deliver(
        &mut e,
        &mut w,
        "use token ghp_abcdefghijklmnopqrstuvwxyz0123",
    );
    let evs = drain(&mut events);
    let text = evs
        .iter()
        .find_map(|b| match b {
            EventBody::MessageUser { text, .. } => Some(text.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(text, "use token [REDACTED]");
}

#[test]
fn masked_session_rules_are_marked_partial() {
    let partial = |command: &str| {
        let mut e = engine();
        let mut events = e.subscribe();
        let mut w = launched(&mut e);
        deliver(&mut e, &mut w, "go");
        let _p = permission(&mut e, "t1", command);
        drain(&mut events)
            .into_iter()
            .find_map(|b| match b {
                EventBody::ApprovalRequested {
                    session_rules,
                    session_rules_partial,
                    ..
                } => Some((session_rules.unwrap(), session_rules_partial)),
                _ => None,
            })
            .unwrap()
    };
    let (rules, flag) = partial("make");
    assert_eq!(rules[0]["rules"][0]["ruleContent"], "make");
    assert!(!flag);
    let (rules, flag) = partial("curl -H ghp_abcdefghijklmnopqrstuvwxyz0123");
    assert_eq!(rules[0]["rules"][0]["ruleContent"], "curl -H [REDACTED]");
    assert!(flag, "what Allow for this session adds isn't all shown");
}

#[test]
fn an_oversized_approval_is_denied_unshown() {
    let mut e = engine();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "go");
    let mut events = e.subscribe();
    let large = json!({"tool_name": "Write", "tool_input":
        {"file_path": "/tmp/a", "content": "x".repeat(MAX_APPROVAL_INPUT + 1)}});
    let out = done(hook(&mut e, "PermissionRequest", large)).unwrap();
    assert_eq!(out["hookSpecificOutput"]["decision"]["behavior"], "deny");
    let evs = drain(&mut events);
    let notices: Vec<_> = evs
        .iter()
        .filter_map(|b| match b {
            EventBody::Notice { code, detail, .. } if code == "approval.denied" => detail.clone(),
            _ => None,
        })
        .collect();
    assert_eq!(notices.len(), 1);
    // Why, by code, and the tool's summary.
    assert_eq!(notices[0]["code"], "approval_unshown");
    assert_eq!(notices[0]["why"], "too_large");
    assert_eq!(notices[0]["summary"], "Write /tmp/a");
    assert!(
        !evs.iter()
            .any(|b| matches!(b, EventBody::ApprovalRequested { .. }))
    );
}

#[test]
fn a_stop_naming_its_turn_stops_only_that_turn() {
    let mut e = engine();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "go");
    let current = e.sessions[SID].rec.turn_gen;
    let stop = |g| {
        cmd(CommandOp::TurnStop {
            s: SID.into(),
            generation: Some(g),
        })
    };
    let r = e.command("dev", &stop(current - 1));
    assert_eq!(r.code.as_deref(), Some("old_turn"));
    assert_eq!(turn(&e), TurnState::Running);
    let r = e.command("dev", &stop(current));
    assert!(r.ok, "{r:?}");
    assert_eq!(turn(&e), TurnState::Stopping);
}

fn bound_reply(e: &mut Engine, epoch: i64, after_seq: i64) -> CommandResult {
    bound_reply_to(e, SID, epoch, after_seq)
}

fn bound_reply_to(e: &mut Engine, sid: &str, epoch: i64, after_seq: i64) -> CommandResult {
    e.command(
        "dev",
        &cmd(CommandOp::PromptSend {
            s: sid.into(),
            text: "next".into(),
            attachments: vec![],
            epoch: Some(epoch),
            after_seq: Some(after_seq),
            command: None,
        }),
    )
}

/// In a Codex thread a terminal at the Mac shares, where turns start at the PC too.
#[test]
fn a_reply_is_bound_to_the_epoch_and_the_turns_it_saw() {
    use launching::{CSID, codex_hook, codex_launch, lab_rollout};
    let lab = launching::Lab::new();
    let rollout = lab_rollout(&lab);
    let mut e = lab.engine(Config::default());
    codex_launch(&lab, &mut e, &rollout, "go");
    let typed = |e: &mut Engine, prompt: &str| {
        codex_hook(e, &rollout, "UserPromptSubmit", json!({"prompt": prompt}));
        assert_eq!(e.session(CSID).unwrap().turn, TurnState::Running);
    };
    let stop =
        |e: &mut Engine| codex_hook(e, &rollout, "Stop", json!({"last_assistant_message": "ok"}));
    let queue = |e: &Engine| e.session(CSID).unwrap().queue;
    let last = |e: &Engine| e.sessions[CSID].rec.last_seq;
    let epoch = e.sessions[CSID].rec.rc_epoch;
    let seen = last(&e);
    let r = bound_reply_to(&mut e, CSID, epoch + 1, seen);
    assert_eq!(r.code.as_deref(), Some("old_epoch"));
    assert_eq!(queue(&e), 0);
    // A turn started from a device doesn't make a reply late.
    let r = bound_reply_to(&mut e, CSID, epoch, seen);
    assert!(r.ok, "{r:?}");
    assert_eq!(queue(&e), 1);
    // A turn started at the PC after the event the reply answers does.
    let before = last(&e);
    let HookReply::Deliver(d) = stop(&mut e) else {
        panic!("expected a delivery")
    };
    e.codex_offer_withdrawn(CSID, d.waiter);
    typed(&mut e, "at the pc");
    let r = bound_reply_to(&mut e, CSID, epoch, before);
    assert_eq!(r.code.as_deref(), Some("newer_turn"));
    let after = last(&e);
    let r = bound_reply_to(&mut e, CSID, epoch, after + 1);
    assert_eq!(r.code.as_deref(), Some("bad_request"), "no such event yet");
    assert_eq!(queue(&e), 0, "the one offered answered an earlier turn");
    assert!(bound_reply_to(&mut e, CSID, epoch, after).ok);
    assert_eq!(queue(&e), 1);
    // Still queued when another turn starts at the PC: it no longer answers anything.
    let mut events = e.subscribe();
    let HookReply::Deliver(d) = stop(&mut e) else {
        panic!("expected a delivery")
    };
    e.codex_offer_withdrawn(CSID, d.waiter);
    typed(&mut e, "more at the pc");
    assert_eq!(queue(&e), 0);
    assert!(drain(&mut events).iter().any(|b| matches!(
        b,
        EventBody::PromptState {
            state: PromptState::Discarded,
            reason: Some(r),
            ..
        } if r.contains("newer turn")
    )));
    let r = e.command(
        "dev",
        &cmd(CommandOp::PromptSend {
            s: CSID.into(),
            text: "x".into(),
            attachments: vec![],
            epoch: Some(epoch),
            after_seq: None,
            command: None,
        }),
    );
    assert_eq!(r.code.as_deref(), Some("bad_request"));
}

#[test]
fn a_session_made_again_after_a_purge_starts_above_the_old_one() {
    let mut e = engine();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "go");
    let old = (e.sessions[SID].rec.rc_epoch, e.sessions[SID].rec.turn_gen);
    turn_ends(&mut e);
    assert!(
        e.command("dev", &cmd(CommandOp::SessionRcOff { s: SID.into() }))
            .ok
    );
    {
        let s = e.sessions.get_mut(SID).unwrap();
        s.rec.status = SessionStatus::Closed;
        s.rec.closed_at = Some(0);
        e.dirty.insert(SID.into());
    }
    e.commit();
    e.maintenance();
    assert!(e.session(SID).is_none(), "purged");
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "again");
    let s = &e.sessions[SID].rec;
    assert!(s.rc_epoch > old.0 && s.turn_gen > old.1, "{s:?}");
    assert!(bound_reply(&mut e, old.0, 1).code.as_deref() == Some("old_epoch"));
}

#[test]
fn a_turn_seen_first_in_a_tool_hook_ends_the_offer_of_a_bound_reply() {
    let mut e = engine();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "go");
    let w = turn_ends(&mut e);
    let epoch = e.sessions[SID].rec.rc_epoch;
    let seen = e.sessions[SID].rec.last_seq;
    assert!(bound_reply(&mut e, epoch, seen).ok);
    let StopPoll::Deliver(d) = e.stop_poll(&w.sid, w.waiter) else {
        panic!("expected an offer")
    };
    // A turn no instruction began shows first by a tool it runs.
    done(hook(
        &mut e,
        "PreToolUse",
        json!({"tool_name": "Read", "tool_input": {"file_path": "/x"}, "tool_use_id": "t9"}),
    ));
    assert_eq!(turn(&e), TurnState::Running);
    assert!(!e.confirm_delivery(&d), "no longer offered");
    assert_eq!(
        e.session(SID).unwrap().queue,
        0,
        "it answered an earlier turn"
    );
}

#[test]
fn a_claude_turn_first_seen_at_its_stop_drops_replies_to_the_one_before() {
    let mut e = engine();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "go");
    turn_ends(&mut e);
    let epoch = e.sessions[SID].rec.rc_epoch;
    let asked = e.sessions[SID].rec.last_seq;
    // A turn no instruction began, and nothing showed before its end.
    assert!(bound_reply(&mut e, epoch, asked).ok);
    let gen_ = e.sessions[SID].rec.turn_gen;
    let reply = hook(&mut e, "Stop", json!({"last_assistant_message": "Done."}));
    assert!(
        matches!(reply, HookReply::StopWait(_)),
        "waits, with nothing to deliver"
    );
    assert_eq!(e.sessions[SID].rec.turn_gen, gen_ + 1);
    assert_eq!(e.session(SID).unwrap().queue, 0);
    assert_eq!(
        bound_reply(&mut e, epoch, asked).code.as_deref(),
        Some("newer_turn")
    );
}

#[test]
fn after_a_restart_replies_are_bound_to_the_pc_turn_in_the_log() {
    use launching::{CSID, codex_hook, lab_rollout, resident_codex};
    let lab = launching::Lab::new();
    let rollout = lab_rollout(&lab);
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let (epoch, before, asked) = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        resident_codex(&lab, &mut e, &rollout);
        let before = e.sessions[CSID].rec.last_seq;
        codex_hook(
            &mut e,
            &rollout,
            "UserPromptSubmit",
            json!({"prompt": "at the pc"}),
        );
        codex_hook(
            &mut e,
            &rollout,
            "Stop",
            json!({"last_assistant_message": "Shall I?"}),
        );
        let rec = &e.sessions[CSID].rec;
        (rec.rc_epoch, before, rec.last_seq)
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    // A reply to what came before that turn is late; one to its question isn't.
    let r = bound_reply_to(&mut e, CSID, epoch, before);
    assert_eq!(r.code.as_deref(), Some("newer_turn"));
    let r = bound_reply_to(&mut e, CSID, epoch, asked);
    assert!(r.ok, "{r:?}");
}

#[test]
fn a_stop_from_before_a_newer_turn_is_ignored() {
    let mut e = engine();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "go");
    let arrived = e.sessions[SID].rec.turn_gen;
    // Handled only after a newer turn began.
    let mut w = turn_ends(&mut e);
    deliver(&mut e, &mut w, "more");
    let reply = e.hook(HookCall {
        turn_gen: Some(arrived),
        ..call("Stop", input(json!({"last_assistant_message": "old"})))
    });
    assert!(matches!(reply, HookReply::Done(None)));
    assert_eq!(turn(&e), TurnState::Running);
}

#[test]
fn a_stop_from_before_a_newer_turn_leaves_its_stop_after_rc_off() {
    let mut e = engine();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "go");
    let arrived = e.sessions[SID].rec.turn_gen;
    let mut w = turn_ends(&mut e);
    deliver(&mut e, &mut w, "more");
    let r = e.command(
        "dev",
        &cmd(CommandOp::TurnStop {
            s: SID.into(),
            generation: None,
        }),
    );
    assert!(r.ok, "{r:?}");
    assert_eq!(turn(&e), TurnState::Stopping);
    let r = e.command("dev", &cmd(CommandOp::SessionRcOff { s: SID.into() }));
    assert!(r.ok, "{r:?}");
    assert_eq!(turn(&e), TurnState::Stopping, "still to be confirmed");
    // The earlier turn's Stop doesn't end the newer turn's stop.
    let stop = |turn_gen| HookCall {
        turn_gen,
        ..call("Stop", input(json!({"last_assistant_message": "old"})))
    };
    let reply = e.hook(stop(Some(arrived)));
    assert!(matches!(reply, HookReply::Done(None)));
    assert_eq!(turn(&e), TurnState::Stopping);
    // Its own does.
    let reply = e.hook(stop(None));
    assert!(matches!(reply, HookReply::Done(None)));
    assert_eq!(turn(&e), TurnState::Idle);
}

#[test]
fn a_stop_bound_to_a_turn_that_ended_leaves_the_queue() {
    let mut e = engine();
    let w = launched(&mut e);
    let gen_ = e.sessions[SID].rec.turn_gen;
    assert!(send(&mut e, "next").ok);
    assert_eq!(e.session(SID).unwrap().queue, 1);
    let r = e.command(
        "dev",
        &cmd(CommandOp::TurnStop {
            s: SID.into(),
            generation: Some(gen_),
        }),
    );
    assert!(r.ok, "{r:?}");
    assert_eq!(r.message.as_deref(), Some("nothing is running"));
    assert_eq!(e.session(SID).unwrap().queue, 1, "still to be delivered");
    assert!(matches!(
        e.stop_poll(&w.sid, w.waiter),
        StopPoll::Deliver(_)
    ));
}

#[test]
fn a_permission_request_read_while_a_newer_turn_began_opens_nothing() {
    let mut e = engine();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "go");
    let arrived = e.sessions[SID].rec.turn_gen;
    let mut w = turn_ends(&mut e);
    deliver(&mut e, &mut w, "more");
    // Read in its own turn, in a mode that turns rc off: not current, so rc stays on.
    let old = input(
        json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "permission_mode": "bypassPermissions"}),
    );
    let reply = e.hook(HookCall {
        turn_gen: Some(arrived),
        ..call("PermissionRequest", old)
    });
    assert!(matches!(reply, HookReply::Done(None)));
    assert!(e.sessions[SID].approvals.is_empty());
    assert!(e.session(SID).unwrap().rc);
}

#[test]
fn a_write_without_its_diff_is_shown_as_not_available() {
    let mut e = engine();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "go");
    let mut events = e.subscribe();
    let reply = hook(
        &mut e,
        "PermissionRequest",
        json!({"tool_name": "Write", "tool_input": {"file_path": "/w/a.txt", "content": "x"}}),
    );
    assert!(matches!(reply, HookReply::PermWait(_)));
    let partial = drain(&mut events).into_iter().find_map(|b| match b {
        EventBody::ApprovalRequested {
            diff,
            diff_partial,
            diff_detail,
            ..
        } => Some((diff, diff_partial, diff_detail)),
        _ => None,
    });
    let (diff, partial, detail) = partial.unwrap();
    assert!(crate::diff::is_summary(&diff.unwrap()));
    assert!(partial);
    // What it says, for the app to word.
    assert_eq!(
        detail,
        Some(json!({"code": "diff_unavailable", "path": "/w/a.txt"}))
    );
}

#[test]
fn a_stop_denies_a_tool_call_whose_turn_is_unclear() {
    let mut e = engine();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "go");
    let arrived = e.sessions[SID].rec.turn_gen;
    let mut w = turn_ends(&mut e);
    deliver(&mut e, &mut w, "more");
    let r = e.command(
        "dev",
        &cmd(CommandOp::TurnStop {
            s: SID.into(),
            generation: None,
        }),
    );
    assert!(r.ok, "{r:?}");
    for event in ["PreToolUse", "PermissionRequest"] {
        let reply = e.hook(HookCall {
            turn_gen: Some(arrived),
            ..call(
                event,
                input(json!({"tool_name": "Bash", "tool_input": {"command": "ls"}})),
            )
        });
        let out = done(reply).expect("denied");
        assert!(out.to_string().contains("deny"), "{event}: {out}");
    }
    assert!(e.sessions[SID].approvals.is_empty());
}

#[test]
fn an_edit_without_its_diff_is_shown_as_not_available() {
    let mut e = engine();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "go");
    let mut events = e.subscribe();
    let reply = hook(
        &mut e,
        "PermissionRequest",
        json!({"tool_name": "Edit", "tool_input": {"file_path": "/w/a.txt", "old_string": "a", "new_string": "b", "replace_all": true}}),
    );
    assert!(matches!(reply, HookReply::PermWait(_)));
    assert!(drain(&mut events).iter().any(|b| matches!(
        b,
        EventBody::ApprovalRequested {
            diff_partial: true,
            ..
        }
    )));
}

#[test]
fn a_second_stop_keeps_what_was_queued_after_the_first() {
    let mut e = engine();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "go");
    let stop = || {
        cmd(CommandOp::TurnStop {
            s: SID.into(),
            generation: None,
        })
    };
    assert!(e.command("dev", &stop()).ok);
    assert_eq!(turn(&e), TurnState::Stopping);
    assert!(send(&mut e, "next").ok);
    let r = e.command("dev", &stop());
    assert_eq!(r.message.as_deref(), Some("already stopping"));
    assert_eq!(e.session(SID).unwrap().queue, 1);
}

#[test]
fn a_notebook_edit_is_shown_as_partial() {
    let mut e = engine();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "go");
    let mut events = e.subscribe();
    let reply = hook(
        &mut e,
        "PermissionRequest",
        json!({"tool_name": "NotebookEdit", "tool_input": {"notebook_path": "/w/a.ipynb", "cell_id": "c1", "edit_mode": "delete"}}),
    );
    assert!(matches!(reply, HookReply::PermWait(_)));
    assert!(drain(&mut events).iter().any(|b| matches!(
        b,
        EventBody::ApprovalRequested {
            diff_partial: true,
            ..
        }
    )));
}

#[test]
fn requests_waiting_on_devices_are_bounded() {
    let mut e = engine();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "go");
    let mut waits = Vec::new();
    for i in 0..MAX_WAITING {
        waits.push(permission(&mut e, &format!("t{i}"), "ls"));
    }
    let out = done(hook(
        &mut e,
        "PermissionRequest",
        json!({"tool_name": "Bash", "tool_input": {"command": "ls"}}),
    ))
    .unwrap();
    assert_eq!(out["hookSpecificOutput"]["decision"]["behavior"], "deny");
    assert_eq!(e.sessions[SID].approvals.len(), MAX_WAITING);
}

#[test]
fn a_decision_bound_to_a_digest_applies_only_to_that_input() {
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "go");
    let _p = permission(&mut e, "t1", "make");
    let digest = drain(&mut events)
        .into_iter()
        .find_map(|b| match b {
            EventBody::ApprovalRequested {
                digest,
                input,
                session_rules,
                ..
            } => {
                // What Allow for this session grants is shown, and bound by the digest.
                let rules = session_rules.expect("Claude's suggestion");
                assert_eq!(rules[0]["destination"], "session");
                assert_eq!(rules[0]["rules"][0]["ruleContent"], "make");
                assert_ne!(digest.as_deref(), Some(input_digest(&input).as_str()));
                assert_eq!(
                    digest.as_deref(),
                    Some(approval_digest(&input, Some(&rules), None).as_str())
                );
                digest
            }
            _ => None,
        })
        .expect("a digest");
    let decide = |e: &mut Engine, digest: &str| {
        e.command(
            "dev",
            &cmd(CommandOp::ApprovalDecide {
                s: SID.into(),
                n: 1,
                decision: Decision::Allow,
                reason: None,
                digest: Some(digest.into()),
            }),
        )
    };
    assert_eq!(decide(&mut e, "abc").code.as_deref(), Some("changed"));
    assert_eq!(turn(&e), TurnState::AwaitingApproval);
    assert!(decide(&mut e, &digest).ok);
    assert_eq!(turn(&e), TurnState::Running);
}

/// A permission request to edit `path`, and its digest.
fn edit_request(
    e: &mut Engine,
    events: &mut broadcast::Receiver<Event>,
    path: &str,
) -> (PermWait, String) {
    let p = match hook(
        e,
        "PermissionRequest",
        json!({"tool_name": "Edit", "tool_input": {"file_path": path, "old_string": "a", "new_string": "b"}}),
    ) {
        HookReply::PermWait(p) => p,
        _ => panic!("expected an approval wait"),
    };
    let digest = drain(events)
        .into_iter()
        .find_map(|b| match b {
            EventBody::ApprovalRequested { digest, input, .. } => {
                // The files' state is bound too, but not shown.
                assert_ne!(digest.as_deref(), Some(input_digest(&input).as_str()));
                digest
            }
            _ => None,
        })
        .expect("a digest");
    (p, digest)
}

fn allow(e: &mut Engine, n: i64, digest: &str) -> CommandResult {
    command(
        e,
        "dev",
        &cmd(CommandOp::ApprovalDecide {
            s: SID.into(),
            n,
            decision: Decision::Allow,
            reason: None,
            digest: Some(digest.into()),
        }),
    )
}

#[test]
fn an_allow_of_an_edit_holds_only_for_the_file_as_it_was_shown() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    let file = path.to_str().unwrap();
    std::fs::write(&path, "a\n").unwrap();
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "go");

    // Unchanged: the allow goes through.
    let (mut p, digest) = edit_request(&mut e, &mut events, file);
    assert!(allow(&mut e, 1, &digest).ok);
    e.commit();
    assert!(matches!(p.rx.try_recv(), Ok(PermOutcome::Allow { .. })));

    // Changed after it was shown: refused, and closed.
    let (mut p, digest) = edit_request(&mut e, &mut events, file);
    std::fs::write(&path, "a\nc\n").unwrap();
    let r = allow(&mut e, 2, &digest);
    assert_eq!(r.code.as_deref(), Some("changed"), "{r:?}");
    assert!(drain(&mut events).iter().any(|b| matches!(
        b,
        EventBody::ApprovalResolved {
            n: 2,
            decision: ApprovalResolution::Expired,
            ..
        }
    )));
    e.commit();
    assert!(
        p.rx.try_recv().is_err(),
        "no decision: the driver denies it"
    );
    // A deny still applies to a request open on devices.
    let (mut p, _) = edit_request(&mut e, &mut events, file);
    std::fs::remove_file(&path).unwrap();
    let r = command(
        &mut e,
        "dev",
        &cmd(CommandOp::ApprovalDecide {
            s: SID.into(),
            n: 3,
            decision: Decision::Deny,
            reason: None,
            digest: None,
        }),
    );
    assert!(r.ok, "{r:?}");
    e.commit();
    assert!(matches!(p.rx.try_recv(), Ok(PermOutcome::Deny { .. })));

    // A file created after a request to write a new one was shown: refused too.
    let (_p, digest) = edit_request(&mut e, &mut events, file);
    std::fs::write(&path, "x").unwrap();
    assert_eq!(allow(&mut e, 4, &digest).code.as_deref(), Some("changed"));
}

#[test]
fn a_decision_that_never_reached_the_agent_is_shown_as_no_longer_waiting() {
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "go");
    let p = permission(&mut e, "t1", "make");
    let decide = |e: &mut Engine, n| {
        command(
            e,
            "dev",
            &cmd(CommandOp::ApprovalDecide {
                s: SID.into(),
                n,
                decision: Decision::Allow,
                reason: None,
                digest: None,
            }),
        )
    };
    assert!(decide(&mut e, 1).ok);
    drain(&mut events);
    // Taken back before the decision was written.
    e.decision_undelivered(SID, p.key);
    let evs = drain(&mut events);
    assert!(
        evs.iter().any(|b| matches!(
            b,
            EventBody::ApprovalResolved {
                n: 1,
                decision: ApprovalResolution::Expired,
                by: None
            }
        )),
        "{evs:?}"
    );
    // Once only.
    e.decision_undelivered(SID, p.key);
    assert!(drain(&mut events).is_empty());
    // One the agent took stays as decided.
    let p = permission(&mut e, "t2", "make test");
    assert!(decide(&mut e, 2).ok);
    e.decision_delivered(p.key);
    drain(&mut events);
    e.decision_undelivered(SID, p.key);
    assert!(drain(&mut events).is_empty());
}

#[test]
fn an_allow_of_an_edit_of_a_file_too_large_to_read_fails() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.bin");
    std::fs::write(&path, vec![b'a'; 4 * 1024 * 1024 + 1]).unwrap();
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "go");
    let (_p, digest) = edit_request(&mut e, &mut events, path.to_str().unwrap());
    // Its metadata can't tell whether it changed.
    assert_eq!(allow(&mut e, 1, &digest).code.as_deref(), Some("changed"));
}

#[test]
fn an_allow_of_an_edit_whose_file_was_not_read_fails() {
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "go");
    // As when no read finished in time.
    let reply = e.hook(call(
        "PermissionRequest",
        input(
            json!({"tool_name": "Write", "tool_input": {"file_path": "/w/a.txt", "content": "x"}}),
        ),
    ));
    assert!(matches!(reply, HookReply::PermWait(_)));
    let digest = drain(&mut events)
        .into_iter()
        .find_map(|b| match b {
            EventBody::ApprovalRequested { digest, .. } => digest,
            _ => None,
        })
        .unwrap();
    assert_eq!(allow(&mut e, 1, &digest).code.as_deref(), Some("changed"));
}

#[test]
fn the_digest_is_of_the_sorted_compact_masked_input() {
    let a = input_digest(&json!({"b": 1, "a": {"y": [1, 2], "x": "z"}}));
    let b = input_digest(
        &serde_json::from_str("{ \"a\": {\"x\": \"z\", \"y\": [1,2]}, \"b\": 1 }").unwrap(),
    );
    assert_eq!(a, b);
    // SHA-256 of `{"a":1}`.
    assert_eq!(
        input_digest(&json!({"a": 1})),
        "AVq9f1zFei3ZS3WQ8ErYCEJzkF7jPsXOvq5iJ2qX-GI"
    );
}

mod attached;
mod attachments;
mod background;
mod codex;
mod elsewhere;
mod fuzz;
mod launch_settings;
mod launching;
mod mac;
mod notify;
mod overtaken;
mod owned;
mod resuming;
mod side;
mod slash;
mod tail;
mod take_over;
mod tasks;

#[test]
fn the_transcript_is_read_outside_the_engine() {
    use std::io::Write;
    let said = |t: &str| json!({"type": "assistant", "message": {"content": [{"type": "text", "text": t}]}});
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = launched(&mut e);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.jsonl");
    let mut f = std::fs::File::create(&path).unwrap();
    e.sessions.get_mut(SID).unwrap().rec.transcript_path = path.to_str().map(str::to_owned);
    deliver(&mut e, &mut w, "go");
    drain(&mut events);

    writeln!(f, "{}", said("working on it")).unwrap();
    let tool = input(json!({"tool_name": "Bash", "tool_input": {"command": "ls"}}));
    let stale = e.transcript_wanted(Agent::Claude, &tool).unwrap().read();
    hook(
        &mut e,
        "PreToolUse",
        json!({"tool_name": "Bash", "tool_input": {"command": "ls"}}),
    );
    let texts = |evs: &[EventBody]| -> Vec<String> {
        evs.iter()
            .filter_map(|b| match b {
                EventBody::MessageAssistant { markdown, .. } => Some(markdown.clone()),
                _ => None,
            })
            .collect()
    };
    assert_eq!(texts(&drain(&mut events)), vec!["working on it"]);
    // A read from before another call's read is dropped, not mirrored twice.
    e.hook(HookCall {
        transcript: Some(stale),
        ..call("PostToolUse", tool)
    });
    assert!(texts(&drain(&mut events)).is_empty());
}

#[test]
fn welcome_says_when_the_mac_uses_the_local_network_only() {
    let hello = Hello {
        app: Default::default(),
        clock: 0,
        resume: Default::default(),
        want: Default::default(),
        rev: None,
        min_rev: None,
    };
    let (w, _, _) = engine().welcome(&hello);
    assert_eq!(w.host.internet, None);
    let mut config = Config::default();
    config.transport.internet = false;
    let e = Engine::new(config, Store::open_in_memory().unwrap()).unwrap();
    let (w, _, _) = e.welcome(&hello);
    assert_eq!(w.host.internet, Some(false));
}

#[test]
fn welcome_says_when_the_mac_is_a_hub() {
    let hello = Hello {
        app: Default::default(),
        clock: 0,
        resume: Default::default(),
        want: Default::default(),
        rev: None,
        min_rev: None,
    };
    // Only once the daemon started the internet path as a hub: not from the config alone.
    let mut config = Config::default();
    config.transport.hub = true;
    let mut e = Engine::new(config, Store::open_in_memory().unwrap()).unwrap();
    assert_eq!(e.welcome(&hello).0.host.hub, None);
    e.set_hub(true);
    assert_eq!(e.welcome(&hello).0.host.hub, Some(true));
}

#[test]
fn an_oversized_request_of_the_macs_turn_is_left_there() {
    let mut e = engine();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "go");
    let mut events = e.subscribe();
    let large = json!({"tool_name": "Write", "denrei_mac_answers": true, "tool_input":
        {"file_path": "/tmp/a", "content": "x".repeat(MAX_APPROVAL_INPUT + 1)}});
    hook(&mut e, "PermissionRequest", large);
    let codes: Vec<_> = drain(&mut events)
        .into_iter()
        .filter_map(|b| match b {
            EventBody::Notice { code, detail, .. } => Some((code, detail?["code"].clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        codes,
        [(
            "approval.unshown".to_owned(),
            json!("approval_unshown_at_mac")
        )]
    );
}
