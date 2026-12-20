use super::*;

const SID: &str = "claude:s1";

fn engine() -> Engine {
    Engine::new(Config::default(), Store::open_in_memory().unwrap()).unwrap()
}

fn input(extra: Value) -> Value {
    let mut v =
        json!({"session_id": "s1", "cwd": "/tmp", "prompt_id": "p0", "permission_mode": "default"});
    if let (Some(base), Some(extra)) = (v.as_object_mut(), extra.as_object()) {
        for (k, x) in extra {
            base.insert(k.clone(), x.clone());
        }
    }
    v
}

/// Runs a hook as the control socket does, reading the transcript and the files a
/// permission request would edit first if the engine wants them.
fn hook(e: &mut Engine, event: &str, extra: Value) -> HookReply {
    let input = input(extra);
    let transcript = e
        .transcript_wanted(Agent::Claude, event, &input)
        .map(transcript::Want::read);
    let base = read_base(e, Agent::Claude, event, &input);
    e.hook(HookCall {
        agent: Agent::Claude,
        event: event.into(),
        input,
        diff: None,
        diff_token: None,
        sandbox: None,
        transcript,
        turn_gen: None,
        base,
        arrival: None,
    })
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

/// rc on, then the one-line turn ends and the Stop hook waits.
fn on_and_wait(e: &mut Engine) -> StopWait {
    let out = done(hook(
        e,
        "UserPromptExpansion",
        json!({"command_name": "denrei:on", "prompt": "/denrei:on"}),
    ))
    .unwrap();
    assert!(
        out["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("remote control is now ON")
    );
    assert_eq!(
        done(hook(e, "UserPromptSubmit", json!({"prompt": "/denrei:on"}))),
        None
    );
    match hook(
        e,
        "Stop",
        json!({"last_assistant_message": "Remote control is on."}),
    ) {
        HookReply::StopWait(w) => w,
        _ => panic!("expected a wait"),
    }
}

/// Delivers `text` to a waiting Stop hook and returns the hook output.
fn deliver(e: &mut Engine, w: &mut StopWait, text: &str) -> Value {
    assert!(send(e, text).ok);
    assert_eq!(w.rx.try_recv().unwrap(), WaitSignal::Wake);
    let StopPoll::Deliver(d) = e.stop_poll(&w.sid, w.waiter) else {
        panic!("expected a delivery")
    };
    e.confirm_delivery(&d).unwrap()
}

#[test]
fn on_wait_deliver() {
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = on_and_wait(&mut e);
    let evs = drain(&mut events);
    assert!(
        evs.iter()
            .any(|b| matches!(b, EventBody::SessionConnected { .. }))
    );
    // Neither the command nor the one-line reply is mirrored.
    assert!(!evs.iter().any(|b| matches!(
        b,
        EventBody::MessageUser { .. } | EventBody::MessageAssistant { .. }
    )));
    assert_eq!(turn(&e), TurnState::Idle);

    let out = deliver(&mut e, &mut w, "run the tests");
    assert_eq!(
        out,
        json!({"decision": "block", "reason": "[denrei] run the tests"})
    );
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

    // The next hook confirms the delivery; the final reply is mirrored.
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
    assert!(evs.iter().any(|b| matches!(b, EventBody::MessageAssistant { is_final: true, markdown } if markdown == "All green.")));
}

#[test]
fn queued_instruction_is_delivered_at_stop() {
    let mut e = engine();
    let w = on_and_wait(&mut e);
    // PC input takes over: the wait ends.
    assert_eq!(
        done(hook(
            &mut e,
            "UserPromptSubmit",
            json!({"prompt": "local work", "prompt_id": "p1"})
        )),
        None
    );
    let mut rx = w.rx;
    assert_eq!(rx.try_recv().unwrap(), WaitSignal::Release);
    let r = send(&mut e, "next");
    assert!(r.message.unwrap().contains("when the current turn ends"));
    // A late Stop from the earlier turn is ignored.
    assert_eq!(done(hook(&mut e, "Stop", json!({"prompt_id": "p0"}))), None);
    assert_eq!(e.session(SID).unwrap().queue, 1);
    match hook(
        &mut e,
        "Stop",
        json!({"last_assistant_message": "done", "prompt_id": "p1"}),
    ) {
        HookReply::Deliver(d) => {
            assert_eq!(d.text, "[denrei] next");
            assert!(e.confirm_delivery(&d).is_some());
        }
        _ => panic!("expected a delivery"),
    }
}

#[test]
fn delivery_failure_keeps_the_instruction() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
    assert!(send(&mut e, "hello").ok);
    let StopPoll::Deliver(d) = e.stop_poll(&w.sid, w.waiter) else {
        panic!()
    };
    let _ = w.rx.try_recv();
    e.delivery_failed(&d);
    assert_eq!(e.session(SID).unwrap().queue, 1);
    let HookReply::Deliver(d2) = hook(&mut e, "Stop", json!({})) else {
        panic!("redelivered at the next Stop")
    };
    assert_eq!(d2.command_id, d.command_id);
}

#[test]
fn unknown_delivery_is_reported() {
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "do it");
    drain(&mut events);
    // No hook confirmed it before the next PC input.
    hook(
        &mut e,
        "UserPromptSubmit",
        json!({"prompt": "hm", "prompt_id": "p2"}),
    );
    let evs = drain(&mut events);
    assert!(evs.iter().any(|b| matches!(
        b,
        EventBody::PromptState {
            state: PromptState::Unknown,
            ..
        }
    )));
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
        json!({"tool_name": "Bash", "tool_input": tool_input, "permission_suggestions": suggestions}),
    ) {
        HookReply::PermWait(p) => p,
        _ => panic!("expected an approval wait"),
    }
}

