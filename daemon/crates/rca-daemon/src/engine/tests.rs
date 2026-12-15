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

/// Runs a hook as the control socket does, reading the transcript first if the engine
/// wants it.
fn hook(e: &mut Engine, event: &str, extra: Value) -> HookReply {
    let input = input(extra);
    let transcript = e
        .transcript_wanted(Agent::Claude, event, &input)
        .map(transcript::Want::read);
    e.hook(HookCall {
        agent: Agent::Claude,
        event: event.into(),
        input,
        diff: None,
        diff_token: None,
        sandbox: None,
        transcript,
    })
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
        json!({"command_name": "rca:on", "prompt": "/rca:on"}),
    ))
    .unwrap();
    assert!(
        out["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("remote control is now ON")
    );
    assert_eq!(
        done(hook(e, "UserPromptSubmit", json!({"prompt": "/rca:on"}))),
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
        json!({"decision": "block", "reason": "[rca] run the tests"})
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
            assert_eq!(d.text, "[rca] next");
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
        PermOutcome::Deny { message } => assert_eq!(message, "Denied from rca: no"),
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
        json!({"prompt": "/rca:off", "prompt_id": "p9"}),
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

#[test]
fn unsafe_mode_is_refused() {
    let mut e = engine();
    let out = done(hook(
        &mut e,
        "UserPromptSubmit",
        json!({"prompt": "/rca:on", "permission_mode": "bypassPermissions"}),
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
        json!({"prompt": "/rca:status"}),
    ))
    .unwrap();
    assert!(out["reason"].as_str().unwrap().starts_with("rca: off"));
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
    let db = dir.path().join("rca.db");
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
fn welcome_resumes_from_cursor() {
    let mut e = engine();
    let _w = on_and_wait(&mut e);
    let last = e.session(SID).unwrap().last_seq;
    let mut hello = Hello {
        app: Default::default(),
        clock: 0,
        resume: Default::default(),
        want: Default::default(),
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
fn oversized_approval_is_left_to_the_pc() {
    let mut e = engine();
    let _w = on_and_wait(&mut e);
    assert!(send(&mut e, "go").ok);
    let mut events = e.subscribe();
    for extra in [
        json!({"tool_name": "Bash", "tool_input": {"command": "x".repeat(MAX_APPROVAL_INPUT + 1)}}),
        json!({"tool_name": "Write", "tool_input": {"file_path": "/tmp/a", "content": null}, "rca_omitted": ["/tool_input/content"]}),
    ] {
        // No answer: Claude Code shows its own prompt at the PC.
        assert_eq!(done(hook(&mut e, "PermissionRequest", extra)), None);
    }
    let evs = drain(&mut events);
    let notices = evs
        .iter()
        .filter(|b| matches!(b, EventBody::Notice { code, .. } if code == "approval.at_pc"))
        .count();
    assert_eq!(notices, 2);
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

#[test]
fn binding_fields_that_cannot_be_checked_are_refused() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "go");
    let r = e.command(
        "dev",
        &cmd(CommandOp::PromptSend {
            s: SID.into(),
            text: "next".into(),
            attachments: vec![],
            epoch: Some(1),
            after_seq: Some(3),
        }),
    );
    assert_eq!(r.code.as_deref(), Some("unsupported"));
    assert_eq!(e.session(SID).unwrap().queue, 0);
    let _p = permission(&mut e, "t1", "make");
    let r = e.command(
        "dev",
        &cmd(CommandOp::ApprovalDecide {
            s: SID.into(),
            n: 1,
            decision: Decision::Allow,
            reason: None,
            digest: Some("abc".into()),
        }),
    );
    assert_eq!(r.code.as_deref(), Some("unsupported"));
    assert_eq!(turn(&e), TurnState::AwaitingApproval);
}

#[test]
fn a_push_token_is_committed_only_before_its_not_after() {
    let mut e = engine();
    let token = |t: &str| PushToken {
        token: Some(t.repeat(16)),
        env: "sandbox".into(),
        topic: "com.example.rca.mac".into(),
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
    let old = json!({"token": null, "env": "sandbox", "topic": "com.example.rca.mac", "gateway": null, "seq": u64::MAX});
    e.store.set_meta("push_token", &old.to_string()).unwrap();
    let t = e.push_token().unwrap();
    assert_eq!(t.env, "sandbox");
    assert_eq!(
        e.set_push_token(&t, 10, || 5).unwrap(),
        TokenApplied::Applied { changed: false }
    );
}

mod codex;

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
    let on = input(json!({"prompt": "/rca:on", "transcript_path": at}));
    // rc on shows the last exchange from a read the caller did, and mirrors only what follows.
    assert_eq!(
        e.transcript_wanted(Agent::Claude, "UserPromptSubmit", &on),
        Some(transcript::Want::Start { path: at.clone() })
    );
    hook(
        &mut e,
        "UserPromptSubmit",
        json!({"prompt": "/rca:on", "transcript_path": at}),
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
