//! The Codex adapter, driven by hook inputs in the shape Codex 0.177.4 sends them
//! (`fixtures/codex`, with placeholder paths). The rollout is read the way the control
//! socket does it: off the engine, before each hook and before each handover.

use super::*;

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/codex");

struct Lab {
    dir: tempfile::TempDir,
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
        Lab { dir, rollout, sid }
    }

    fn input(&self, name: &str) -> Value {
        let mut v = fixture(name);
        v["transcript_path"] = json!(self.rollout.to_str().unwrap());
        v
    }

    fn hook(&self, e: &mut Engine, name: &str) -> HookReply {
        self.hook_with(e, name, json!({}))
    }

    /// Runs a hook as the control socket does, reading the sandbox and the transcript first
    /// if the engine wants them.
    fn hook_with(&self, e: &mut Engine, name: &str, extra: Value) -> HookReply {
        let mut input = self.input(name);
        for (k, x) in extra.as_object().unwrap() {
            input[k] = x.clone();
        }
        let event = input["hook_event_name"].as_str().unwrap().to_owned();
        e.of_parent_turn(Agent::Codex, &mut input);
        let sandbox = e
            .sandbox_wanted(Agent::Codex, &event, &input)
            .map(|p| (p.clone(), crate::codex::sandbox(&p)));
        let transcript = e
            .transcript_wanted(Agent::Codex, &event, &input)
            .map(crate::transcript::Want::read);
        let base = read_base(e, Agent::Codex, &event, &input);
        e.hook(HookCall {
            agent: Agent::Codex,
            event,
            input,
            diff: None,
            diff_token: None,
            sandbox,
            transcript,
            turn_gen: None,
            base,
            arrival: None,
        })
    }

    /// As `hook_with`, with the turn generation read as the hook came in.
    fn hook_at_gen(&self, e: &mut Engine, name: &str, extra: Value) -> HookReply {
        let mut input = self.input(name);
        for (k, x) in extra.as_object().unwrap() {
            input[k] = x.clone();
        }
        let event = input["hook_event_name"].as_str().unwrap().to_owned();
        e.of_parent_turn(Agent::Codex, &mut input);
        let turn_gen = e.hook_turn_gen(Agent::Codex, &input);
        let base = read_base(e, Agent::Codex, &event, &input);
        let transcript = e
            .transcript_wanted(Agent::Codex, &event, &input)
            .map(crate::transcript::Want::read);
        e.hook(HookCall {
            agent: Agent::Codex,
            event,
            input,
            diff: None,
            diff_token: None,
            sandbox: None,
            transcript,
            turn_gen,
            base,
            arrival: None,
        })
    }

    /// The read the control socket does right before a handover.
    fn recheck(&self, e: &mut Engine) {
        if let Some(p) = e.sandbox_recheck(&self.sid) {
            let reading = (p.clone(), crate::codex::sandbox(&p));
            e.note_sandbox(&self.sid, reading);
        }
    }

    /// The last check the control socket does before a device's allow reaches the hook
    /// waiting with `key`: reads the rollout again, then asks the engine.
    fn finish(&self, e: &mut Engine, key: u64) -> AllowCheck {
        let rollout = e
            .allow_gate(&self.sid, key)
            .expect("an allow awaits the check");
        let reading = rollout.map(|p| (p.clone(), crate::codex::sandbox(&p)));
        e.finish_allow(&self.sid, key, reading, far())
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

    /// `$denrei:on`, then the one-line turn ends and the Stop hook waits.
    fn on_and_wait(&self, e: &mut Engine) -> StopWait {
        let out = done(self.hook(e, "user_prompt_submit_on")).unwrap();
        let context = out["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or_else(|| panic!("{out}"));
        assert!(context.contains("remote control is now ON"), "{out}");
        assert!(context.contains("then $denrei:off"), "{context}");
        match self.hook(e, "stop_on") {
            HookReply::StopWait(w) => w,
            _ => panic!("expected a wait"),
        }
    }

    /// Sends `text` and hands it to the waiting Stop hook; returns the hook output.
    fn deliver(&self, e: &mut Engine, w: &mut StopWait, text: &str) -> Option<Value> {
        assert!(self.send(e, text).ok);
        assert_eq!(w.rx.try_recv().unwrap(), WaitSignal::Wake);
        self.recheck(e);
        let StopPoll::Deliver(d) = e.stop_poll(&w.sid, w.waiter) else {
            panic!("expected a delivery")
        };
        self.recheck(e);
        e.confirm_delivery(&d)
    }
}

/// A hook's wait that hasn't ended.
fn far() -> Instant {
    Instant::now() + std::time::Duration::from_secs(3600)
}

fn fixture(name: &str) -> Value {
    let text = std::fs::read_to_string(format!("{FIXTURES}/{name}.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn prompt_states(evs: &[EventBody]) -> Vec<PromptState> {
    evs.iter()
        .filter_map(|b| match b {
            EventBody::PromptState { state, .. } => Some(*state),
            _ => None,
        })
        .collect()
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
    drain(&mut events);

    // The instruction goes back through the waiting Stop hook, marked as from denrei. It is
    // only sent until Codex shows it went on with it.
    let out = lab.deliver(&mut e, &mut w, "Create hello.txt").unwrap();
    assert_eq!(out["decision"], "block");
    assert_eq!(out["reason"], "[denrei] Create hello.txt");
    let evs = drain(&mut events);
    assert!(
        prompt_states(&evs).ends_with(&[PromptState::Sent]),
        "{evs:?}"
    );

    // apply_patch: the patch is the diff, and the text result carries the exit code.
    assert_eq!(done(lab.hook(&mut e, "pre_tool_use_apply_patch")), None);
    assert_eq!(done(lab.hook(&mut e, "post_tool_use_apply_patch")), None);
    let evs = drain(&mut events);
    assert_eq!(prompt_states(&evs), vec![PromptState::Delivered]);
    assert!(evs.iter().any(|b| matches!(b,
        EventBody::ToolStarted { name, diff: Some(d), .. }
            if name == "apply_patch" && d.contains("*** Add File: hello.txt"))));
    assert!(evs.iter().any(|b| matches!(b,
        EventBody::ToolFinished { ok: true, excerpt: Some(x), .. } if x.contains("A hello.txt"))));

    // A request for escalation links to the call it reruns, though it adds a description,
    // and shows where it runs.
    assert_eq!(done(lab.hook(&mut e, "pre_tool_use_bash")), None);
    let HookReply::PermWait(mut p) = lab.hook(&mut e, "permission_request") else {
        panic!("expected an approval wait")
    };
    let evs = drain(&mut events);
    assert!(evs.iter().any(|b| matches!(b,
        EventBody::ApprovalRequested { n: 1, options, command: Some(c), cwd: Some(d), .. }
            if *options == vec![Decision::Allow, Decision::Deny]
                && c == "curl -sI https://example.com | head -1"
                && d == "/Users/u/work")));
    let a = &e.sessions[&lab.sid].approvals[0];
    assert_eq!(
        a.tool_use_id.as_deref(),
        fixture("pre_tool_use_bash")["tool_use_id"].as_str()
    );

    // Codex has no session-wide rule to add: allowed once, and reported as such.
    lab.recheck(&mut e);
    let r = lab.decide(&mut e, 1, Decision::AllowSession);
    assert!(r.ok, "{r:?}");
    assert!(r.message.as_deref().unwrap().contains("allowed once"));
    let out = permission_output(&p.rx.try_recv().unwrap());
    assert_eq!(
        out["hookSpecificOutput"]["decision"],
        json!({"behavior": "allow"})
    );
    // The allow counts once the sandbox, read again, still holds.
    let evs = drain(&mut events);
    assert!(
        !evs.iter()
            .any(|b| matches!(b, EventBody::ApprovalResolved { .. })),
        "{evs:?}"
    );
    assert_eq!(lab.finish(&mut e, p.key), AllowCheck::Allow);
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
fn a_sent_instruction_codex_drops_is_reported() {
    let lab = Lab::new();
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = lab.on_and_wait(&mut e);
    lab.deliver(&mut e, &mut w, "go on").unwrap();
    drain(&mut events);
    // Another Stop hook ended the turn: the next thing Codex reports is a new turn.
    let r = lab.hook_with(
        &mut e,
        "user_prompt_submit_on",
        json!({"prompt": "something else", "turn_id": "01a27880-0000-7000-8000-000000000001"}),
    );
    assert_eq!(done(r), None);
    let evs = drain(&mut events);
    assert!(evs.iter().any(|b| matches!(b,
        EventBody::PromptState { state: PromptState::Discarded, reason: Some(r), .. }
            if r.contains("without going on with it"))));
    assert!(!prompt_states(&evs).contains(&PromptState::Delivered));
}

#[test]
fn a_continued_stop_confirms_a_sent_instruction() {
    let lab = Lab::new();
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = lab.on_and_wait(&mut e);
    lab.deliver(&mut e, &mut w, "say done").unwrap();
    drain(&mut events);
    // Codex answered without tools: its next Stop says it continued from the hook.
    let _w = lab.hook(&mut e, "stop_done");
    assert!(prompt_states(&drain(&mut events)).starts_with(&[PromptState::Delivered]));
}

#[test]
fn an_interrupt_of_an_earlier_turn_is_ignored() {
    let lab = Lab::new();
    let mut e = engine();
    let mut w = lab.on_and_wait(&mut e);
    lab.deliver(&mut e, &mut w, "go").unwrap();
    lab.hook(&mut e, "pre_tool_use_bash");
    let HookReply::PermWait(mut p) = lab.hook(&mut e, "permission_request") else {
        panic!("expected an approval wait")
    };
    // A late interrupt naming another turn closes nothing of this one.
    lab.hook_with(
        &mut e,
        "interrupt",
        json!({"turn_id": "01a27870-0000-7000-8000-000000000009"}),
    );
    assert_eq!(
        e.session(&lab.sid).unwrap().turn,
        TurnState::AwaitingApproval
    );
    assert!(p.rx.try_recv().is_err());
    assert_eq!(e.sessions[&lab.sid].approvals.len(), 1);
    // Nor does one that reports an old mode: it changes nothing before it is ignored.
    lab.hook_with(
        &mut e,
        "interrupt",
        json!({"turn_id": "01a27870-0000-7000-8000-000000000009",
               "permission_mode": "bypassPermissions",
               "transcript_path": null}),
    );
    assert!(e.session(&lab.sid).unwrap().rc);
    assert_eq!(e.sessions[&lab.sid].approvals.len(), 1);
    // Its own turn's interrupt does.
    lab.hook(&mut e, "interrupt");
    assert_eq!(e.session(&lab.sid).unwrap().turn, TurnState::Idle);
    assert!(e.sessions[&lab.sid].approvals.is_empty());
}

#[test]
fn a_turn_picked_up_after_a_gap_is_known_by_its_id() {
    let lab = Lab::new();
    let mut e = engine();
    let _w = lab.on_and_wait(&mut e);
    // A turn started at the PC that the daemon didn't see start: its first hook names it.
    let turn = json!({"turn_id": "01a27880-0000-7000-8000-000000000002"});
    lab.hook_with(&mut e, "pre_tool_use_bash", turn.clone());
    assert_eq!(e.session(&lab.sid).unwrap().turn, TurnState::Running);
    // So an interrupt of the turn before it is still told apart.
    lab.hook(&mut e, "interrupt");
    assert_eq!(e.session(&lab.sid).unwrap().turn, TurnState::Running);
    lab.hook_with(&mut e, "interrupt", turn);
    assert_eq!(e.session(&lab.sid).unwrap().turn, TurnState::Idle);
}

#[test]
fn a_late_hook_of_an_earlier_turn_settles_nothing() {
    let lab = Lab::new();
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = lab.on_and_wait(&mut e);
    lab.deliver(&mut e, &mut w, "go on").unwrap();
    drain(&mut events);
    // A tool hook of another (earlier) turn arrives late: the instruction stays sent.
    lab.hook_with(
        &mut e,
        "post_tool_use_bash",
        json!({"turn_id": "01a27870-0000-7000-8000-000000000009"}),
    );
    assert_eq!(prompt_states(&drain(&mut events)), vec![]);
    // The turn the Stop hook continued goes on with it.
    lab.hook(&mut e, "pre_tool_use_bash");
    assert_eq!(
        prompt_states(&drain(&mut events)),
        vec![PromptState::Delivered]
    );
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
        json!({"prompt": "$denrei:off"}),
    ))
    .unwrap();
    assert_eq!(out["decision"], "block");
    assert!(!e.session(&lab.sid).unwrap().rc);
}

#[test]
fn status_and_off_are_spelled_for_codex() {
    let lab = Lab::new();
    let mut e = engine();
    let out = done(lab.hook_with(
        &mut e,
        "user_prompt_submit_on",
        json!({"prompt": "$denrei:status"}),
    ))
    .unwrap();
    assert_eq!(out["decision"], "block");
    assert_eq!(
        out["reason"],
        "denrei: off. Use $denrei:on to connect this session."
    );
}

#[test]
fn a_skill_link_counts_only_as_the_hook_client_names_it() {
    let lab = Lab::new();
    let mut e = engine();
    let prompt =
        "[$denrei:on](/Users/u/.codex/plugins/cache/denrei/denrei/0.1.0/skills/on/SKILL.md)";
    // Without the hook client's check against its own plugin, a link is just a prompt.
    let r = lab.hook_with(&mut e, "user_prompt_submit_on", json!({"prompt": prompt}));
    assert_eq!(done(r), None);
    assert!(e.session(&lab.sid).is_none_or(|s| !s.rc));
    // With it, it is `$denrei:on`, but only while the prompt is that one link.
    let r = lab.hook_with(
        &mut e,
        "user_prompt_submit_on",
        json!({"prompt": format!("{prompt} and more"), DENREI_SKILL: "denrei:on"}),
    );
    assert_eq!(done(r), None);
    assert!(e.session(&lab.sid).is_none_or(|s| !s.rc));
    let out = done(lab.hook_with(
        &mut e,
        "user_prompt_submit_on",
        json!({"prompt": prompt, DENREI_SKILL: "denrei:on"}),
    ))
    .unwrap();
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
fn a_sandbox_that_cant_be_verified_is_refused() {
    let lab = Lab::new();
    let mut e = engine();
    let unverified = |out: Value| {
        assert_eq!(out["decision"], "block");
        assert!(
            out["reason"]
                .as_str()
                .unwrap()
                .contains("can't verify this Codex session's sandbox"),
            "{out}"
        );
    };
    // An --ephemeral session names no rollout.
    let out = lab.hook_with(
        &mut e,
        "user_prompt_submit_on",
        json!({"transcript_path": null}),
    );
    unverified(done(out).unwrap());
    // One that can't be read, or that records no sandbox settings.
    let missing = lab.dir.path().join("missing.jsonl");
    let out = lab.hook_with(
        &mut e,
        "user_prompt_submit_on",
        json!({"transcript_path": missing.to_str().unwrap()}),
    );
    unverified(done(out).unwrap());
    let bare = lab.dir.path().join("bare.jsonl");
    std::fs::write(
        &bare,
        "{\"type\":\"turn_context\",\"payload\":{\"cwd\":\"/w\"}}\n",
    )
    .unwrap();
    let out = lab.hook_with(
        &mut e,
        "user_prompt_submit_on",
        json!({"transcript_path": bare.to_str().unwrap()}),
    );
    unverified(done(out).unwrap());
    assert!(e.session(&lab.sid).is_none_or(|s| !s.rc));
}

#[test]
fn a_session_whose_sandbox_becomes_unverifiable_is_turned_off() {
    let lab = Lab::new();
    let mut e = engine();
    let mut events = e.subscribe();
    let _w = lab.on_and_wait(&mut e);
    // A later hook names a rollout that can't be read.
    let missing = lab.dir.path().join("moved.jsonl");
    // The first hook that shows it turns rc off, a tool hook as much as a request.
    lab.hook_with(
        &mut e,
        "pre_tool_use_bash",
        json!({"transcript_path": missing.to_str().unwrap()}),
    );
    assert!(!e.session(&lab.sid).unwrap().rc);
    let r = lab.hook_with(
        &mut e,
        "permission_request",
        json!({"transcript_path": missing.to_str().unwrap()}),
    );
    // Codex asks at the PC.
    assert_eq!(done(r), None);
    let evs = drain(&mut events);
    assert!(evs.iter().any(|b| matches!(b,
        EventBody::Notice { code, text, .. }
            if code == "session.unsafe_mode" && text.contains("can no longer be verified"))));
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
    lab.recheck(&mut e);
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
fn an_allow_rechecks_the_sandbox() {
    let lab = Lab::new();
    let mut e = engine();
    let mut w = lab.on_and_wait(&mut e);
    lab.deliver(&mut e, &mut w, "go").unwrap();
    lab.hook(&mut e, "pre_tool_use_bash");
    let HookReply::PermWait(mut p) = lab.hook(&mut e, "permission_request") else {
        panic!("expected an approval wait")
    };
    // Meanwhile the session dropped its sandbox at the PC.
    lab.new_turn_with(json!({"type": "danger-full-access"}));
    lab.recheck(&mut e);
    let r = lab.decide(&mut e, 1, Decision::Allow);
    assert_eq!(r.code.as_deref(), Some("handed_back"), "{r:?}");
    assert!(!e.session(&lab.sid).unwrap().rc);
    // The hook gets no allow: Codex asks at the PC.
    assert!(p.rx.try_recv().is_err());
}

#[test]
fn an_allow_whose_wait_ended_during_the_last_check_goes_back_to_the_pc() {
    let lab = Lab::new();
    let mut e = engine();
    let mut w = lab.on_and_wait(&mut e);
    lab.deliver(&mut e, &mut w, "go").unwrap();
    lab.hook(&mut e, "pre_tool_use_bash");
    let HookReply::PermWait(p) = lab.hook(&mut e, "permission_request") else {
        panic!("expected an approval wait")
    };
    let mut events = e.subscribe();
    assert!(lab.decide(&mut e, 1, Decision::Allow).ok);
    let rollout = e.allow_gate(&lab.sid, p.key).unwrap();
    let reading = rollout.map(|p| (p.clone(), crate::codex::sandbox(&p)));
    // The read finished after the hook's wait ended.
    assert_eq!(
        e.finish_allow(&lab.sid, p.key, reading, Instant::now()),
        AllowCheck::HandBack
    );
    let evs = drain(&mut events);
    assert!(
        evs.iter().any(|b| matches!(
            b,
            EventBody::ApprovalResolved {
                decision: ApprovalResolution::HandedBack,
                ..
            }
        )),
        "{evs:?}"
    );
}

#[test]
fn the_last_check_before_an_allow_reads_the_rollout_again() {
    let lab = Lab::new();
    let mut e = engine();
    let mut w = lab.on_and_wait(&mut e);
    lab.deliver(&mut e, &mut w, "go").unwrap();
    lab.hook(&mut e, "pre_tool_use_bash");
    let HookReply::PermWait(p) = lab.hook(&mut e, "permission_request") else {
        panic!("expected an approval wait")
    };
    let mut events = e.subscribe();
    assert!(lab.decide(&mut e, 1, Decision::Allow).ok);
    // The sandbox went away between the decision and the hook's answer.
    lab.new_turn_with(json!({"type": "danger-full-access"}));
    assert_eq!(lab.finish(&mut e, p.key), AllowCheck::HandBack);
    assert!(!e.session(&lab.sid).unwrap().rc);
    // Not recorded as allowed: handed back to the PC.
    let evs = drain(&mut events);
    let resolved: Vec<_> = evs
        .iter()
        .filter_map(|b| match b {
            EventBody::ApprovalResolved { decision, .. } => Some(*decision),
            _ => None,
        })
        .collect();
    assert_eq!(resolved, vec![ApprovalResolution::HandedBack], "{evs:?}");
}

#[test]
fn an_allow_checked_while_the_session_moved_on_doesnt_go_through() {
    for meanwhile in [
        "the turn is stopped",
        "another rollout",
        "a new turn",
        "a new turn, then stopped",
        "an interrupt",
    ] {
        let lab = Lab::new();
        let mut e = engine();
        let mut w = lab.on_and_wait(&mut e);
        lab.deliver(&mut e, &mut w, "go").unwrap();
        lab.hook(&mut e, "pre_tool_use_bash");
        let HookReply::PermWait(p) = lab.hook(&mut e, "permission_request") else {
            panic!("expected an approval wait")
        };
        assert!(lab.decide(&mut e, 1, Decision::Allow).ok);
        let rollout = e.allow_gate(&lab.sid, p.key).unwrap().unwrap();
        let reading = (rollout.clone(), crate::codex::sandbox(&rollout));
        let mut events = e.subscribe();
        // During the read:
        let want = match meanwhile {
            "the turn is stopped" => {
                let stop = CommandOp::TurnStop {
                    s: lab.sid.clone(),
                    generation: None,
                };
                assert!(e.command("dev", &cmd(stop)).ok);
                AllowCheck::Deny(STOP_REASON.into())
            }
            "another rollout" => {
                let other = lab.dir.path().join("other.jsonl");
                std::fs::copy(&lab.rollout, &other).unwrap();
                lab.hook_with(
                    &mut e,
                    "post_tool_use_bash",
                    json!({"transcript_path": other.to_str().unwrap()}),
                );
                AllowCheck::HandBack
            }
            "a new turn" | "a new turn, then stopped" => {
                lab.hook_with(
                    &mut e,
                    "user_prompt_submit_on",
                    json!({"prompt": "something else", "turn_id": "01a27880-0000-7000-8000-000000000003"}),
                );
                if meanwhile != "a new turn" {
                    // That turn's stop isn't this request's answer.
                    let stop = CommandOp::TurnStop {
                        s: lab.sid.clone(),
                        generation: None,
                    };
                    assert!(e.command("dev", &cmd(stop)).ok);
                }
                AllowCheck::HandBack
            }
            _ => {
                lab.hook(&mut e, "interrupt");
                AllowCheck::HandBack
            }
        };
        assert_eq!(
            e.finish_allow(&lab.sid, p.key, Some(reading), far()),
            want,
            "{meanwhile}"
        );
        // Nothing is left pending in the store for a restart to load.
        assert!(
            e.store.pending_approvals().unwrap().is_empty(),
            "{meanwhile}"
        );
        let evs = drain(&mut events);
        assert!(
            !evs.iter().any(|b| matches!(
                b,
                EventBody::ApprovalResolved {
                    decision: ApprovalResolution::Allow,
                    ..
                }
            )),
            "{meanwhile}: {evs:?}"
        );
    }
}

#[test]
fn an_interrupt_ends_a_wait_first_seen_after_a_gap() {
    let lab = Lab::new();
    let mut e = engine();
    let _w = lab.on_and_wait(&mut e);
    // A later turn, which the daemon sees only when its Stop hook waits.
    let turn = json!({"turn_id": "01a27880-0000-7000-8000-000000000004"});
    let mut stop = turn.clone();
    stop["stop_hook_active"] = json!(false);
    let HookReply::StopWait(w) = lab.hook_with(&mut e, "stop_done", stop) else {
        panic!("expected a wait")
    };
    lab.hook_with(&mut e, "interrupt", turn);
    assert!(matches!(e.stop_poll(&w.sid, w.waiter), StopPoll::Release));
}

#[test]
fn a_new_turn_at_the_pc_is_checked_with_its_own_reading() {
    let lab = Lab::new();
    let mut e = engine();
    let mut w = lab.on_and_wait(&mut e);
    lab.deliver(&mut e, &mut w, "go").unwrap();
    lab.hook(&mut e, "pre_tool_use_bash");
    // The PC starts a new turn without a sandbox while the old one still runs.
    lab.new_turn_with(json!({"type": "danger-full-access"}));
    lab.hook_with(
        &mut e,
        "user_prompt_submit_on",
        json!({"prompt": "something else", "turn_id": "01a27880-0000-7000-8000-000000000005"}),
    );
    assert!(!e.session(&lab.sid).unwrap().rc);
}

#[test]
fn an_allow_counts_only_from_the_same_rc_on() {
    for gone in [
        "rc off and on",
        "the hook went away",
        "an ephemeral session",
    ] {
        let lab = Lab::new();
        let mut e = engine();
        let mut w = lab.on_and_wait(&mut e);
        lab.deliver(&mut e, &mut w, "go").unwrap();
        lab.hook(&mut e, "pre_tool_use_bash");
        let HookReply::PermWait(p) = lab.hook(&mut e, "permission_request") else {
            panic!("expected an approval wait")
        };
        assert!(lab.decide(&mut e, 1, Decision::Allow).ok);
        let mut events = e.subscribe();
        match gone {
            "rc off and on" => {
                let off = CommandOp::SessionRcOff { s: lab.sid.clone() };
                assert!(e.command("dev", &cmd(off)).ok);
                lab.hook(&mut e, "user_prompt_submit_on");
                assert!(e.session(&lab.sid).unwrap().rc);
                assert_eq!(lab.finish(&mut e, p.key), AllowCheck::HandBack, "{gone}");
            }
            "the hook went away" => {
                e.approval_wait_ended(&lab.sid, p.key, CloseReason::HookLost);
                assert_eq!(e.allow_gate(&lab.sid, p.key), None);
            }
            _ => {
                // The rollout disappears: nothing to verify the sandbox from.
                std::fs::remove_file(&lab.rollout).unwrap();
                assert_eq!(lab.finish(&mut e, p.key), AllowCheck::HandBack, "{gone}");
                assert!(!e.session(&lab.sid).unwrap().rc);
            }
        }
        let evs = drain(&mut events);
        assert!(
            evs.iter().any(|b| matches!(
                b,
                EventBody::ApprovalResolved {
                    decision: ApprovalResolution::HandedBack,
                    ..
                }
            )),
            "{gone}: {evs:?}"
        );
        assert!(
            !evs.iter().any(|b| matches!(
                b,
                EventBody::ApprovalResolved {
                    decision: ApprovalResolution::Allow,
                    ..
                }
            )),
            "{gone}: {evs:?}"
        );
    }
}

#[test]
fn a_delivery_rechecks_the_sandbox() {
    let lab = Lab::new();
    let mut e = engine();
    let mut w = lab.on_and_wait(&mut e);
    assert!(lab.send(&mut e, "go").ok);
    assert_eq!(w.rx.try_recv().unwrap(), WaitSignal::Wake);
    lab.recheck(&mut e);
    let StopPoll::Deliver(d) = e.stop_poll(&w.sid, w.waiter) else {
        panic!("expected a delivery")
    };
    lab.new_turn_with(json!({"type": "danger-full-access"}));
    lab.recheck(&mut e);
    assert_eq!(e.confirm_delivery(&d), None);
    assert!(!e.session(&lab.sid).unwrap().rc);
}

#[test]
fn a_stop_of_an_unseen_turn_ends_the_offer_of_a_bound_reply() {
    let lab = Lab::new();
    let mut e = engine();
    let w = lab.on_and_wait(&mut e);
    let gen_ = e.sessions[&lab.sid].rec.turn_gen;
    let r = e.command(
        "dev",
        &cmd(CommandOp::PromptSend {
            s: lab.sid.clone(),
            text: "next".into(),
            attachments: vec![],
            epoch: Some(e.sessions[&lab.sid].rec.rc_epoch),
            after_seq: Some(e.sessions[&lab.sid].rec.last_seq),
        }),
    );
    assert!(r.ok, "{r:?}");
    lab.recheck(&mut e);
    let StopPoll::Deliver(d) = e.stop_poll(&w.sid, w.waiter) else {
        panic!("expected an offer")
    };
    // A turn typed at the PC whose first hook is its Stop.
    let reply = lab.hook_with(
        &mut e,
        "stop_done",
        json!({"turn_id": "01a27877-0000-7000-8000-00000000beef"}),
    );
    assert!(matches!(reply, HookReply::StopWait(_)));
    assert!(e.sessions[&lab.sid].rec.turn_gen > gen_, "a newer turn");
    assert!(e.confirm_delivery(&d).is_none(), "no longer offered");
    assert_eq!(
        e.session(&lab.sid).unwrap().queue,
        0,
        "it answered an earlier turn"
    );
}

#[test]
fn a_stop_of_another_turn_during_a_device_continuation_drops_bound_replies() {
    let lab = Lab::new();
    let mut e = engine();
    let mut w = lab.on_and_wait(&mut e);
    lab.deliver(&mut e, &mut w, "go").unwrap();
    assert_eq!(e.sessions[&lab.sid].rec.turn_origin, Some(Origin::Device));
    let gen_ = e.sessions[&lab.sid].rec.turn_gen;
    let r = e.command(
        "dev",
        &cmd(CommandOp::PromptSend {
            s: lab.sid.clone(),
            text: "next".into(),
            attachments: vec![],
            epoch: Some(e.sessions[&lab.sid].rec.rc_epoch),
            after_seq: Some(e.sessions[&lab.sid].rec.last_seq),
        }),
    );
    assert!(r.ok, "{r:?}");
    // The continuation's own Stop is lost; a PC turn's Stop is the next hook.
    let reply = lab.hook_with(
        &mut e,
        "stop_done",
        json!({"turn_id": "01a27877-0000-7000-8000-00000000cafe"}),
    );
    assert!(matches!(reply, HookReply::StopWait(_)));
    assert!(e.sessions[&lab.sid].rec.turn_gen > gen_);
    assert_eq!(
        e.session(&lab.sid).unwrap().queue,
        0,
        "not handed to that turn"
    );
}

#[test]
fn the_first_stop_after_a_restart_of_the_same_turn_keeps_it() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let (gen_, turn_id) = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        let mut w = lab.on_and_wait(&mut e);
        lab.deliver(&mut e, &mut w, "go").unwrap();
        let s = &e.sessions[&lab.sid].rec;
        (s.turn_gen, s.turn_prompt_id.clone().unwrap())
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    lab.hook_with(&mut e, "stop_done", json!({"turn_id": turn_id}));
    let s = &e.sessions[&lab.sid].rec;
    assert_eq!(s.turn_gen, gen_, "the device's turn, ended");
    assert_eq!(s.turn_origin, Some(Origin::Device));
}

#[test]
fn a_hook_of_an_older_codex_turn_is_stale_and_a_newer_ones_starts_a_turn() {
    assert_eq!(
        turn_newer(
            "01a27876-ce8e-7e90-9f2d-c0beee775766",
            "01a27877-0000-7000-8000-000000000001"
        ),
        Some(true)
    );
    assert_eq!(turn_newer("p1", "p2"), None, "not UUIDv7: unknown");
    let lab = Lab::new();
    let mut e = engine();
    let mut w = lab.on_and_wait(&mut e);
    lab.deliver(&mut e, &mut w, "go").unwrap();
    let gen_ = e.sessions[&lab.sid].rec.turn_gen;
    // A late Stop of a turn older than the one running: ignored.
    let old = lab.hook_with(
        &mut e,
        "stop_done",
        json!({"turn_id": "01a27875-0000-7000-8000-000000000001"}),
    );
    assert!(matches!(old, HookReply::Done(None)));
    assert_eq!(e.sessions[&lab.sid].rec.turn_gen, gen_);
    // A tool hook of a newer turn whose input hook was missed: that turn runs now.
    done(lab.hook_with(
        &mut e,
        "pre_tool_use_bash",
        json!({"turn_id": "01a27877-0000-7000-8000-000000000002"}),
    ));
    let s = &e.sessions[&lab.sid].rec;
    assert!(s.turn_gen > gen_);
    assert_eq!(s.turn_origin, Some(Origin::Pc));
    assert_eq!(
        s.turn_prompt_id.as_deref(),
        Some("01a27877-0000-7000-8000-000000000002")
    );
}

#[test]
fn a_stop_of_an_unseen_turn_is_that_turns() {
    let lab = Lab::new();
    let mut e = engine();
    let mut w = lab.on_and_wait(&mut e);
    lab.deliver(&mut e, &mut w, "go").unwrap();
    let gen_ = e.sessions[&lab.sid].rec.turn_gen;
    // The first hook of a newer turn is its Stop, read with the generation it came in at.
    let reply = lab.hook_at_gen(
        &mut e,
        "stop_done",
        json!({"turn_id": "01a27877-0000-7000-8000-000000000003"}),
    );
    assert!(matches!(reply, HookReply::StopWait(_)));
    assert!(e.sessions[&lab.sid].rec.turn_gen > gen_);
}

#[test]
fn a_late_hook_of_an_ended_turn_starts_none() {
    let lab = Lab::new();
    let mut e = engine();
    let _w = lab.on_and_wait(&mut e);
    let gen_ = e.sessions[&lab.sid].rec.turn_gen;
    // Of the turn that ended, or of an older one.
    lab.hook(&mut e, "post_tool_use_bash");
    lab.hook_with(
        &mut e,
        "post_tool_use_bash",
        json!({"turn_id": "01a27870-0000-7000-8000-000000000009"}),
    );
    assert_eq!(e.session(&lab.sid).unwrap().turn, TurnState::Idle);
    assert_eq!(e.sessions[&lab.sid].rec.turn_gen, gen_);
}

#[test]
fn a_hook_of_a_newer_turn_while_rc_is_off_starts_none() {
    let lab = Lab::new();
    let mut e = engine();
    let _w = lab.on_and_wait(&mut e);
    let r = e.command("dev", &cmd(CommandOp::SessionRcOff { s: lab.sid.clone() }));
    assert!(r.ok, "{r:?}");
    let gen_ = e.sessions[&lab.sid].rec.turn_gen;
    lab.hook_with(
        &mut e,
        "pre_tool_use_bash",
        json!({"turn_id": "01a27877-0000-7000-8000-000000000004"}),
    );
    assert_eq!(e.session(&lab.sid).unwrap().turn, TurnState::Idle);
    assert_eq!(e.sessions[&lab.sid].rec.turn_gen, gen_);
}

#[test]
fn after_a_restart_a_tool_hook_of_the_same_turn_keeps_it_and_a_newer_ones_drops_the_stop() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let (gen_, turn_id) = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        let mut w = lab.on_and_wait(&mut e);
        lab.deliver(&mut e, &mut w, "go").unwrap();
        let s = &e.sessions[&lab.sid].rec;
        (s.turn_gen, s.turn_prompt_id.clone().unwrap())
    };
    {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        lab.hook_with(&mut e, "post_tool_use_bash", json!({"turn_id": turn_id}));
        let s = &e.sessions[&lab.sid].rec;
        assert_eq!(s.turn_gen, gen_, "the same turn");
        assert_eq!(s.turn_origin, Some(Origin::Device));
        let r = e.command(
            "dev",
            &cmd(CommandOp::TurnStop {
                s: lab.sid.clone(),
                generation: None,
            }),
        );
        assert!(r.ok, "{r:?}");
        assert_eq!(e.session(&lab.sid).unwrap().turn, TurnState::Stopping);
    }
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    lab.hook_with(
        &mut e,
        "post_tool_use_bash",
        json!({"turn_id": "01a27877-0000-7000-8000-000000000005"}),
    );
    let s = &e.sessions[&lab.sid].rec;
    assert!(s.turn_gen > gen_);
    assert_eq!(
        s.turn,
        TurnState::Running,
        "the stop was the earlier turn's"
    );
    assert!(!s.stop_requested);
}

#[test]
fn an_interrupt_first_seen_of_a_newer_turn_ends_it() {
    let lab = Lab::new();
    let mut e = engine();
    let _w = lab.on_and_wait(&mut e);
    let gen_ = e.sessions[&lab.sid].rec.turn_gen;
    let turn = "01a27877-0000-7000-8000-000000000006";
    lab.hook_with(&mut e, "interrupt", json!({"turn_id": turn}));
    let s = &e.sessions[&lab.sid].rec;
    assert!(s.turn_gen > gen_, "the turn it interrupted was seen");
    assert_eq!(s.turn_prompt_id.as_deref(), Some(turn));
    assert_eq!(s.turn, TurnState::Idle);
}

/// A daemon whose session ran a device turn (the fixture's) and was stopping when it went
/// down, back up on the same database.
fn restarted_while_stopping(lab: &Lab, db: &std::path::Path) -> (Engine, i64) {
    let gen_ = {
        let mut e = Engine::new(Config::default(), Store::open(db).unwrap()).unwrap();
        let mut w = lab.on_and_wait(&mut e);
        lab.deliver(&mut e, &mut w, "go").unwrap();
        lab.hook(&mut e, "pre_tool_use_bash");
        let r = e.command(
            "dev",
            &cmd(CommandOp::TurnStop {
                s: lab.sid.clone(),
                generation: None,
            }),
        );
        assert!(r.ok, "{r:?}");
        e.sessions[&lab.sid].rec.turn_gen
    };
    let e = Engine::new(Config::default(), Store::open(db).unwrap()).unwrap();
    assert_eq!(e.session(&lab.sid).unwrap().turn, TurnState::Stopping);
    (e, gen_)
}

#[test]
fn after_a_restart_a_newer_turns_first_tool_isnt_denied_by_the_earlier_stop() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let (mut e, gen_) = restarted_while_stopping(&lab, &dir.path().join("denrei.db"));
    let out = done(lab.hook_with(
        &mut e,
        "pre_tool_use_bash",
        json!({"turn_id": "01a27877-0000-7000-8000-000000000007"}),
    ));
    assert!(out.is_none(), "not denied: {out:?}");
    let s = &e.sessions[&lab.sid].rec;
    assert_eq!(s.turn, TurnState::Running);
    assert!(s.turn_gen > gen_);
}