#[test]
fn approval_allow_session() {
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = on_and_wait(&mut e);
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
    let mut w = on_and_wait(&mut e);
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
        PermOutcome::Deny { message } => assert_eq!(message, "Denied from denrei: no"),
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
fn timeout_hands_back_and_pc_allow_is_observed() {
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "go");
    let mut p = permission(&mut e, "t1", "make");
    e.approval_wait_ended(SID, p.key, CloseReason::Timeout);
    assert!(p.rx.try_recv().is_err());
    let r = e.command(
        "dev",
        &cmd(CommandOp::ApprovalDecide {
            s: SID.into(),
            n: 1,
            decision: Decision::Allow,
            reason: None,
            digest: None,
        }),
    );
    assert_eq!(r.code.as_deref(), Some("handed_back"));
    assert_eq!(turn(&e), TurnState::AwaitingApproval);
    drain(&mut events);
    hook(
        &mut e,
        "PostToolUse",
        json!({"tool_name": "Bash", "tool_use_id": "t1", "tool_response": {"stdout": "ok", "stderr": ""}}),
    );
    let evs = drain(&mut events);
    assert!(evs.iter().any(|b| matches!(
        b,
        EventBody::ApprovalResolved {
            n: 1,
            decision: ApprovalResolution::Pc,
            ..
        }
    )));
    assert_eq!(turn(&e), TurnState::Running);
}

#[test]
fn stop_denies_tools_until_confirmed() {
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = on_and_wait(&mut e);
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
fn stop_with_handed_back_approval_waits_for_the_pc() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "go");
    let p = permission(&mut e, "t1", "make");
    e.approval_wait_ended(SID, p.key, CloseReason::HookLost);
    let r = e.command(
        "dev",
        &cmd(CommandOp::TurnStop {
            s: SID.into(),
            generation: None,
        }),
    );
    assert!(r.message.unwrap().contains("at the PC"));
    assert!(e.sessions[SID].rec.stop_requested);
    hook(
        &mut e,
        "PostToolUse",
        json!({"tool_name": "Bash", "tool_use_id": "t1", "tool_response": {}}),
    );
    let out = done(hook(
        &mut e,
        "PreToolUse",
        json!({"tool_name": "Bash", "tool_input": {"command": "x"}, "tool_use_id": "t2"}),
    ))
    .unwrap();
    assert_eq!(out["hookSpecificOutput"]["permissionDecision"], "deny");
    assert_eq!(turn(&e), TurnState::Stopping);
}

#[test]
fn rc_off_releases_waits() {
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "go");
    let mut p = permission(&mut e, "t1", "make");
    let out = done(hook(
        &mut e,
        "UserPromptSubmit",
        json!({"prompt": "/denrei:off", "prompt_id": "p9"}),
    ))
    .unwrap();
    assert_eq!(out["decision"], "block");
    assert!(
        p.rx.try_recv().is_err(),
        "no decision: Claude asks in the terminal"
    );
    let evs = drain(&mut events);
    assert!(evs.iter().any(|b| matches!(
        b,
        EventBody::ApprovalResolved {
            decision: ApprovalResolution::HandedBack,
            ..
        }
    )));
    assert!(
        evs.iter()
            .any(|b| matches!(b, EventBody::SessionDisconnected { .. }))
    );
    let r = send(&mut e, "more");
    assert_eq!(r.code.as_deref(), Some("rc_off"));
    // Hooks of a session that is off do nothing.
    assert!(matches!(
        hook(&mut e, "Stop", json!({})),
        HookReply::Done(None)
    ));
}

#[test]
fn duplicate_command_has_one_effect() {
    let mut e = engine();
    let _w = on_and_wait(&mut e);
    let c = cmd(CommandOp::PromptSend {
        s: SID.into(),
        text: "once".into(),
        attachments: vec![],
        epoch: None,
        after_seq: None,
    });
    let a = e.command("dev", &c);
    let b = e.command("dev", &c);
    assert_eq!(a, b);
    assert_eq!(e.session(SID).unwrap().queue, 1);
}

#[test]
fn rejects_stale_and_old_epoch_commands() {
    let mut e = engine();
    let _w = on_and_wait(&mut e);
    let mut c = cmd(CommandOp::PromptSend {
        s: SID.into(),
        text: "x".into(),
        attachments: vec![],
        epoch: None,
        after_seq: None,
    });
    c.sent_at = now_ms() - 3_600_000;
    assert_eq!(e.command("dev", &c).code.as_deref(), Some("stale"));
    let mut c = cmd(CommandOp::PromptSend {
        s: SID.into(),
        text: "x".into(),
        attachments: vec![],
        epoch: None,
        after_seq: None,
    });
    c.sent_at = e.sessions[SID].rec.rc_epoch_at - 1;
    assert_eq!(e.command("dev", &c).code.as_deref(), Some("old_epoch"));
}

