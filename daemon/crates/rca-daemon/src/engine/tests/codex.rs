//! The Codex adapter, driven by hook inputs in the shape Codex 0.177.4 sends them
//! (`fixtures/codex`, with placeholder paths).

use super::*;

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/codex");

struct Lab {
    _dir: tempfile::TempDir,
    rollout: std::path::PathBuf,
    sid: String,
}

impl Lab {
    /// A rollout copied from the fixture, which hooks then point at.
    fn new() -> Lab {
        let dir = tempfile::tempdir().unwrap();
        let rollout = dir.path().join("rollout.jsonl");
        std::fs::copy(format!("{FIXTURES}/rollout.jsonl"), &rollout).unwrap();
        let sid = format!(
            "codex:{}",
            fixture("interrupt")["session_id"].as_str().unwrap()
        );
        Lab {
            _dir: dir,
            rollout,
            sid,
        }
    }

    fn input(&self, name: &str) -> Value {
        let mut v = fixture(name);
        v["transcript_path"] = json!(self.rollout.to_str().unwrap());
        v
    }

    fn hook(&self, e: &mut Engine, name: &str) -> HookReply {
        self.hook_with(e, name, json!({}))
    }

    fn hook_with(&self, e: &mut Engine, name: &str, extra: Value) -> HookReply {
        let mut input = self.input(name);
        for (k, x) in extra.as_object().unwrap() {
            input[k] = x.clone();
        }
        let event = input["hook_event_name"].as_str().unwrap().to_owned();
        e.hook(HookCall {
            agent: Agent::Codex,
            event,
            input,
            diff: None,
            diff_token: None,
        })
    }

    /// Appends a turn whose `turn_context` carries `sandbox_policy`.
    fn new_turn_with(&self, sandbox_policy: Value) {
        use std::io::Write;
        let line = json!({"type": "turn_context", "payload": {"approval_policy": "on-request", "sandbox_policy": sandbox_policy}});
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.rollout)
            .unwrap();
        writeln!(f, "{line}").unwrap();
    }

    fn send(&self, e: &mut Engine, text: &str) -> CommandResult {
        e.command(
            "dev",
            &cmd(CommandOp::PromptSend {
                s: self.sid.clone(),
                text: text.into(),
                attachments: vec![],
                epoch: None,
                after_seq: None,
            }),
        )
    }

    fn decide(&self, e: &mut Engine, n: i64, decision: Decision) -> CommandResult {
        e.command(
            "dev",
            &cmd(CommandOp::ApprovalDecide {
                s: self.sid.clone(),
                n,
                decision,
                reason: None,
                digest: None,
            }),
        )
    }

    /// `$rca:on`, then the one-line turn ends and the Stop hook waits.
    fn on_and_wait(&self, e: &mut Engine) -> StopWait {
        let out = done(self.hook(e, "user_prompt_submit_on")).unwrap();
        let context = out["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(context.contains("remote control is now ON"), "{out}");
        assert!(context.contains("then $rca:off"), "{context}");
        match self.hook(e, "stop_on") {
            HookReply::StopWait(w) => w,
            _ => panic!("expected a wait"),
        }
    }
}