#[test]
fn after_a_restart_turn_ids_still_tell_older_hooks_and_newer_interrupts() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let (mut e, gen_) = restarted_while_stopping(&lab, &db);
    let current = e.sessions[&lab.sid].rec.turn_prompt_id.clone();
    // A late hook of an older turn changes nothing.
    lab.hook_with(
        &mut e,
        "post_tool_use_bash",
        json!({"turn_id": "01a27870-0000-7000-8000-000000000009"}),
    );
    assert_eq!(e.sessions[&lab.sid].rec.turn_prompt_id, current);
    assert_eq!(e.sessions[&lab.sid].rec.turn_gen, gen_);
    // An interrupt of a newer turn is that turn's.
    let turn = "01a27877-0000-7000-8000-000000000008";
    lab.hook_with(&mut e, "interrupt", json!({"turn_id": turn}));
    let s = &e.sessions[&lab.sid].rec;
    assert!(s.turn_gen > gen_);
    assert_eq!(s.turn_prompt_id.as_deref(), Some(turn));
    assert_eq!(s.turn, TurnState::Idle);
}

#[test]
fn input_of_an_older_turn_handled_late_starts_and_settles_nothing() {
    let lab = Lab::new();
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = lab.on_and_wait(&mut e);
    lab.deliver(&mut e, &mut w, "go on").unwrap();
    let gen_ = e.sessions[&lab.sid].rec.turn_gen;
    drain(&mut events);
    lab.hook_with(
        &mut e,
        "user_prompt_submit_on",
        json!({"prompt": "older", "turn_id": "01a27870-0000-7000-8000-000000000009",
               "permission_mode": "bypassPermissions"}),
    );
    assert!(
        e.session(&lab.sid).unwrap().rc,
        "its old mode is not current"
    );
    assert_eq!(prompt_states(&drain(&mut events)), vec![]);
    assert_eq!(e.sessions[&lab.sid].rec.turn_gen, gen_);
    assert!(e.sessions[&lab.sid].sent.is_some(), "still sent");
}