#[test]
fn queue_limit() {
    let mut e = engine();
    let _w = on_and_wait(&mut e);
    hook(
        &mut e,
        "UserPromptSubmit",
        json!({"prompt": "busy", "prompt_id": "p1"}),
    );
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
    let _w = on_and_wait(&mut e);
    hook(
        &mut e,
        "UserPromptSubmit",
        json!({"prompt": "busy", "prompt_id": "p1"}),
    );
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
    let _w = on_and_wait(&mut e);
    hook(
        &mut e,
        "UserPromptSubmit",
        json!({"prompt": "busy", "prompt_id": "p1"}),
    );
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
fn unsafe_mode_is_refused() {
    let mut e = engine();
    let out = done(hook(
        &mut e,
        "UserPromptSubmit",
        json!({"prompt": "/denrei:on", "permission_mode": "bypassPermissions"}),
    ))
    .unwrap();
    assert_eq!(out["decision"], "block");
    assert!(e.session(SID).is_none());
}

#[test]
fn status_and_unknown_session() {
    let mut e = engine();
    let out = done(hook(
        &mut e,
        "UserPromptSubmit",
        json!({"prompt": "/denrei:status"}),
    ))
    .unwrap();
    assert!(out["reason"].as_str().unwrap().starts_with("denrei: off"));
    // Hooks for sessions that were never connected are free.
    assert!(matches!(
        hook(&mut e, "PreToolUse", json!({"tool_name": "Bash"})),
        HookReply::Done(None)
    ));
    assert!(e.session(SID).is_none());
}

#[test]
fn session_end_closes() {
    let mut e = engine();
    let _w = on_and_wait(&mut e);
    assert!(send(&mut e, "pending").ok);
    hook(&mut e, "SessionEnd", json!({"reason": "exit"}));
    let s = e.session(SID).unwrap();
    assert_eq!(s.status, SessionStatus::Closed);
    assert!(!s.rc);
    assert_eq!(s.queue, 0);
    assert!(e.summaries().is_empty());
}

#[test]
fn restart_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        let mut w = on_and_wait(&mut e);
        deliver(&mut e, &mut w, "go");
        let _p = permission(&mut e, "t1", "make");
        assert!(send(&mut e, "queued").ok);
    }
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    let s = e.session(SID).unwrap();
    assert!(s.rc);
    assert!(!s.synced);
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
    // Unsynced: instructions are refused until a hook arrives.
    assert_eq!(send(&mut e, "x").code.as_deref(), Some("unsynced"));
    hook(
        &mut e,
        "PostToolUse",
        json!({"tool_name": "Bash", "tool_use_id": "t1", "tool_response": {}}),
    );
    assert!(e.session(SID).unwrap().synced);
    assert_eq!(turn(&e), TurnState::Running);
}

#[test]
fn a_decision_the_hook_never_took_before_a_restart_is_no_longer_waiting() {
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
        let mut w = on_and_wait(&mut e);
        deliver(&mut e, &mut w, "go");
        // Taken by its hook.
        let p = permission(&mut e, "t1", "make");
        assert!(decide(&mut e, 1).ok);
        e.decision_delivered(p.key);
        // Decided and recorded, then the daemon stopped before the hook took it.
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
fn the_first_stop_after_a_restart_ends_a_new_turn_its_reply_belongs_to() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        let mut w = on_and_wait(&mut e);
        deliver(&mut e, &mut w, "go");
    }
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    let before = e.sessions[SID].rec.turn_gen;
    let mut events = e.subscribe();
    hook(
        &mut e,
        "Stop",
        json!({"last_assistant_message": "Shall I go on?"}),
    );
    let evs = drain(&mut events);
    let started = evs.iter().position(|b| {
        matches!(b, EventBody::TurnUpdated { state: TurnState::Running, generation, .. } if *generation == before + 1)
    });
    let reply = evs
        .iter()
        .position(|b| matches!(b, EventBody::MessageAssistant { is_final: true, .. }));
    assert!(started.unwrap() < reply.unwrap(), "{evs:?}");
    assert_eq!(turn(&e), TurnState::Idle);
    assert_eq!(e.sessions[SID].rec.turn_gen, before + 1);
}

#[test]
fn welcome_resumes_from_cursor() {
    let mut e = engine();
    let _w = on_and_wait(&mut e);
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
    let mut w = on_and_wait(&mut e);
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
        let mut w = on_and_wait(&mut e);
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
fn oversized_approval_is_left_to_the_pc() {
    let mut e = engine();
    let _w = on_and_wait(&mut e);
    assert!(send(&mut e, "go").ok);
    let mut events = e.subscribe();
    for extra in [
        json!({"tool_name": "Bash", "tool_input": {"command": "x".repeat(MAX_APPROVAL_INPUT + 1)}}),
        json!({"tool_name": "Write", "tool_input": {"file_path": "/tmp/a", "content": null}, "denrei_omitted": ["/tool_input/content"]}),
    ] {
        // No answer: Claude Code shows its own prompt at the PC.
        assert_eq!(done(hook(&mut e, "PermissionRequest", extra)), None);
    }
    let evs = drain(&mut events);
    let notices: Vec<_> = evs
        .iter()
        .filter_map(|b| match b {
            EventBody::Notice { code, detail, .. } if code == "approval.at_pc" => detail.clone(),
            _ => None,
        })
        .collect();
    assert_eq!(notices.len(), 2);
    // Why, by code, and the tool's summary.
    assert_eq!(notices[1]["code"], "approval_at_pc");
    assert_eq!(notices[1]["why"], "too_large");
    assert_eq!(notices[1]["summary"], "Write /tmp/a");
    assert!(
        !evs.iter()
            .any(|b| matches!(b, EventBody::ApprovalRequested { .. }))
    );
}

#[test]
fn stop_waits_for_an_approval_shown_only_at_the_pc() {
    let mut e = engine();
    let _w = on_and_wait(&mut e);
    assert!(send(&mut e, "go").ok);
    let tool_input = json!({"command": "x".repeat(MAX_APPROVAL_INPUT + 1)});
    hook(
        &mut e,
        "PreToolUse",
        json!({"tool_name": "Bash", "tool_input": tool_input, "tool_use_id": "t1"}),
    );
    assert_eq!(
        done(hook(
            &mut e,
            "PermissionRequest",
            json!({"tool_name": "Bash", "tool_input": tool_input})
        )),
        None
    );
    let r = e.command(
        "dev",
        &cmd(CommandOp::TurnStop {
            s: SID.into(),
            generation: None,
        }),
    );
    assert!(r.message.unwrap().contains("waiting at the PC"), "deferred");
    // A parallel request meanwhile is denied, not offered to devices.
    let out = done(hook(
        &mut e,
        "PermissionRequest",
        json!({"tool_name": "Bash", "tool_input": {"command": "ls"}}),
    ))
    .unwrap();
    assert_eq!(out["hookSpecificOutput"]["decision"]["behavior"], "deny");
    // Allowed at the PC: the tool ran; the next tool is denied by the deferred stop.
    hook(
        &mut e,
        "PostToolUse",
        json!({"tool_name": "Bash", "tool_use_id": "t1", "tool_response": {}}),
    );
    let out = done(hook(
        &mut e,
        "PreToolUse",
        json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_use_id": "t2"}),
    ))
    .unwrap();
    assert_eq!(out["hookSpecificOutput"]["permissionDecision"], "deny");
}

#[test]
fn a_stop_naming_its_turn_stops_only_that_turn() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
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
    e.command(
        "dev",
        &cmd(CommandOp::PromptSend {
            s: SID.into(),
            text: "next".into(),
            attachments: vec![],
            epoch: Some(epoch),
            after_seq: Some(after_seq),
        }),
    )
}