fn fixture(name: &str) -> Value {
    let text = std::fs::read_to_string(format!("{FIXTURES}/{name}.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

#[test]
fn a_codex_session_end_to_end() {
    let lab = Lab::new();
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = lab.on_and_wait(&mut e);
    let s = e.session(&lab.sid).unwrap();
    assert!(s.rc);
    assert_eq!(s.agent, Agent::Codex);

    // The instruction goes back through the waiting Stop hook, marked as from rca.
    assert!(lab.send(&mut e, "Create hello.txt").ok);
    assert_eq!(w.rx.try_recv().unwrap(), WaitSignal::Wake);
    let StopPoll::Deliver(d) = e.stop_poll(&w.sid, w.waiter) else {
        panic!("expected a delivery")
    };
    let out = e.confirm_delivery(&d).unwrap();
    assert_eq!(out["decision"], "block");
    assert_eq!(out["reason"], "[rca] Create hello.txt");
    drain(&mut events);

    // apply_patch: the patch is the diff, and the text result carries the exit code.
    assert_eq!(done(lab.hook(&mut e, "pre_tool_use_apply_patch")), None);
    assert_eq!(done(lab.hook(&mut e, "post_tool_use_apply_patch")), None);
    let evs = drain(&mut events);
    assert!(evs.iter().any(|b| matches!(b,
        EventBody::ToolStarted { name, diff: Some(d), .. }
            if name == "apply_patch" && d.contains("*** Add File: hello.txt"))));
    assert!(evs.iter().any(|b| matches!(b,
        EventBody::ToolFinished { ok: true, excerpt: Some(x), .. } if x.contains("A hello.txt"))));

    // A request for escalation links to the call it reruns, though it adds a description.
    assert_eq!(done(lab.hook(&mut e, "pre_tool_use_bash")), None);
    let HookReply::PermWait(mut p) = lab.hook(&mut e, "permission_request") else {
        panic!("expected an approval wait")
    };
    let evs = drain(&mut events);
    assert!(evs.iter().any(|b| matches!(b,
        EventBody::ApprovalRequested { n: 1, options, command: Some(c), .. }
            if *options == vec![Decision::Allow, Decision::Deny]
                && c == "curl -sI https://example.com | head -1")));
    let a = &e.sessions[&lab.sid].approvals[0];
    assert_eq!(
        a.tool_use_id.as_deref(),
        fixture("pre_tool_use_bash")["tool_use_id"].as_str()
    );

    // Codex has no session-wide rule to add: allowed once, and reported as such.
    let r = lab.decide(&mut e, 1, Decision::AllowSession);
    assert!(r.ok, "{r:?}");
    assert!(r.message.as_deref().unwrap().contains("allowed once"));
    let out = permission_output(&p.rx.try_recv().unwrap());
    assert_eq!(
        out["hookSpecificOutput"]["decision"],
        json!({"behavior": "allow"})
    );
    let evs = drain(&mut events);
    assert!(evs.iter().any(|b| matches!(
        b,
        EventBody::ApprovalResolved {
            n: 1,
            decision: ApprovalResolution::Allow,
            ..
        }
    )));

    assert_eq!(done(lab.hook(&mut e, "post_tool_use_bash")), None);
    let evs = drain(&mut events);
    assert!(
        evs.iter().any(|b| matches!(b,
        EventBody::ToolFinished { ok: true, excerpt: Some(x), .. } if x.starts_with("HTTP/2 200")))
    );

    // The turn ends; its reply is mirrored and the Stop hook waits again.
    let HookReply::StopWait(w) = lab.hook(&mut e, "stop_done") else {
        panic!("expected a wait")
    };
    let evs = drain(&mut events);
    assert!(evs.iter().any(|b| matches!(b,
        EventBody::MessageAssistant { is_final: true, markdown } if markdown == "done")));

    // Esc at the PC: Codex reports an interrupt, which ends the wait.
    lab.hook(&mut e, "interrupt");
    assert_eq!(e.session(&lab.sid).unwrap().turn, TurnState::Idle);
    assert!(matches!(e.stop_poll(&w.sid, w.waiter), StopPoll::Release));

    lab.hook(&mut e, "session_end");
    assert_eq!(e.session(&lab.sid).unwrap().status, SessionStatus::Closed);
}

#[test]
fn status_and_off_are_spelled_for_codex() {
    let lab = Lab::new();
    let mut e = engine();
    let out = done(lab.hook_with(
        &mut e,
        "user_prompt_submit_on",
        json!({"prompt": "$rca:status"}),
    ))
    .unwrap();
    assert_eq!(out["decision"], "block");
    assert_eq!(
        out["reason"],
        "rca: off. Use $rca:on to connect this session."
    );
}

#[test]
fn the_desktop_apps_skill_link_turns_rc_on() {
    let lab = Lab::new();
    let mut e = engine();
    let prompt = "[$rca:on](/Users/u/.codex/plugins/cache/rca/rca/0.1.0/skills/on/SKILL.md)";
    let out =
        done(lab.hook_with(&mut e, "user_prompt_submit_on", json!({"prompt": prompt}))).unwrap();
    assert!(
        out["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("remote control is now ON")
    );
    assert!(e.session(&lab.sid).unwrap().rc);
}

#[test]
fn a_session_without_a_sandbox_is_refused() {
    let lab = Lab::new();
    lab.new_turn_with(json!({"type": "danger-full-access"}));
    let mut e = engine();
    let out = done(lab.hook(&mut e, "user_prompt_submit_on")).unwrap();
    assert_eq!(out["decision"], "block");
    assert!(
        out["reason"]
            .as_str()
            .unwrap()
            .contains("without a sandbox"),
        "{out}"
    );
    assert!(e.session(&lab.sid).is_none_or(|s| !s.rc));

    // Allowed when the config says so.
    let cfg = Config {
        allow_unsafe_modes: true,
        ..Config::default()
    };
    let mut e = Engine::new(cfg, Store::open_in_memory().unwrap()).unwrap();
    let _w = lab.on_and_wait(&mut e);
    assert!(e.session(&lab.sid).unwrap().rc);
}

#[test]
fn never_asking_for_approval_is_refused() {
    let lab = Lab::new();
    let mut e = engine();
    let out = done(lab.hook_with(
        &mut e,
        "user_prompt_submit_on",
        json!({"permission_mode": "bypassPermissions"}),
    ))
    .unwrap();
    assert_eq!(out["decision"], "block");
    assert!(
        out["reason"]
            .as_str()
            .unwrap()
            .contains("never asks for approval")
    );
}

#[test]
fn dropping_the_sandbox_later_turns_rc_off() {
    let lab = Lab::new();
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = lab.on_and_wait(&mut e);
    assert!(lab.send(&mut e, "go on").ok);
    // The next turn runs with full access (`/permissions` at the PC): nothing is delivered.
    lab.new_turn_with(json!({"type": "danger-full-access"}));
    assert_eq!(w.rx.try_recv().unwrap(), WaitSignal::Wake);
    assert!(!matches!(
        e.stop_poll(&w.sid, w.waiter),
        StopPoll::Deliver(_)
    ));
    let s = e.session(&lab.sid).unwrap();
    assert!(!s.rc);
    assert_eq!(s.queue, 0);
    let evs = drain(&mut events);
    assert!(evs.iter().any(|b| matches!(b,
        EventBody::Notice { code, text, .. }
            if code == "session.unsafe_mode" && text.contains("danger-full-access"))));
}

#[test]
fn an_unreadable_rollout_does_not_block() {
    let lab = Lab::new();
    std::fs::remove_file(&lab.rollout).unwrap();
    let mut e = engine();
    let _w = lab.on_and_wait(&mut e);
    assert!(e.session(&lab.sid).unwrap().rc);
}

#[test]
fn input_later_in_the_turn_of_rc_on_counts() {
    let lab = Lab::new();
    let mut e = engine();
    let mut events = e.subscribe();
    let _w = lab.on_and_wait(&mut e);
    drain(&mut events);
    // Typed at the PC while the Stop hook waits: Codex steers it into the same turn.
    let r = lab.hook_with(
        &mut e,
        "user_prompt_submit_on",
        json!({"prompt": "also check the tests"}),
    );
    assert_eq!(done(r), None);
    let evs = drain(&mut events);
    assert!(
        evs.iter().any(|b| matches!(b,
        EventBody::MessageUser { origin: Origin::Pc, text, .. } if text == "also check the tests"))
    );
    let out = done(lab.hook_with(
        &mut e,
        "user_prompt_submit_on",
        json!({"prompt": "$rca:off"}),
    ))
    .unwrap();
    assert_eq!(out["decision"], "block");
    assert!(!e.session(&lab.sid).unwrap().rc);
}

#[test]
fn an_allow_rechecks_the_sandbox() {
    let lab = Lab::new();
    let mut e = engine();
    let mut w = lab.on_and_wait(&mut e);
    assert!(lab.send(&mut e, "go").ok);
    assert_eq!(w.rx.try_recv().unwrap(), WaitSignal::Wake);
    let StopPoll::Deliver(d) = e.stop_poll(&w.sid, w.waiter) else {
        panic!("expected a delivery")
    };
    e.confirm_delivery(&d).unwrap();
    lab.hook(&mut e, "pre_tool_use_bash");
    let HookReply::PermWait(mut p) = lab.hook(&mut e, "permission_request") else {
        panic!("expected an approval wait")
    };
    // Meanwhile the session dropped its sandbox at the PC.
    lab.new_turn_with(json!({"type": "danger-full-access"}));
    let r = lab.decide(&mut e, 1, Decision::Allow);
    assert_eq!(r.code.as_deref(), Some("handed_back"), "{r:?}");
    assert!(!e.session(&lab.sid).unwrap().rc);
    // The hook gets no allow: Codex asks at the PC.
    assert!(p.rx.try_recv().is_err());
}

#[test]
fn a_delivery_rechecks_the_sandbox() {
    let lab = Lab::new();
    let mut e = engine();
    let mut w = lab.on_and_wait(&mut e);
    assert!(lab.send(&mut e, "go").ok);
    assert_eq!(w.rx.try_recv().unwrap(), WaitSignal::Wake);
    let StopPoll::Deliver(d) = e.stop_poll(&w.sid, w.waiter) else {
        panic!("expected a delivery")
    };
    lab.new_turn_with(json!({"type": "danger-full-access"}));
    assert_eq!(e.confirm_delivery(&d), None);
    assert!(!e.session(&lab.sid).unwrap().rc);
}

#[test]
fn the_rollout_the_latest_hook_named_is_rechecked() {
    let lab = Lab::new();
    let mut e = engine();
    let mut w = lab.on_and_wait(&mut e);
    assert!(lab.send(&mut e, "go").ok);
    assert_eq!(w.rx.try_recv().unwrap(), WaitSignal::Wake);
    let StopPoll::Deliver(d) = e.stop_poll(&w.sid, w.waiter) else {
        panic!("expected a delivery")
    };
    e.confirm_delivery(&d).unwrap();
    // The request names a rollout that can't be read yet: the check passes for now.
    let moved = lab._dir.path().join("moved.jsonl");
    let path = json!(moved.to_str().unwrap());
    lab.hook_with(
        &mut e,
        "pre_tool_use_bash",
        json!({"transcript_path": path}),
    );
    let HookReply::PermWait(_p) = lab.hook_with(
        &mut e,
        "permission_request",
        json!({"transcript_path": path}),
    ) else {
        panic!("expected an approval wait")
    };
    let line = json!({"type": "turn_context", "payload": {"sandbox_policy": {"type": "danger-full-access"}}});
    std::fs::write(&moved, format!("{line}\n")).unwrap();
    let r = lab.decide(&mut e, 1, Decision::Allow);
    assert_eq!(r.code.as_deref(), Some("handed_back"), "{r:?}");
}