#[test]
fn a_delivery_left_unknown_at_a_restart_is_kept_for_alerts() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        let mut w = lab.on_and_wait(&mut e);
        lab.deliver(&mut e, &mut w, "go on").unwrap();
    }
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    let recovered = e.take_recovered_events();
    assert!(recovered.iter().any(|ev| matches!(
        ev.body,
        EventBody::PromptState {
            state: PromptState::Unknown,
            ..
        }
    )));
    assert!(e.take_recovered_events().is_empty(), "once");
}

#[test]
fn with_rc_off_a_newer_turns_first_tool_ends_the_earlier_turns_stop() {
    let lab = Lab::new();
    let mut e = engine();
    let mut w = lab.on_and_wait(&mut e);
    lab.deliver(&mut e, &mut w, "go").unwrap();
    lab.hook(&mut e, "pre_tool_use_bash");
    let r = e.command(
        "dev",
        &cmd(CommandOp::TurnStop {
            s: lab.sid.clone(),
            generation: None,
        }),
    );
    assert!(r.ok, "{r:?}");
    let r = e.command("dev", &cmd(CommandOp::SessionRcOff { s: lab.sid.clone() }));
    assert!(r.ok, "{r:?}");
    assert_eq!(e.session(&lab.sid).unwrap().turn, TurnState::Stopping);
    let out = done(lab.hook_with(
        &mut e,
        "pre_tool_use_bash",
        json!({"turn_id": "01a27877-0000-7000-8000-00000000000a"}),
    ));
    assert!(out.is_none(), "not denied: {out:?}");
    let s = &e.sessions[&lab.sid].rec;
    assert_eq!(s.turn, TurnState::Idle);
    assert!(!s.stop_requested);
}