#[test]
fn a_reply_is_bound_to_the_epoch_and_the_turns_it_saw() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "go");
    let epoch = e.sessions[SID].rec.rc_epoch;
    let seen = e.sessions[SID].rec.last_seq;
    let r = bound_reply(&mut e, epoch + 1, seen);
    assert_eq!(r.code.as_deref(), Some("old_epoch"));
    assert_eq!(e.session(SID).unwrap().queue, 0);
    // A turn started from a device doesn't make a reply late.
    let r = bound_reply(&mut e, epoch, seen);
    assert!(r.ok, "{r:?}");
    assert_eq!(e.session(SID).unwrap().queue, 1);
    // A turn started at the PC after the event the reply answers does.
    hook(&mut e, "Stop", json!({"last_assistant_message": "ok"}));
    let before = e.sessions[SID].rec.last_seq;
    hook(
        &mut e,
        "UserPromptSubmit",
        json!({"prompt": "at the pc", "prompt_id": "p9"}),
    );
    assert_eq!(turn(&e), TurnState::Running);
    let r = bound_reply(&mut e, epoch, before);
    assert_eq!(r.code.as_deref(), Some("newer_turn"));
    let after = e.sessions[SID].rec.last_seq;
    let r = bound_reply(&mut e, epoch, after + 1);
    assert_eq!(r.code.as_deref(), Some("bad_request"), "no such event yet");
    assert!(bound_reply(&mut e, epoch, after).ok);
    assert_eq!(e.session(SID).unwrap().queue, 1);
    // Still queued when another turn starts at the PC: it no longer answers anything.
    let mut events = e.subscribe();
    hook(&mut e, "Stop", json!({"last_assistant_message": "ok"}));
    hook(
        &mut e,
        "UserPromptSubmit",
        json!({"prompt": "more at the pc", "prompt_id": "p10"}),
    );
    assert_eq!(e.session(SID).unwrap().queue, 0);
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
            s: SID.into(),
            text: "x".into(),
            attachments: vec![],
            epoch: Some(epoch),
            after_seq: None,
        }),
    );
    assert_eq!(r.code.as_deref(), Some("bad_request"));
}

#[test]
fn a_session_made_again_after_a_purge_starts_above_the_old_one() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "go");
    let old = (e.sessions[SID].rec.rc_epoch, e.sessions[SID].rec.turn_gen);
    hook(&mut e, "Stop", json!({"last_assistant_message": "ok"}));
    hook(&mut e, "SessionEnd", json!({}));
    {
        let s = e.sessions.get_mut(SID).unwrap();
        s.rec.status = SessionStatus::Closed;
        s.rec.closed_at = Some(0);
        e.dirty.insert(SID.into());
    }
    e.commit();
    e.maintenance();
    assert!(e.session(SID).is_none(), "purged");
    on_and_wait(&mut e);
    let s = &e.sessions[SID].rec;
    assert!(s.rc_epoch > old.0 && s.turn_gen > old.1, "{s:?}");
    assert!(bound_reply(&mut e, old.0, 1).code.as_deref() == Some("old_epoch"));
}

#[test]
fn a_turn_seen_first_in_a_tool_hook_ends_the_offer_of_a_bound_reply() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "go");
    let HookReply::StopWait(w) = hook(&mut e, "Stop", json!({"last_assistant_message": "ok"}))
    else {
        panic!()
    };
    let epoch = e.sessions[SID].rec.rc_epoch;
    let seen = e.sessions[SID].rec.last_seq;
    assert!(bound_reply(&mut e, epoch, seen).ok);
    let StopPoll::Deliver(d) = e.stop_poll(&w.sid, w.waiter) else {
        panic!("expected an offer")
    };
    // Input typed at the PC during the wait: its first hook is a tool's.
    done(hook(
        &mut e,
        "PreToolUse",
        json!({"tool_name": "Read", "tool_input": {"file_path": "/x"}, "tool_use_id": "t9"}),
    ));
    assert_eq!(turn(&e), TurnState::Running);
    assert!(e.confirm_delivery(&d).is_none(), "no longer offered");
    assert_eq!(
        e.session(SID).unwrap().queue,
        0,
        "it answered an earlier turn"
    );
}

#[test]
fn an_idle_prompt_read_during_a_newer_turn_is_dropped() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "go");
    let mut events = e.subscribe();
    let idle =
        json!({"notification_type": "idle_prompt", "message": "Claude is waiting for your input"});
    hook(&mut e, "Notification", idle.clone());
    assert_eq!(turn(&e), TurnState::Running);
    let idle_notice = |evs: &[EventBody]| {
        evs.iter()
            .any(|b| matches!(b, EventBody::Notice { code, .. } if code == "agent.idle_prompt"))
    };
    assert!(!idle_notice(&drain(&mut events)));
    // Arrived before that turn and the next started and ended: about an earlier one.
    let arrived = e.sessions[SID].rec.turn_gen - 1;
    let HookReply::StopWait(w) = hook(&mut e, "Stop", json!({"last_assistant_message": "ok"}))
    else {
        panic!()
    };
    e.stop_wait_ended(&w.sid, w.waiter);
    assert!(e.sessions[SID].waiter.is_none());
    drain(&mut events);
    let call = |turn_gen| HookCall {
        agent: Agent::Claude,
        event: "Notification".into(),
        input: input(idle.clone()),
        diff: None,
        diff_token: None,
        sandbox: None,
        transcript: None,
        turn_gen,
        base: None,
        arrival: None,
    };
    e.hook(call(Some(arrived)));
    assert!(!idle_notice(&drain(&mut events)));
    e.hook(call(Some(e.sessions[SID].rec.turn_gen)));
    assert!(idle_notice(&drain(&mut events)));
}

#[test]
fn a_claude_turn_first_seen_at_its_stop_drops_replies_to_the_one_before() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "go");
    let HookReply::StopWait(w) = hook(
        &mut e,
        "Stop",
        json!({"last_assistant_message": "Shall I go on?"}),
    ) else {
        panic!()
    };
    let epoch = e.sessions[SID].rec.rc_epoch;
    let asked = e.sessions[SID].rec.last_seq;
    // Typed at the PC during the wait: the wait ends, no prompt hook comes.
    e.stop_wait_ended(&w.sid, w.waiter);
    assert!(bound_reply(&mut e, epoch, asked).ok);
    let gen_ = e.sessions[SID].rec.turn_gen;
    let reply = hook(
        &mut e,
        "Stop",
        json!({"last_assistant_message": "Done at the PC."}),
    );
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
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let (epoch, asked) = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        let mut w = on_and_wait(&mut e);
        hook(
            &mut e,
            "UserPromptSubmit",
            json!({"prompt": "at the pc", "prompt_id": "p1"}),
        );
        hook(
            &mut e,
            "Stop",
            json!({"last_assistant_message": "Shall I?"}),
        );
        let asked = e.sessions[SID].rec.last_seq;
        let _ = &mut w;
        (e.sessions[SID].rec.rc_epoch, asked)
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    assert!(e.sessions[SID].pc_turn_seq < asked);
    hook(
        &mut e,
        "Stop",
        json!({"last_assistant_message": "Shall I?"}),
    );
    // The Stop after the gap started a newer turn: the reply is late now.
    assert_eq!(
        bound_reply(&mut e, epoch, asked).code.as_deref(),
        Some("newer_turn")
    );
}

#[test]
fn a_stop_from_before_a_newer_turn_is_ignored() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "go");
    let arrived = e.sessions[SID].rec.turn_gen;
    // Handled only after a newer turn began at the PC.
    hook(
        &mut e,
        "UserPromptSubmit",
        json!({"prompt": "at the pc", "prompt_id": "p5"}),
    );
    let reply = e.hook(HookCall {
        agent: Agent::Claude,
        event: "Stop".into(),
        input: input(json!({"last_assistant_message": "old"})),
        diff: None,
        diff_token: None,
        sandbox: None,
        transcript: None,
        turn_gen: Some(arrived),
        base: None,
        arrival: None,
    });
    assert!(matches!(reply, HookReply::Done(None)));
    assert_eq!(turn(&e), TurnState::Running);
}

#[test]
fn a_stop_from_before_a_newer_turn_leaves_its_stop_after_rc_off() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "go");
    let arrived = e.sessions[SID].rec.turn_gen;
    hook(
        &mut e,
        "UserPromptSubmit",
        json!({"prompt": "at the pc", "prompt_id": "p5"}),
    );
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
    let reply = e.hook(HookCall {
        agent: Agent::Claude,
        event: "Stop".into(),
        input: input(json!({"last_assistant_message": "old"})),
        diff: None,
        diff_token: None,
        sandbox: None,
        transcript: None,
        turn_gen: Some(arrived),
        base: None,
        arrival: None,
    });
    assert!(matches!(reply, HookReply::Done(None)));
    assert_eq!(turn(&e), TurnState::Stopping);
}

#[test]
fn a_stop_bound_to_a_turn_that_ended_leaves_the_queue() {
    let mut e = engine();
    let w = on_and_wait(&mut e);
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
fn a_permission_request_read_while_a_newer_turn_began_is_left_to_the_pc() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "go");
    let arrived = e.sessions[SID].rec.turn_gen;
    hook(
        &mut e,
        "UserPromptSubmit",
        json!({"prompt": "at the pc", "prompt_id": "p5"}),
    );
    // Read in its own turn, in a mode that turns rc off: not current, so rc stays on.
    let mut old = input(
        json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "permission_mode": "bypassPermissions"}),
    );
    old.as_object_mut().unwrap().remove("prompt_id");
    let reply = e.hook(HookCall {
        agent: Agent::Claude,
        event: "PermissionRequest".into(),
        input: old,
        diff: None,
        diff_token: None,
        sandbox: None,
        transcript: None,
        turn_gen: Some(arrived),
        base: None,
        arrival: None,
    });
    assert!(matches!(reply, HookReply::Done(None)));
    assert!(e.sessions[SID].approvals.is_empty());
    assert!(e.session(SID).unwrap().rc);
}

#[test]
fn a_write_without_its_diff_is_shown_as_not_available() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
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
fn a_stop_denies_a_tool_hook_whose_turn_is_unclear() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "go");
    let arrived = e.sessions[SID].rec.turn_gen;
    hook(
        &mut e,
        "UserPromptSubmit",
        json!({"prompt": "at the pc", "prompt_id": "p5"}),
    );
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
            agent: Agent::Claude,
            event: event.into(),
            input: input(json!({"tool_name": "Bash", "tool_input": {"command": "ls"}})),
            diff: None,
            diff_token: None,
            sandbox: None,
            transcript: None,
            turn_gen: Some(arrived),
            base: None,
            arrival: None,
        });
        let out = done(reply).expect("denied");
        assert!(out.to_string().contains("deny"), "{event}: {out}");
    }
    assert!(e.sessions[SID].approvals.is_empty());
}

#[test]
fn an_edit_without_its_diff_is_shown_as_not_available() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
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
fn requests_left_to_the_pc_are_kept_within_a_bound() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "go");
    for i in 0..(MAX_HANDED_BACK + 5) {
        let _p = permission(&mut e, &format!("t{i}"), "ls");
        e.sessions
            .get_mut(SID)
            .unwrap()
            .approvals
            .iter_mut()
            .for_each(|a| {
                a.device_open = false;
                a.tx = None;
            });
    }
    assert!(e.sessions[SID].approvals.len() <= MAX_HANDED_BACK);
    // Those forgotten are closed in the store too, so a restart doesn't load them all.
    assert!(e.store.pending_approvals().unwrap().len() <= MAX_HANDED_BACK);
}