#[test]
fn after_a_restart_more_input_for_the_running_codex_turn_keeps_it() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let (gen_, turn_id) = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        let mut w = lab.on_and_wait(&mut e);
        lab.deliver(&mut e, &mut w, "go").unwrap();
        lab.hook(&mut e, "pre_tool_use_bash");
        let s = &e.sessions[&lab.sid].rec;
        (s.turn_gen, s.turn_prompt_id.clone().unwrap())
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    lab.hook_with(
        &mut e,
        "user_prompt_submit_on",
        json!({"prompt": "also this", "turn_id": turn_id}),
    );
    let s = &e.sessions[&lab.sid].rec;
    assert_eq!(s.turn_gen, gen_);
    assert_eq!(s.turn_origin, Some(Origin::Device));
    assert!(s.synced, "known again");
}

#[test]
fn a_hook_of_the_current_turn_read_from_an_earlier_generation_still_meets_its_stop() {
    let lab = Lab::new();
    let mut e = engine();
    let _w = lab.on_and_wait(&mut e);
    let arrived = e.sessions[&lab.sid].rec.turn_gen;
    let turn = json!({"turn_id": "01a27877-0000-7000-8000-00000000000b"});
    // The newer turn's first hook makes it current; its second came in before that.
    done(lab.hook_with(&mut e, "pre_tool_use_bash", turn.clone()));
    let r = e.command(
        "dev",
        &cmd(CommandOp::TurnStop {
            s: lab.sid.clone(),
            generation: None,
        }),
    );
    assert!(r.ok, "{r:?}");
    let mut input = lab.input("pre_tool_use_bash");
    input["turn_id"] = turn["turn_id"].clone();
    let out = done(e.hook(HookCall {
        agent: Agent::Codex,
        event: "PreToolUse".into(),
        input,
        diff: None,
        diff_token: None,
        sandbox: None,
        transcript: None,
        turn_gen: Some(arrived),
        base: None,
        arrival: None,
    }))
    .expect("denied");
    assert_eq!(
        out["hookSpecificOutput"]["permissionDecision"], "deny",
        "{out}"
    );
}