#[test]
fn a_second_stop_keeps_what_was_queued_after_the_first() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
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
fn a_second_stop_keeps_what_was_queued_after_a_deferred_one() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "go");
    let _p = permission(&mut e, "t1", "ls");
    // Handed back to the PC: a stop now waits for its answer.
    e.sessions
        .get_mut(SID)
        .unwrap()
        .approvals
        .iter_mut()
        .for_each(|a| {
            a.device_open = false;
            a.tx = None;
        });
    let stop = || {
        cmd(CommandOp::TurnStop {
            s: SID.into(),
            generation: None,
        })
    };
    assert!(e.command("dev", &stop()).ok);
    assert!(e.sessions[SID].rec.stop_requested);
    assert!(send(&mut e, "next").ok);
    let r = e.command("dev", &stop());
    assert_eq!(r.message.as_deref(), Some("already stopping"));
    assert_eq!(e.session(SID).unwrap().queue, 1);
}

#[test]
fn a_notebook_edit_is_shown_as_partial() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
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
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "go");
    let mut waits = Vec::new();
    for i in 0..MAX_WAITING {
        waits.push(permission(&mut e, &format!("t{i}"), "ls"));
    }
    let reply = hook(
        &mut e,
        "PermissionRequest",
        json!({"tool_name": "Bash", "tool_input": {"command": "ls"}}),
    );
    assert!(matches!(reply, HookReply::Done(None)), "left to the PC");
    // Kept, so a stop waits for the PC's answer to it.
    assert!(e.sessions[SID].approvals.iter().any(|a| !a.device_open));
}

#[test]
fn a_held_request_handed_back_is_still_followed_for_a_stop() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "go");
    let _a = permission(&mut e, "t1", "ls");
    let _b = permission(&mut e, "t2", "pwd");
    assert_eq!(e.sessions[SID].approvals.len(), 2);
    e.hand_back_approvals(SID);
    let s = &e.sessions[SID];
    assert_eq!(s.approvals.len(), 2, "the held one too");
    assert!(s.approvals.iter().all(|a| !a.device_open));
}

#[test]
fn open_approvals_are_read_back_from_the_log() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "go");
    let _p = permission(&mut e, "t1", "ls");
    let open = e.open_approval_events();
    assert_eq!(open.len(), 1);
    let EventBody::ApprovalRequested { n, .. } = open[0].body else {
        panic!("{:?}", open[0].body)
    };
    assert_eq!(Some(n), e.sessions[SID].open_approval().and_then(|a| a.n));
}

#[test]
fn a_device_counts_as_shown_an_event_after_3_s_in_the_foreground() {
    let mut e = engine();
    let ch = e.channel_opened(Some("phone"));
    e.channel_caught_up(ch);
    let opened = now_ms();
    let at = opened - 10_000;
    // In the foreground for less than 3 s after it: not known yet.
    match e.device_saw("phone", at, opened) {
        Seen::NotYet(when) => assert!(when >= opened + SEEN_AFTER_MS - 1000),
        other => panic!("{other:?}"),
    }
    assert_eq!(e.device_saw("phone", at, opened + 5000), Seen::Yes);
    // Left within the 3 s (the app ignores events while it closes): not shown.
    e.channel_foreground(ch, false);
    assert_eq!(e.device_saw("phone", now_ms() - 1, now_ms()), Seen::No);
    assert_eq!(e.device_saw("other", at, opened), Seen::No);
    e.channel_closed(ch);
    assert_eq!(
        e.device_saw("phone", now_ms() - 1, now_ms() + 10_000),
        Seen::No
    );
}

#[test]
fn a_decision_bound_to_a_digest_applies_only_to_that_input() {
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = on_and_wait(&mut e);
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
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "go");

    // Unchanged: the allow goes through.
    let (mut p, digest) = edit_request(&mut e, &mut events, file);
    assert!(allow(&mut e, 1, &digest).ok);
    e.commit();
    assert!(matches!(p.rx.try_recv(), Ok(PermOutcome::Allow { .. })));

    // Changed after it was shown: refused, and handed to the PC.
    let (mut p, digest) = edit_request(&mut e, &mut events, file);
    std::fs::write(&path, "a\nc\n").unwrap();
    let r = allow(&mut e, 2, &digest);
    assert_eq!(r.code.as_deref(), Some("changed"), "{r:?}");
    assert!(drain(&mut events).iter().any(|b| matches!(
        b,
        EventBody::ApprovalResolved {
            n: 2,
            decision: ApprovalResolution::HandedBack,
            ..
        }
    )));
    e.commit();
    assert!(p.rx.try_recv().is_err(), "no decision reaches the hook");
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
fn a_decision_whose_hook_went_away_is_shown_as_no_longer_waiting() {
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = on_and_wait(&mut e);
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
    // The hook's end handled after the decision.
    e.approval_wait_ended(SID, p.key, CloseReason::HookLost);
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
    // One the hook took stays as decided.
    let p = permission(&mut e, "t2", "make test");
    assert!(decide(&mut e, 2).ok);
    e.decision_delivered(p.key);
    drain(&mut events);
    e.decision_undelivered(SID, p.key);
    assert!(drain(&mut events).is_empty());
}