#[test]
fn a_stop_of_a_turn_an_interrupt_ended_ends_nothing() {
    let lab = Lab::new();
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = lab.on_and_wait(&mut e);
    lab.deliver(&mut e, &mut w, "go").unwrap();
    lab.hook(&mut e, "pre_tool_use_bash");
    lab.hook(&mut e, "interrupt");
    assert_eq!(e.session(&lab.sid).unwrap().turn, TurnState::Idle);
    drain(&mut events);
    let reply = lab.hook(&mut e, "stop_done");
    assert!(matches!(reply, HookReply::Done(None)));
    assert!(e.sessions[&lab.sid].waiter.is_none());
    assert!(
        !drain(&mut events)
            .iter()
            .any(|b| matches!(b, EventBody::MessageAssistant { .. }))
    );
}

#[test]
fn a_permission_request_of_an_interrupted_turn_opens_nothing() {
    let lab = Lab::new();
    let mut e = engine();
    let mut w = lab.on_and_wait(&mut e);
    lab.deliver(&mut e, &mut w, "go").unwrap();
    lab.hook(&mut e, "pre_tool_use_bash");
    lab.hook(&mut e, "interrupt");
    let reply = lab.hook(&mut e, "permission_request");
    assert!(matches!(reply, HookReply::Done(None)));
    assert!(e.sessions[&lab.sid].approvals.is_empty());
}