#[test]
fn a_first_rc_on_handled_after_a_later_rc_off_leaves_rc_off() {
    let mut e = engine();
    let typed = |name: &str, prompt_id: &str, arrival: u64| HookCall {
        agent: Agent::Claude,
        event: "UserPromptExpansion".into(),
        input: input(
            json!({"command_name": name, "prompt": format!("/{name}"), "prompt_id": prompt_id}),
        ),
        diff: None,
        diff_token: None,
        sandbox: None,
        transcript: None,
        turn_gen: None,
        base: None,
        arrival: Some(arrival),
    };
    let first = next_arrival();
    let second = next_arrival();
    // The session isn't known yet when the rc off is handled.
    e.hook(typed("denrei:off", "p2", second));
    let out = done(e.hook(typed("denrei:on", "p1", first))).unwrap();
    assert_eq!(out["decision"], "block", "{out}");
    assert!(e.sessions.get(SID).is_none_or(|s| !s.rec.rc));
}

#[test]
fn an_allow_of_an_edit_of_a_file_too_large_to_read_fails() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.bin");
    std::fs::write(&path, vec![b'a'; 4 * 1024 * 1024 + 1]).unwrap();
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "go");
    let (_p, digest) = edit_request(&mut e, &mut events, path.to_str().unwrap());
    // Its metadata can't tell whether it changed.
    assert_eq!(allow(&mut e, 1, &digest).code.as_deref(), Some("changed"));
}

#[test]
fn an_allow_of_an_edit_whose_file_was_not_read_fails() {
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "go");
    // As when no read finished in time.
    let reply = e.hook(HookCall {
        agent: Agent::Claude,
        event: "PermissionRequest".into(),
        input: input(
            json!({"tool_name": "Write", "tool_input": {"file_path": "/w/a.txt", "content": "x"}}),
        ),
        diff: None,
        diff_token: None,
        sandbox: None,
        transcript: None,
        turn_gen: None,
        base: None,
        arrival: None,
    });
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

#[test]
fn push_prefs_are_stored_per_paired_device_and_app_state_needs_a_channel() {
    let mut e = engine();
    let prefs = |e: &mut Engine, who: Option<&str>, v: Value| {
        e.run_command("phone", who, &cmd(CommandOp::PushPrefs { prefs: v }), None)
    };
    let r = prefs(&mut e, None, json!({}));
    assert_eq!(r.code.as_deref(), Some("not_paired"));
    let r = prefs(
        &mut e,
        Some("dev1"),
        json!({"turn": "all", "quiet": {"start": 1320, "end": 420, "utc_offset": 32400}}),
    );
    assert!(r.ok, "{r:?}");
    let stored = &r.data.as_ref().unwrap()["prefs"];
    assert_eq!(stored["turn"], "all");
    assert_eq!(stored["approval"], true);
    assert_eq!(e.push_prefs("dev1").turn, TurnPref::All);
    assert_eq!(e.push_prefs("dev2"), PushPrefs::default());
    for bad in [
        json!({"turn": "some"}),
        json!({"approval": 1}),
        json!({"quiet": {"start": 1440, "end": 0, "utc_offset": 0}}),
        json!({"quiet": {"start": 0, "end": 1, "utc_offset": 50401}}),
        json!({"live_activity": "full"}),
        json!([]),
    ] {
        let r = prefs(&mut e, Some("dev1"), bad.clone());
        assert_eq!(r.code.as_deref(), Some("bad_request"), "{bad}");
    }
    assert_eq!(e.push_prefs("dev1").turn, TurnPref::All, "unchanged");
    let r = e.run_command(
        "phone",
        Some("dev1"),
        &cmd(CommandOp::AppState { foreground: false }),
        None,
    );
    assert_eq!(r.code.as_deref(), Some("not_allowed"));
}

#[test]
fn quiet_hours_wrap_past_midnight_in_local_time() {
    let q = Quiet {
        start: 22 * 60,
        end: 7 * 60,
        utc_offset: 9 * 3600,
    };
    let at = |h: u64, m: u64| (h * 3600 + m * 60 + 86_400 * 20_000 - 9 * 3600) % (86_400 * 20_000);
    assert!(q.contains(at(23, 0)));
    assert!(q.contains(at(6, 59)));
    assert!(!q.contains(at(7, 0)));
    assert!(!q.contains(at(12, 0)));
    assert!(q.contains(at(22, 0)));
    let day = Quiet {
        start: 9 * 60,
        end: 17 * 60,
        utc_offset: 0,
    };
    assert!(day.contains(10 * 3600));
    assert!(!day.contains(18 * 3600));
    assert!(
        !Quiet {
            start: 5,
            end: 5,
            utc_offset: 0
        }
        .contains(5 * 60)
    );
}

#[test]
fn foreground_follows_app_state_and_closing() {
    let mut e = engine();
    let a = e.channel_opened(Some("dev1"));
    let local = e.channel_opened(None);
    // While the backlog is still being sent, what the app shows isn't current.
    assert!(!e.device_in_foreground("dev1"));
    e.channel_caught_up(a);
    assert!(e.device_in_foreground("dev1"));
    e.channel_foreground(a, false);
    assert!(!e.device_in_foreground("dev1"));
    e.channel_foreground(a, true);
    e.channel_closed(a);
    assert!(!e.device_in_foreground("dev1"));
    assert_eq!(e.clients(), 1);
    e.channel_closed(local);
    assert_eq!(e.clients(), 0);
}

#[test]
fn a_push_token_is_committed_only_before_its_not_after() {
    let mut e = engine();
    let token = |t: &str| PushToken {
        token: Some(t.repeat(16)),
        env: "sandbox".into(),
        topic: "com.example.denrei.mac".into(),
        gateway: None,
    };
    assert_eq!(
        e.set_push_token(&token("a1"), 1_000, || 999).unwrap(),
        TokenApplied::Applied { changed: true }
    );
    // At not_after itself, still in time.
    assert_eq!(
        e.set_push_token(&token("b2"), 1_000, || 1_000).unwrap(),
        TokenApplied::Applied { changed: true }
    );
    // The clock read right before the write has passed it: nothing is written, even though
    // the request was in time when it was read.
    assert_eq!(
        e.set_push_token(&token("c3"), 1_000, || 1_001).unwrap(),
        TokenApplied::Expired
    );
    assert_eq!(e.push_token(), Some(token("b2")));
    // The same registration again changes nothing.
    assert_eq!(
        e.set_push_token(&token("b2"), 2_000, || 1_500).unwrap(),
        TokenApplied::Applied { changed: false }
    );
}