#[test]
fn with_rc_off_an_interrupt_ends_a_deferred_stop() {
    let lab = Lab::new();
    let mut e = engine();
    let mut w = lab.on_and_wait(&mut e);
    lab.deliver(&mut e, &mut w, "go").unwrap();
    lab.hook(&mut e, "pre_tool_use_bash");
    let HookReply::PermWait(_p) = lab.hook(&mut e, "permission_request") else {
        panic!("expected an approval wait")
    };
    let r = e.command("dev", &cmd(CommandOp::SessionRcOff { s: lab.sid.clone() }));
    assert!(r.ok, "{r:?}");
    // Handed back to the PC; a stop asked before rc went off waits behind it.
    e.sessions.get_mut(&lab.sid).unwrap().rec.stop_requested = true;
    lab.hook(&mut e, "interrupt");
    let s = &e.sessions[&lab.sid];
    assert!(!s.rec.stop_requested);
    assert_eq!(s.rec.turn, TurnState::Idle);
    assert!(s.approvals.is_empty());
}

#[test]
fn input_of_an_interrupted_turn_handled_late_starts_nothing() {
    let lab = Lab::new();
    let mut e = engine();
    let mut w = lab.on_and_wait(&mut e);
    lab.deliver(&mut e, &mut w, "go").unwrap();
    lab.hook(&mut e, "pre_tool_use_bash");
    lab.hook(&mut e, "interrupt");
    let gen_ = e.sessions[&lab.sid].rec.turn_gen;
    let turn = e.sessions[&lab.sid].rec.turn_prompt_id.clone();
    lab.hook_with(
        &mut e,
        "user_prompt_submit_on",
        json!({"prompt": "more", "turn_id": turn}),
    );
    assert_eq!(e.sessions[&lab.sid].rec.turn_gen, gen_);
    assert_eq!(e.session(&lab.sid).unwrap().turn, TurnState::Idle);
}

#[test]
fn with_rc_off_an_interrupt_reports_a_sent_instruction_unknown() {
    let lab = Lab::new();
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = lab.on_and_wait(&mut e);
    lab.deliver(&mut e, &mut w, "go on").unwrap();
    assert!(e.sessions[&lab.sid].sent.is_some());
    let r = e.command("dev", &cmd(CommandOp::SessionRcOff { s: lab.sid.clone() }));
    assert!(r.ok, "{r:?}");
    drain(&mut events);
    lab.hook(&mut e, "interrupt");
    assert_eq!(
        prompt_states(&drain(&mut events)),
        vec![PromptState::Unknown]
    );
}

#[test]
fn an_interrupt_of_a_newer_turn_counts_whatever_generation_it_came_in() {
    let lab = Lab::new();
    let mut e = engine();
    let _w = lab.on_and_wait(&mut e);
    let arrived = e.sessions[&lab.sid].rec.turn_gen;
    // Another turn began meanwhile (seen by a hook that came in after).
    done(lab.hook_with(
        &mut e,
        "pre_tool_use_bash",
        json!({"turn_id": "01a27877-0000-7000-8000-00000000000c"}),
    ));
    let newer = "01a27878-0000-7000-8000-00000000000d";
    let mut input = lab.input("interrupt");
    input["turn_id"] = json!(newer);
    e.hook(HookCall {
        agent: Agent::Codex,
        event: "Interrupt".into(),
        input,
        diff: None,
        diff_token: None,
        sandbox: None,
        transcript: None,
        turn_gen: Some(arrived),
        base: None,
        arrival: None,
    });
    let s = &e.sessions[&lab.sid].rec;
    assert_eq!(s.turn_prompt_id.as_deref(), Some(newer));
    assert_eq!(s.turn, TurnState::Idle);
}

#[test]
fn a_turn_ended_without_the_instruction_gives_no_reply_to_it() {
    let lab = Lab::new();
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = lab.on_and_wait(&mut e);
    lab.deliver(&mut e, &mut w, "go on").unwrap();
    drain(&mut events);
    // Another hook ended the turn: the Stop isn't a continuation, and repeats the reply.
    lab.hook_with(&mut e, "stop_done", json!({"stop_hook_active": false}));
    let evs = drain(&mut events);
    assert_eq!(prompt_states(&evs), vec![PromptState::Discarded]);
    assert!(
        !evs.iter()
            .any(|b| matches!(b, EventBody::MessageAssistant { is_final: true, .. })),
        "{evs:?}"
    );
}

#[test]
fn a_patch_that_masking_changes_is_partial() {
    let lab = Lab::new();
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = lab.on_and_wait(&mut e);
    lab.deliver(&mut e, &mut w, "go").unwrap();
    let patch = "*** Begin Patch\n*** Add File: a.env\n+TOKEN=ghp_0123456789abcdefghijklmnopqrstuvwxyzAB\n*** End Patch\n";
    let HookReply::PermWait(_p) = lab.hook_with(
        &mut e,
        "permission_request",
        json!({"tool_name": "apply_patch", "tool_input": {"command": patch}}),
    ) else {
        panic!("expected an approval wait")
    };
    assert!(drain(&mut events).iter().any(|b| matches!(
        b,
        EventBody::ApprovalRequested {
            diff_partial: true,
            ..
        }
    )));
}

/// Codex's patch is the agent's text: one that reads as the daemon's marker gets no code.
#[test]
fn a_patch_like_a_marker_has_no_detail() {
    let lab = Lab::new();
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = lab.on_and_wait(&mut e);
    lab.deliver(&mut e, &mut w, "go").unwrap();
    let patch = "/w/a.txt: (diff not available)";
    let HookReply::PermWait(_p) = lab.hook_with(
        &mut e,
        "permission_request",
        json!({"tool_name": "apply_patch", "tool_input": {"command": patch}}),
    ) else {
        panic!("expected an approval wait")
    };
    assert!(drain(&mut events).iter().any(|b| matches!(
        b,
        EventBody::ApprovalRequested {
            diff: Some(d),
            diff_detail: None,
            ..
        } if d == patch
    )));
}

#[test]
fn an_end_handled_after_the_session_resumed_ends_nothing() {
    let lab = Lab::new();
    let mut e = engine();
    let _w = lab.on_and_wait(&mut e);
    let arrived = e.sessions[&lab.sid].rec.turn_gen;
    // Resumed meanwhile: a new turn.
    done(lab.hook_with(
        &mut e,
        "pre_tool_use_bash",
        json!({"turn_id": "01a27877-0000-7000-8000-00000000000e"}),
    ));
    e.hook(HookCall {
        agent: Agent::Codex,
        event: "SessionEnd".into(),
        input: lab.input("session_end"),
        diff: None,
        diff_token: None,
        sandbox: None,
        transcript: None,
        turn_gen: Some(arrived),
        base: None,
        arrival: None,
    });
    assert!(e.session(&lab.sid).unwrap().rc);
}

#[test]
fn a_denrei_command_of_an_older_turn_handled_late_does_nothing() {
    let lab = Lab::new();
    let mut e = engine();
    let mut w = lab.on_and_wait(&mut e);
    lab.deliver(&mut e, &mut w, "go").unwrap();
    lab.hook_with(
        &mut e,
        "user_prompt_submit_on",
        json!({"prompt": "$denrei:off", "turn_id": "01a27870-0000-7000-8000-000000000009"}),
    );
    assert!(e.session(&lab.sid).unwrap().rc, "what came after it stands");
}

#[test]
fn an_end_that_came_before_its_session_was_known_ends_nothing() {
    let lab = Lab::new();
    let mut e = engine();
    let _w = lab.on_and_wait(&mut e);
    e.hook(HookCall {
        agent: Agent::Codex,
        event: "SessionEnd".into(),
        input: lab.input("session_end"),
        diff: None,
        diff_token: None,
        sandbox: None,
        transcript: None,
        turn_gen: Some(NO_SESSION_GEN),
        base: None,
        arrival: None,
    });
    assert!(e.session(&lab.sid).unwrap().rc);
}

#[test]
fn an_rc_on_typed_before_an_rc_off_but_handled_after_it_leaves_rc_off() {
    let lab = Lab::new();
    let mut e = engine();
    let mut w = lab.on_and_wait(&mut e);
    lab.deliver(&mut e, &mut w, "go").unwrap();
    let typed = |prompt: &str, turn: &str, arrival: u64| {
        let mut input = lab.input("user_prompt_submit_on");
        input["prompt"] = json!(prompt);
        input["turn_id"] = json!(turn);
        HookCall {
            agent: Agent::Codex,
            event: "UserPromptSubmit".into(),
            input,
            diff: None,
            diff_token: None,
            sandbox: None,
            transcript: None,
            turn_gen: None,
            base: None,
            arrival: Some(arrival),
        }
    };
    let first = next_arrival();
    let second = next_arrival();
    // Later turns than the current one: `$denrei:on`, then `$denrei:off`, handled the other way.
    let on = typed("$denrei:on", "01a27877-0000-7000-8000-000000000001", first);
    let off = typed(
        "$denrei:off",
        "01a27877-0000-7000-8000-000000000002",
        second,
    );
    e.hook(off);
    assert!(!e.session(&lab.sid).unwrap().rc);
    let out = done(e.hook(on)).unwrap();
    assert_eq!(out["decision"], "block");
    assert!(
        out["reason"].as_str().unwrap().contains("still off"),
        "{out}"
    );
    assert!(!e.session(&lab.sid).unwrap().rc, "rc stays off");

    // Within one turn, the order they arrived in tells.
    for prompt in ["$denrei:off", "$denrei:on"] {
        lab.hook_with(
            &mut e,
            "user_prompt_submit_on",
            json!({"prompt": prompt, "turn_id": "01a27877-0000-7000-8000-000000000003"}),
        );
    }
    assert!(
        e.session(&lab.sid).unwrap().rc,
        "an rc on typed after it applies"
    );
}

#[test]
fn the_rollout_is_read_between_hooks() {
    use super::tail::{follow, texts};
    use std::io::Write;
    let lab = Lab::new();
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = lab.on_and_wait(&mut e);
    lab.deliver(&mut e, &mut w, "say done").unwrap();
    drain(&mut events);
    let now = Instant::now();
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&lab.rollout)
        .unwrap();
    let said = |t: &str| json!({"type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": t}]}});
    // Reasoning isn't mirrored; text the turn goes on from is, before the next hook.
    for line in [
        json!({"type": "response_item", "payload": {"type": "reasoning", "summary": [{"type": "summary_text", "text": "thinking about it"}], "content": [{"type": "reasoning_text", "text": "secret thoughts"}]}}),
        said("Checking the files first."),
        json!({"type": "event_msg", "payload": {"type": "agent_message", "message": "Checking the files first."}}),
        json!({"type": "response_item", "payload": {"type": "function_call", "name": "shell", "arguments": "{}", "call_id": "c1"}}),
    ] {
        writeln!(f, "{line}").unwrap();
    }
    follow(&mut e, now);
    assert_eq!(
        texts(&drain(&mut events)),
        vec![(false, "Checking the files first.".to_owned())]
    );
    // The reply the rollout ends with waits for Stop, followed by Codex's own records.
    writeln!(f, "{}", said("done")).unwrap();
    writeln!(
        f,
        "{}",
        json!({"type": "event_msg", "payload": {"type": "token_count"}})
    )
    .unwrap();
    follow(&mut e, now);
    follow(&mut e, now + Duration::from_secs(2));
    assert!(texts(&drain(&mut events)).is_empty());
    let _w = lab.hook(&mut e, "stop_done");
    assert_eq!(texts(&drain(&mut events)), vec![(true, "done".to_owned())]);
    assert!(e.tails_wanted().is_empty());
}