#[test]
fn a_push_token_stored_with_a_seq_reads_the_same() {
    let mut e = engine();
    let old = json!({"token": null, "env": "sandbox", "topic": "com.example.denrei.mac", "gateway": null, "seq": u64::MAX});
    e.store.set_meta("push_token", &old.to_string()).unwrap();
    let t = e.push_token().unwrap();
    assert_eq!(t.env, "sandbox");
    assert_eq!(
        e.set_push_token(&t, 10, || 5).unwrap(),
        TokenApplied::Applied { changed: false }
    );
}

mod attachments;
mod background;
mod codex;
mod fuzz;
mod launch_settings;
mod launching;
mod live;
mod overtaken;
mod tail;

#[test]
fn the_transcript_is_read_outside_the_engine() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.jsonl");
    let at = path.to_str().unwrap().to_owned();
    let said = |t: &str| json!({"type": "assistant", "message": {"content": [{"type": "text", "text": t}]}});
    let mut f = std::fs::File::create(&path).unwrap();
    writeln!(
        f,
        "{}",
        json!({"type": "user", "message": {"content": "earlier"}})
    )
    .unwrap();
    writeln!(f, "{}", said("before rc on")).unwrap();
    let mut e = engine();
    let mut events = e.subscribe();
    let on = input(json!({"prompt": "/denrei:on", "transcript_path": at}));
    // rc on shows the last exchange from a read the caller did, and mirrors only what follows.
    assert_eq!(
        e.transcript_wanted(Agent::Claude, "UserPromptSubmit", &on),
        Some(transcript::Want::Start { path: at.clone() })
    );
    hook(
        &mut e,
        "UserPromptSubmit",
        json!({"prompt": "/denrei:on", "transcript_path": at}),
    );
    let evs = drain(&mut events);
    assert!(evs.iter().any(|b| matches!(b,
        EventBody::SessionConnected { last_prompt: Some(p), last_reply: Some(r), .. }
            if p == "earlier" && r == "before rc on")));
    hook(&mut e, "Stop", json!({"last_assistant_message": "on"}));
    drain(&mut events);

    writeln!(f, "{}", said("working on it")).unwrap();
    let tool = input(json!({"tool_name": "Bash", "tool_input": {"command": "ls"}}));
    let stale = e
        .transcript_wanted(Agent::Claude, "PreToolUse", &tool)
        .unwrap()
        .read();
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
    // A read from before another hook's read is dropped, not mirrored twice.
    e.hook(HookCall {
        agent: Agent::Claude,
        event: "PostToolUse".into(),
        input: tool,
        diff: None,
        diff_token: None,
        sandbox: None,
        transcript: Some(stale),
        turn_gen: None,
        base: None,
        arrival: None,
    });
    assert!(texts(&drain(&mut events)).is_empty());

    // Without a read (it took too long), rc on mirrors from the end the next hook finds.
    let mut e = engine();
    let mut events = e.subscribe();
    e.hook(HookCall {
        agent: Agent::Claude,
        event: "UserPromptSubmit".into(),
        input: on,
        diff: None,
        diff_token: None,
        sandbox: None,
        transcript: None,
        turn_gen: None,
        base: None,
        arrival: None,
    });
    hook(&mut e, "Stop", json!({"last_assistant_message": "on"}));
    hook(
        &mut e,
        "PreToolUse",
        json!({"tool_name": "Bash", "tool_input": {"command": "ls"}}),
    );
    writeln!(f, "{}", said("after")).unwrap();
    hook(
        &mut e,
        "PreToolUse",
        json!({"tool_name": "Bash", "tool_input": {"command": "ls"}}),
    );
    assert_eq!(texts(&drain(&mut events)), vec!["after"]);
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
    // No binding is used, so no device is given an address through the gateway.
    assert!(e.current_binding(crate::util::now_secs()).is_none());
}

#[test]
fn only_an_approval_in_a_turn_started_at_the_pc_watches_for_input_there() {
    // From a device: devices have it until a decision or the stop wait.
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "go");
    assert!(!permission(&mut e, "t1", "make").at_pc);
    // Typed at the PC.
    let mut e = engine();
    let w = on_and_wait(&mut e);
    drop(w);
    hook(&mut e, "UserPromptSubmit", json!({"prompt": "build it"}));
    assert_eq!(e.sessions[SID].rec.turn_origin, Some(Origin::Pc));
    assert!(permission(&mut e, "t1", "make").at_pc);
    // Unless the configuration says not to.
    let config = Config {
        return_on_input: false,
        ..Default::default()
    };
    let mut e = Engine::new(config, Store::open_in_memory().unwrap()).unwrap();
    let w = on_and_wait(&mut e);
    drop(w);
    hook(&mut e, "UserPromptSubmit", json!({"prompt": "build it"}));
    assert!(!permission(&mut e, "t1", "make").at_pc);
}

#[test]
fn input_at_the_mac_seen_by_a_held_approval_hands_back_all_of_them() {
    let mut e = engine();
    let w = on_and_wait(&mut e);
    drop(w);
    hook(&mut e, "UserPromptSubmit", json!({"prompt": "build it"}));
    let mut open = permission(&mut e, "t1", "make");
    let mut held = permission(&mut e, "t2", "make test");
    // The held one's wait saw the input first.
    e.approval_wait_ended(SID, held.key, CloseReason::AtTheMac);
    assert!(matches!(
        open.rx.try_recv(),
        Err(oneshot::error::TryRecvError::Closed)
    ));
    assert!(matches!(
        held.rx.try_recv(),
        Err(oneshot::error::TryRecvError::Closed)
    ));
    assert!(e.sessions[SID].approvals.iter().all(|a| !a.device_open));
}