#[test]
fn codex_subagents_show_while_the_turn_runs() {
    let lab = Lab::new();
    let mut e = engine();
    let mut w = lab.on_and_wait(&mut e);
    lab.deliver(&mut e, &mut w, "ask a subagent");
    // The subagent's hooks name its own turn, not the session's: the turn isn't disturbed.
    done(lab.hook(&mut e, "subagent_start"));
    let s = e.session(&lab.sid).unwrap();
    assert_eq!(s.turn, TurnState::Running);
    assert_eq!(s.subagents.len(), 1);
    assert_eq!(s.subagents[0].agent_type.as_deref(), Some("default"));
    // Its tool calls name its turn too, and are of the session's turn all the same.
    let mut events = e.subscribe();
    let sub = fixture("subagent_start");
    let of_subagent =
        json!({"turn_id": sub["turn_id"], "agent_id": sub["agent_id"], "agent_type": "default"});
    done(lab.hook_with(&mut e, "pre_tool_use_bash", of_subagent.clone()));
    done(lab.hook_with(&mut e, "post_tool_use_bash", of_subagent));
    let evs = drain(&mut events);
    assert!(
        !evs.iter()
            .any(|b| matches!(b, EventBody::TurnUpdated { .. })),
        "no new turn: {evs:?}"
    );
    assert!(
        evs.iter()
            .any(|b| matches!(b, EventBody::ToolStarted { .. }))
    );
    assert_eq!(e.session(&lab.sid).unwrap().turn, TurnState::Running);
    done(lab.hook(&mut e, "subagent_stop"));
    let s = e.session(&lab.sid).unwrap();
    assert!(s.subagents.is_empty());
    assert_eq!(s.turn, TurnState::Running);

    // One that didn't report its end is over with the turn: Codex waits for its subagents.
    done(lab.hook(&mut e, "subagent_start"));
    match lab.hook(&mut e, "stop_done") {
        HookReply::StopWait(_) => {}
        _ => panic!("expected a wait"),
    }
    let s = e.session(&lab.sid).unwrap();
    assert!(s.subagents.is_empty());
    assert!(s.background.is_empty());
}

#[test]
fn a_late_codex_subagent_hook_is_of_the_turn_it_came_in() {
    let lab = Lab::new();
    let mut e = engine();
    let mut w = lab.on_and_wait(&mut e);
    lab.deliver(&mut e, &mut w, "ask a subagent");
    // A subagent's tool call arrives in this turn, and its reads take a while.
    let sub = fixture("subagent_start");
    let mut input = lab.input("pre_tool_use_bash");
    input["turn_id"] = sub["turn_id"].clone();
    input["agent_id"] = sub["agent_id"].clone();
    e.of_parent_turn(Agent::Codex, &mut input);
    let turn_gen = e.hook_turn_gen(Agent::Codex, &input);
    // Meanwhile a newer turn starts at the PC.
    done(lab.hook_with(
        &mut e,
        "user_prompt_submit_on",
        json!({"prompt": "something else", "turn_id": "01a27880-0000-7000-8000-000000000001"}),
    ));
    let generation = e.sessions[&lab.sid].rec.turn_gen;
    let mut events = e.subscribe();
    done(e.hook(HookCall {
        agent: Agent::Codex,
        event: "PreToolUse".into(),
        input,
        diff: None,
        diff_token: None,
        sandbox: None,
        transcript: None,
        turn_gen,
        base: None,
        arrival: None,
    }));
    let evs = drain(&mut events);
    assert!(
        !evs.iter().any(|b| matches!(
            b,
            EventBody::ToolStarted { .. } | EventBody::TurnUpdated { .. }
        )),
        "not the newer turn's: {evs:?}"
    );
    assert_eq!(e.sessions[&lab.sid].rec.turn_gen, generation);
}

/// A subagent's hook fields, with its own rollout at `rollout`.
fn of_subagent(rollout: &std::path::Path) -> Value {
    let sub = fixture("subagent_start");
    json!({"turn_id": sub["turn_id"], "agent_id": sub["agent_id"], "agent_type": "default",
           "transcript_path": rollout.to_str().unwrap()})
}

#[test]
fn a_subagents_request_is_checked_against_its_own_rollout() {
    let lab = Lab::new();
    let mut e = engine();
    let mut w = lab.on_and_wait(&mut e);
    lab.deliver(&mut e, &mut w, "ask a subagent").unwrap();
    let theirs = lab.dir.path().join("subagent.jsonl");
    std::fs::copy(&lab.rollout, &theirs).unwrap();
    lab.hook_with(&mut e, "pre_tool_use_bash", of_subagent(&theirs));
    let HookReply::PermWait(p) = lab.hook_with(&mut e, "permission_request", of_subagent(&theirs))
    else {
        panic!("expected an approval wait")
    };
    // The session's rollout stays its own agent's.
    assert_eq!(
        e.sessions[&lab.sid].rollout.as_deref(),
        lab.rollout.to_str()
    );
    assert!(lab.decide(&mut e, 1, Decision::Allow).ok);
    let rollout = e.allow_gate(&lab.sid, p.key).unwrap().unwrap();
    assert_eq!(rollout, theirs.to_str().unwrap());
    // The session's own agent goes on meanwhile.
    lab.hook(&mut e, "post_tool_use_bash");
    let reading = (rollout.clone(), crate::codex::sandbox(&rollout));
    assert_eq!(
        e.finish_allow(&lab.sid, p.key, Some(reading), far()),
        AllowCheck::Allow
    );
}

#[test]
fn a_request_of_the_session_survives_a_subagents_hook() {
    let lab = Lab::new();
    let mut e = engine();
    let mut w = lab.on_and_wait(&mut e);
    lab.deliver(&mut e, &mut w, "go").unwrap();
    lab.hook(&mut e, "pre_tool_use_bash");
    let HookReply::PermWait(p) = lab.hook(&mut e, "permission_request") else {
        panic!("expected an approval wait")
    };
    assert!(lab.decide(&mut e, 1, Decision::Allow).ok);
    let rollout = e.allow_gate(&lab.sid, p.key).unwrap().unwrap();
    assert_eq!(rollout, lab.rollout.to_str().unwrap());
    let theirs = lab.dir.path().join("subagent.jsonl");
    std::fs::copy(&lab.rollout, &theirs).unwrap();
    lab.hook_with(&mut e, "post_tool_use_bash", of_subagent(&theirs));
    let reading = (rollout.clone(), crate::codex::sandbox(&rollout));
    assert_eq!(
        e.finish_allow(&lab.sid, p.key, Some(reading), far()),
        AllowCheck::Allow
    );
}

#[test]
fn a_subagent_without_a_sandbox_turns_rc_off() {
    let lab = Lab::new();
    let mut e = engine();
    let mut w = lab.on_and_wait(&mut e);
    lab.deliver(&mut e, &mut w, "ask a subagent").unwrap();
    let theirs = lab.dir.path().join("subagent.jsonl");
    std::fs::write(&theirs, "").unwrap();
    lab.hook_with(&mut e, "pre_tool_use_bash", of_subagent(&theirs));
    assert!(!e.session(&lab.sid).unwrap().rc);
}

#[test]
fn after_a_restart_a_subagents_first_hooks_keep_rc_on() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        let mut w = lab.on_and_wait(&mut e);
        lab.deliver(&mut e, &mut w, "ask a subagent").unwrap();
    }
    // The session's sandbox isn't read yet: a subagent's hooks vouch for their own.
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    let theirs = lab.dir.path().join("subagent.jsonl");
    std::fs::copy(&lab.rollout, &theirs).unwrap();
    lab.hook_with(&mut e, "pre_tool_use_bash", of_subagent(&theirs));
    assert!(e.session(&lab.sid).unwrap().rc);
    let r = lab.hook_with(&mut e, "permission_request", of_subagent(&theirs));
    assert!(matches!(r, HookReply::PermWait(_)), "shown on devices");
    assert!(e.session(&lab.sid).unwrap().rc);
}
