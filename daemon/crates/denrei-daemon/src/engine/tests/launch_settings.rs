//! A launched session's settings: chosen at `launch.start`, changed with `launch.settings`
//! (in place for Claude Code, whose process the daemon runs; for Codex while the session is
//! idle, by a wake that switches the thread), and what failures leave. As in
//! `launching.rs`, the agents' commands are not run: the tests read the runner's actions
//! and report back.

use super::launching::*;
use super::*;
use crate::launch::{Action, launch_prompt, wake_prompt};
use denrei_proto::LaunchSettings;

fn chosen(model: Option<&str>, effort: Option<&str>, mode: Option<&str>) -> LaunchSettings {
    LaunchSettings {
        model: model.map(str::to_owned),
        effort: effort.map(str::to_owned),
        mode: mode.map(str::to_owned),
    }
}

fn start_with(lab: &Lab, e: &mut Engine, agent: Agent, s: &LaunchSettings) -> CommandResult {
    lab.command(
        e,
        &cmd(CommandOp::LaunchStart {
            agent,
            path: lab.repo.clone(),
            worktree: false,
            prompt: Some("go".into()),
            attachments: vec![],
            model: s.model.clone(),
            effort: s.effort.clone(),
            mode: s.mode.clone(),
            resume: None,
        }),
    )
}

fn change(e: &mut Engine, sid: &str, s: &LaunchSettings) -> CommandResult {
    e.command(
        "phone",
        &cmd(CommandOp::LaunchSettings {
            s: sid.into(),
            model: s.model.clone(),
            effort: s.effort.clone(),
            mode: s.mode.clone(),
        }),
    )
}

fn notices(evs: &[EventBody], code: &str) -> Vec<String> {
    evs.iter()
        .filter_map(|b| match b {
            EventBody::Notice { code: c, text, .. } if c == code => Some(text.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn launch_settings_are_checked_and_passed() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let mut events = e.subscribe();
    let s = chosen(Some("opus"), Some("high"), Some("plan"));
    launch_id(&start_with(&lab, &mut e, Agent::Claude, &s));
    assert_eq!(opened(&mut e).settings, s);
    assert_eq!(launches(&drain(&mut events))[0].settings, s);
    // Values that aren't on the lists, flags in disguise included, are refused, and so is
    // bypassPermissions. Nothing is started for them.
    for bad in [
        chosen(Some("--dangerously-skip-permissions"), None, None),
        chosen(Some("-x"), None, None),
        chosen(Some("opus --permission-mode bypassPermissions"), None, None),
        chosen(Some("opus\n"), None, None),
        chosen(Some(&"a".repeat(65)), None, None),
        chosen(None, Some("extreme"), None),
        chosen(None, None, Some("bypassPermissions")),
        chosen(None, None, Some("default")),
    ] {
        let r = start_with(&lab, &mut e, Agent::Claude, &bad);
        assert_eq!(r.code.as_deref(), Some("bad_setting"), "{bad:?}");
    }
    // Codex takes its own modes only.
    for bad in ["acceptEdits", "bypassPermissions", "dontAsk"] {
        let r = start_with(&lab, &mut e, Agent::Codex, &chosen(None, None, Some(bad)));
        assert_eq!(r.code.as_deref(), Some("bad_setting"), "{bad}");
    }
    assert!(e.take_launch_actions().is_empty());
    assert!(e.take_owned_actions().is_empty());
    // The session, bound at once, says what it runs with.
    let sid = e
        .launches
        .values()
        .find_map(|l| l.rec.session_id.clone())
        .unwrap();
    let l = e.session(&sid).unwrap().launch.unwrap();
    assert_eq!(
        (l.settings, l.restarting, l.held.as_deref()),
        (s, false, Some("daemon"))
    );

    // Where unsafe modes are allowed, bypassPermissions may be asked for.
    let mut e = lab.engine(Config {
        allow_unsafe_modes: true,
        ..Config::default()
    });
    let r = start_with(
        &lab,
        &mut e,
        Agent::Claude,
        &chosen(None, None, Some("bypassPermissions")),
    );
    assert!(r.ok, "{r:?}");
}

#[test]
fn settings_are_checked_and_change_only_for_launched_sessions() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let new = chosen(Some("opus"), None, None);
    assert_eq!(
        change(&mut e, "claude:nope", &new).code.as_deref(),
        Some("no_session")
    );
    bound_claude(&lab, &mut e, "");
    e.take_launch_actions();
    // Bad values are refused before anything else.
    let r = change(&mut e, LSID, &chosen(None, None, Some("bypassPermissions")));
    assert_eq!(r.code.as_deref(), Some("bad_setting"));
    let r = change(&mut e, LSID, &chosen(Some("-x"), None, None));
    assert_eq!(r.code.as_deref(), Some("bad_setting"));
    // The same settings: nothing to do.
    let r = change(&mut e, LSID, &LaunchSettings::default());
    assert_eq!(r.message.as_deref(), Some("unchanged"));
    assert!(e.take_launch_actions().is_empty());
    assert!(e.take_owned_actions().is_empty());
    // A session turned on at the PC has no launch.
    let _w = on_and_wait(&mut e);
    assert_eq!(
        change(&mut e, SID, &new).code.as_deref(),
        Some("not_launched")
    );
    // rc off: the daemon lets the conversation go.
    assert!(
        e.command("phone", &cmd(CommandOp::SessionRcOff { s: LSID.into() }))
            .ok
    );
    // rc off ended the launch: its settings no longer change.
    assert_eq!(
        change(&mut e, LSID, &new).code.as_deref(),
        Some("not_launched")
    );
}

#[test]
fn settings_survive_a_daemon_restart() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let rollout = lab_rollout(&lab);
    let s = chosen(Some("gpt-5.2-codex"), Some("xhigh"), None);
    {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let id = launch_id(&start_with(&lab, &mut e, Agent::Codex, &s));
        e.launch_started(&id, None);
        done(codex_hook(
            &mut e,
            &rollout,
            "UserPromptSubmit",
            json!({"prompt": launch_prompt(&id)}),
        ));
    }
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    assert_eq!(e.session(CSID).unwrap().launch.unwrap().settings, s);
    assert_eq!(e.welcome_launches()[0].settings, s);
    // Its first wake still gives the thread the settings.
    assert!(e.take_launch_actions().iter().any(|a| matches!(
        a,
        Action::Wake { settings: Some(x), .. } if *x == s
    )));
}

/// A resident launched Codex session whose `Stop` hook waits.
fn waiting_codex(lab: &Lab, e: &mut Engine, rollout: &str) -> (String, StopWait) {
    let id = resident_codex(lab, e, rollout);
    assert!(lab_send(e, CSID, "first").ok);
    let wake = match &e.take_launch_actions()[..] {
        [
            Action::Wake {
                wake,
                settings: None,
                ..
            },
        ] => wake.clone(),
        other => panic!("expected a plain wake, got {other:?}"),
    };
    let turn =
        json!({"prompt": wake_prompt(&wake), "turn_id": "01a27877-0000-7000-8000-000000000001"});
    assert_eq!(
        done(codex_hook(e, rollout, "UserPromptSubmit", turn)),
        confirmed()
    );
    let HookReply::Deliver(d) = codex_hook(
        e,
        rollout,
        "Stop",
        json!({"turn_id": "01a27877-0000-7000-8000-000000000001", "stop_hook_active": false}),
    ) else {
        panic!("expected the instruction")
    };
    e.confirm_delivery(&d).unwrap();
    let HookReply::StopWait(w) = codex_hook(
        e,
        rollout,
        "Stop",
        json!({"turn_id": "01a27877-0000-7000-8000-000000000001", "stop_hook_active": true, "last_assistant_message": "done"}),
    ) else {
        panic!("expected a wait")
    };
    (id, w)
}

fn catalog_model(model: &str, efforts: &[&str]) -> denrei_proto::AgentModel {
    denrei_proto::AgentModel {
        model: model.into(),
        name: model.to_uppercase(),
        default_effort: None,
        efforts: efforts.iter().map(|e| e.to_string()).collect(),
        default: false,
    }
}

#[test]
fn codex_efforts_of_its_catalog_are_taken() {
    let lab = Lab::new();
    let rollout = lab_rollout(&lab);
    let mut e = lab.engine(Config::default());
    // Without a catalog, only the fixed list.
    let r = start_with(
        &lab,
        &mut e,
        Agent::Codex,
        &chosen(None, Some("persistent"), None),
    );
    assert_eq!(r.code.as_deref(), Some("bad_setting"), "{r:?}");
    e.set_codex_models(std::sync::Arc::new(
        crate::launch::models::Catalog::with_models(vec![
            catalog_model("gpt-a", &["low", "persistent"]),
            catalog_model("gpt-b", &["low", "sustained"]),
        ]),
    ));
    // The model's own levels; for the default model, the first model's.
    for ok in [
        chosen(Some("gpt-a"), Some("persistent"), None),
        chosen(None, Some("persistent"), None),
        chosen(Some("gpt-typed"), Some("minimal"), None),
    ] {
        let r = start_with(&lab, &mut e, Agent::Codex, &ok);
        assert!(r.ok, "{ok:?}: {r:?}");
        assert!(matches!(
            &e.take_launch_actions()[..],
            [Action::Start { settings, .. }] if *settings == ok
        ));
    }
    for bad in [
        chosen(Some("gpt-b"), Some("persistent"), None),
        chosen(None, Some("sustained"), None),
        chosen(Some("gpt-typed"), Some("persistent"), None),
    ] {
        let r = start_with(&lab, &mut e, Agent::Codex, &bad);
        assert_eq!(r.code.as_deref(), Some("bad_setting"), "{bad:?}");
    }
    // Claude Code's levels are its own.
    let r = start_with(
        &lab,
        &mut e,
        Agent::Claude,
        &chosen(None, Some("persistent"), None),
    );
    assert_eq!(r.code.as_deref(), Some("bad_setting"));
    assert!(e.take_launch_actions().is_empty());

    // launch.settings is checked alike.
    let mut e = lab.engine(Config::default());
    e.set_codex_models(std::sync::Arc::new(
        crate::launch::models::Catalog::with_models(vec![
            catalog_model("gpt-a", &["low", "persistent"]),
            catalog_model("gpt-b", &["low", "sustained"]),
        ]),
    ));
    let (_, _w) = waiting_codex(&lab, &mut e, &rollout);
    let r = change(
        &mut e,
        CSID,
        &chosen(Some("gpt-a"), Some("sustained"), None),
    );
    assert_eq!(r.code.as_deref(), Some("bad_setting"), "{r:?}");
    let new = chosen(Some("gpt-b"), Some("sustained"), None);
    let r = change(&mut e, CSID, &new);
    assert!(r.ok, "{r:?}");
    assert_eq!(e.session(CSID).unwrap().launch.unwrap().settings, new);
}

#[test]
fn codex_settings_apply_from_the_next_wake() {
    let lab = Lab::new();
    let rollout = lab_rollout(&lab);
    let mut e = lab.engine(Config::default());
    let (id, mut w) = waiting_codex(&lab, &mut e, &rollout);
    let mut events = e.subscribe();
    let new = chosen(Some("gpt-5.2-codex"), Some("high"), Some("plan"));
    // Not a mode Codex takes.
    let r = change(
        &mut e,
        CSID,
        &chosen(Some("gpt-5.2-codex"), None, Some("acceptEdits")),
    );
    assert_eq!(r.code.as_deref(), Some("bad_setting"));
    let r = change(&mut e, CSID, &new);
    assert!(r.ok, "{r:?}");
    assert_eq!(r.message.as_deref(), Some("applies from the next turn"));
    assert_eq!(e.session(CSID).unwrap().launch.unwrap().settings, new);
    assert_eq!(
        notices(&drain(&mut events), "launch.settings_changed"),
        ["The new settings apply from Codex's next turn."]
    );
    // The waiting `Stop` is let go, so the next instruction starts a turn.
    assert!(matches!(w.rx.try_recv(), Ok(WaitSignal::Release)));
    // Codex can't be taken back to its default model, nor its default mode.
    for back in [
        chosen(None, Some("high"), Some("plan")),
        chosen(Some("gpt-5.2-codex"), Some("high"), None),
    ] {
        let r = change(&mut e, CSID, &back);
        assert_eq!(
            (r.code.as_deref(), r.message.as_deref()),
            (
                Some("bad_setting"),
                Some(
                    "Codex can't take a running session back to its default model, effort or permission mode; choose one"
                )
            )
        );
    }
    // The next instruction's wake carries the settings, as an exec of the launch.
    assert!(lab_send(&mut e, CSID, "second").ok);
    let wake = match &e.take_launch_actions()[..] {
        [
            Action::Wake {
                wake,
                settings: Some(s),
                ..
            },
        ] if *s == new => wake.clone(),
        other => panic!("expected a settings wake, got {other:?}"),
    };
    assert!(e.launches[&id].exec_running);
    assert_eq!(
        change(&mut e, CSID, &new).message.as_deref(),
        Some("unchanged")
    );
    assert_eq!(
        change(&mut e, CSID, &chosen(Some("x"), Some("high"), Some("plan")))
            .code
            .as_deref(),
        Some("busy")
    );
    let turn = "01a27879-0000-7000-8000-000000000001";
    assert_eq!(
        done(codex_hook(
            &mut e,
            &rollout,
            "UserPromptSubmit",
            json!({"prompt": wake_prompt(&wake), "turn_id": turn})
        )),
        confirmed()
    );
    assert!(!e.launches[&id].rec.settings_pending);
    // Its `Stop` returns at once, so the exec exits; a plain wake then delivers.
    assert_eq!(
        done(codex_hook(
            &mut e,
            &rollout,
            "Stop",
            json!({"turn_id": turn, "stop_hook_active": false})
        )),
        None
    );
    e.launch_exec_exited(&id, None);
    e.launch_stopped(&id);
    let wake = match &e.take_launch_actions()[..] {
        [
            Action::Wake {
                wake,
                settings: None,
                ..
            },
        ] => wake.clone(),
        other => panic!("expected a plain wake, got {other:?}"),
    };
    let turn = "01a2787a-0000-7000-8000-000000000001";
    assert_eq!(
        done(codex_hook(
            &mut e,
            &rollout,
            "UserPromptSubmit",
            json!({"prompt": wake_prompt(&wake), "turn_id": turn})
        )),
        confirmed()
    );
    match codex_hook(
        &mut e,
        &rollout,
        "Stop",
        json!({"turn_id": turn, "stop_hook_active": false}),
    ) {
        HookReply::Deliver(d) => assert_eq!(d.text, "[denrei] second"),
        _ => panic!("expected the instruction"),
    }
    assert!(notices(&drain(&mut events), "launch.settings_failed").is_empty());
}

#[test]
fn a_codex_settings_wake_that_fails_keeps_the_settings_it_had() {
    let lab = Lab::new();
    let rollout = lab_rollout(&lab);
    let mut e = lab.engine(Config::default());
    let (id, _w) = waiting_codex(&lab, &mut e, &rollout);
    let new = chosen(Some("gpt-5.2-codex"), None, None);
    assert!(change(&mut e, CSID, &new).ok);
    // Changed again before Codex took them: a failure goes back to what it had before both.
    let newer = chosen(Some("gpt-5.2-codex"), Some("high"), None);
    assert!(change(&mut e, CSID, &newer).ok);
    assert!(lab_send(&mut e, CSID, "second").ok);
    let Action::Wake { wake, settings, .. } = e.take_launch_actions().remove(0) else {
        panic!("expected a wake")
    };
    assert_eq!(settings, Some(newer));
    let mut events = e.subscribe();
    // The exec exits before the wake's turn ran.
    e.launch_exec_exited(&id, Some(Text::plain("error: unknown model")));
    let evs = drain(&mut events);
    assert_eq!(
        notices(&evs, "launch.settings_failed"),
        [
            "Codex couldn't switch to the new settings (error: unknown model). It runs with the settings it had."
        ]
    );
    assert!(notices(&evs, "launch.wake_failed").is_empty());
    assert!(
        e.session(CSID)
            .unwrap()
            .launch
            .unwrap()
            .settings
            .is_default()
    );
    assert!(!e.launches[&id].exec_running);
    // A plain wake delivers what is queued; the old marker is no longer accepted.
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Wake { settings: None, .. }]
    ));
    let out = done(codex_hook(
        &mut e,
        &rollout,
        "UserPromptSubmit",
        json!({"prompt": wake_prompt(&wake), "turn_id": "01a2787b-0000-7000-8000-000000000001"}),
    ));
    assert_eq!(out.unwrap()["decision"], "block");
}

#[test]
fn a_mode_the_thread_took_stays_when_the_wake_then_fails() {
    let lab = Lab::new();
    let rollout = lab_rollout(&lab);
    let mut e = lab.engine(Config::default());
    let (id, _w) = waiting_codex(&lab, &mut e, &rollout);
    let new = chosen(Some("gpt-5.2-codex"), None, Some("plan"));
    assert!(change(&mut e, CSID, &new).ok);
    assert!(lab_send(&mut e, CSID, "second").ok);
    let Action::Wake { wake, settings, .. } = e.take_launch_actions().remove(0) else {
        panic!("expected a wake")
    };
    assert_eq!(settings, Some(new.clone()));
    // `thread/settings/update` succeeded, then the exec failed: the thread has them.
    e.launch_settings_taken(&id, &wake);
    let mut events = e.subscribe();
    e.launch_exec_exited(&id, Some(Text::plain("error: no turn")));
    let evs = drain(&mut events);
    assert!(notices(&evs, "launch.settings_failed").is_empty());
    assert_eq!(notices(&evs, "launch.wake_failed").len(), 1);
    assert_eq!(e.session(CSID).unwrap().launch.unwrap().settings, new);
    assert!(!e.launches[&id].rec.settings_pending);
    // A plain wake delivers what is queued.
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Wake { settings: None, .. }]
    ));
}

#[test]
fn a_settings_wake_that_ran_no_turn_leaves_a_turn_from_the_mac_alone() {
    let lab = Lab::new();
    let rollout = lab_rollout(&lab);
    let mut e = lab.engine(Config::default());
    let (id, _w) = waiting_codex(&lab, &mut e, &rollout);
    assert!(change(&mut e, CSID, &chosen(Some("gpt-5.2-codex"), None, None)).ok);
    assert!(lab_send(&mut e, CSID, "second").ok);
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Wake {
            settings: Some(_),
            ..
        }]
    ));
    // A turn starts at the Mac meanwhile; then the wake's `exec` fails.
    done(codex_hook(
        &mut e,
        &rollout,
        "UserPromptSubmit",
        json!({"prompt": "look at this", "turn_id": "01a2787c-0000-7000-8000-000000000001"}),
    ));
    assert_eq!(turn_of(&e, CSID), TurnState::Running);
    e.launch_exec_exited(&id, Some(Text::plain("error: unknown model")));
    assert_eq!(turn_of(&e, CSID), TurnState::Running);
    assert!(!e.launches[&id].exec_running);
}

#[test]
fn a_codex_settings_wake_that_never_starts_is_stopped() {
    let lab = Lab::new();
    let rollout = lab_rollout(&lab);
    let mut e = lab.engine(Config::default());
    let (id, _w) = waiting_codex(&lab, &mut e, &rollout);
    assert!(change(&mut e, CSID, &chosen(Some("gpt-5.2-codex"), None, None)).ok);
    assert!(lab_send(&mut e, CSID, "second").ok);
    let Action::Wake { wake, .. } = e.take_launch_actions().remove(0) else {
        panic!("expected a wake")
    };
    assert_eq!(e.launch_wake_timeout(&id, &wake), None);
    assert!(
        e.session(CSID)
            .unwrap()
            .launch
            .unwrap()
            .settings
            .is_default()
    );
    // Its exec is stopped; once it exits, a plain wake follows.
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Stop { .. }]
    ));
    e.launch_exec_exited(&id, Some(Text::plain("terminated")));
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Wake { settings: None, .. }]
    ));
    // A settings wake that never got to start its exec leaves nothing to stop.
    assert!(!e.launches[&id].rec.stop_pending);
}

#[test]
fn a_codex_launch_with_settings_gives_them_to_its_first_wake() {
    let lab = Lab::new();
    let rollout = lab_rollout(&lab);
    let mut e = lab.engine(Config::default());
    let s = chosen(None, Some("low"), None);
    let id = launch_id(&start_with(&lab, &mut e, Agent::Codex, &s));
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Start { settings, sandbox_flag: true, .. }] if *settings == s
    ));
    e.launch_started(&id, Some(fake_exec(4242)));
    done(codex_hook(
        &mut e,
        &rollout,
        "UserPromptSubmit",
        json!({"prompt": launch_prompt(&id)}),
    ));
    done(codex_hook(
        &mut e,
        &rollout,
        "Stop",
        json!({"stop_hook_active": false}),
    ));
    e.launch_exec_exited(&id, None);
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Wake { settings: Some(x), .. }] if *x == s
    ));
    // A wake withdrawn before its exec started (an End) leaves nothing to stop.
    let r = e.command(
        "phone",
        &cmd(CommandOp::SessionEnd {
            s: Some(CSID.into()),
            launch: None,
        }),
    );
    assert!(r.ok, "{r:?}");
    let wake = e.launches[&id].settings_wake.clone().unwrap();
    e.launch_wake_failed(&id, &wake, Text::plain("withdrawn"));
    assert!(!e.launches[&id].exec_running && !e.launches[&id].rec.stop_pending);
}

/// Wake `wake`'s check turn `turn` takes the queued instruction at its `Stop`, then ends
/// with its `Stop` waiting.
fn deliver_and_wait(e: &mut Engine, rollout: &str, wake: &str, turn: &str) {
    done(codex_hook(
        e,
        rollout,
        "UserPromptSubmit",
        json!({"prompt": wake_prompt(wake), "turn_id": turn}),
    ));
    let HookReply::Deliver(d) = codex_hook(
        e,
        rollout,
        "Stop",
        json!({"turn_id": turn, "stop_hook_active": false}),
    ) else {
        panic!("expected the instruction")
    };
    e.confirm_delivery(&d).unwrap();
    let _ = codex_hook(
        e,
        rollout,
        "Stop",
        json!({"turn_id": turn, "stop_hook_active": true}),
    );
}

#[test]
fn a_plan_launch_runs_manual_until_a_wake_takes_plan() {
    let lab = Lab::new();
    let rollout = lab_rollout(&lab);
    let mut e = lab.engine(Config::default());
    let plan = chosen(None, None, Some("plan"));
    let id = launch_id(&start_with(&lab, &mut e, Agent::Codex, &plan));
    e.take_launch_actions();
    assert_eq!(
        e.launches[&id].rec.prev_settings.mode.as_deref(),
        Some("manual")
    );
    e.launch_started(&id, Some(fake_exec(4242)));
    done(codex_hook(
        &mut e,
        &rollout,
        "UserPromptSubmit",
        json!({"prompt": launch_prompt(&id)}),
    ));
    done(codex_hook(
        &mut e,
        &rollout,
        "Stop",
        json!({"stop_hook_active": false}),
    ));
    e.launch_exec_exited(&id, None);
    let Action::Wake { wake, .. } = e.take_launch_actions().remove(0) else {
        panic!("expected a wake")
    };
    // Codex refuses the update: it runs `manual`, and the launch says so.
    e.launch_mode_sending(&id, &wake);
    assert!(e.launches[&id].rec.mode_unknown);
    e.launch_mode_not_taken(&id, &wake);
    assert!(!e.launches[&id].rec.mode_unknown);
    e.launch_wake_failed(
        &id,
        &wake,
        Text::plain("thread/settings/update: method not found"),
    );
    let shown = e.session(CSID).unwrap().launch.unwrap().settings;
    assert_eq!(shown.mode.as_deref(), Some("manual"));
    // The plain wake after it delivers the launch's prompt; its turn ends, and its `Stop`
    // waits.
    let Action::Wake {
        wake,
        settings: None,
        ..
    } = e.take_launch_actions().remove(0)
    else {
        panic!("expected a plain wake")
    };
    deliver_and_wait(
        &mut e,
        &rollout,
        &wake,
        "01a2787b-0000-7000-8000-000000000001",
    );
    // Plan again is a change, not "unchanged".
    let r = change(&mut e, CSID, &plan);
    assert!(
        r.ok && r.message.as_deref() != Some(Text::unchanged().english()),
        "{r:?}"
    );
    assert!(lab_send(&mut e, CSID, "next").ok);
    let Action::Wake { wake, settings, .. } = e.take_launch_actions().remove(0) else {
        panic!("expected a wake")
    };
    assert_eq!(settings, Some(plan.clone()));
    // Its answer is lost: the mode is unknown, approvals go to the device, and the same
    // settings again are sent again.
    e.launch_mode_sending(&id, &wake);
    e.launch_wake_failed(&id, &wake, Text::command_slow());
    assert!(e.launches[&id].rec.mode_unknown);
    // The plain wake delivers "next"; its turn ends, and its `Stop` waits.
    let Action::Wake {
        wake,
        settings: None,
        ..
    } = e.take_launch_actions().remove(0)
    else {
        panic!("expected a plain wake")
    };
    deliver_and_wait(
        &mut e,
        &rollout,
        &wake,
        "01a2787b-0000-7000-8000-000000000002",
    );
    let shown = e.session(CSID).unwrap().launch.unwrap().settings;
    let r = change(&mut e, CSID, &shown);
    assert!(
        r.ok && r.message.as_deref() != Some(Text::unchanged().english()),
        "{r:?}"
    );
}

#[test]
fn codex_in_auto_leaves_approvals_to_its_reviewer() {
    // By the mode Codex took (`prev_settings`), not one still to apply, and only while
    // known.
    for (shown, taken, unknown, asks) in [
        (Some("auto"), Some("auto"), false, false),
        (Some("manual"), Some("manual"), false, true),
        (None, None, false, true),
        (Some("auto"), Some("manual"), false, true),
        (Some("manual"), Some("auto"), false, false),
        (Some("auto"), Some("auto"), true, true),
    ] {
        let mode = (shown, taken, unknown);
        let lab = Lab::new();
        let rollout = lab_rollout(&lab);
        let mut e = lab.engine(Config::default());
        let id = resident_codex(&lab, &mut e, &rollout);
        let rec = &mut e.launches.get_mut(&id).unwrap().rec;
        rec.settings.mode = shown.map(str::to_owned);
        rec.prev_settings.mode = taken.map(str::to_owned);
        rec.mode_unknown = unknown;
        assert!(lab_send(&mut e, CSID, "first").ok);
        let Action::Wake { wake, .. } = e.take_launch_actions().remove(0) else {
            panic!("expected a wake")
        };
        let turn = "01a27877-0000-7000-8000-000000000001";
        done(codex_hook(
            &mut e,
            &rollout,
            "UserPromptSubmit",
            json!({"prompt": wake_prompt(&wake), "turn_id": turn}),
        ));
        let HookReply::Deliver(d) = codex_hook(
            &mut e,
            &rollout,
            "Stop",
            json!({"turn_id": turn, "stop_hook_active": false}),
        ) else {
            panic!("expected the instruction")
        };
        e.confirm_delivery(&d).unwrap();
        let reply = codex_hook(
            &mut e,
            &rollout,
            "PermissionRequest",
            json!({"turn_id": turn, "tool_name": "Bash",
                "tool_input": {"command": "curl -sI https://example.com"}}),
        );
        assert_eq!(matches!(reply, HookReply::PermWait(_)), asks, "{mode:?}");
        if !asks {
            assert!(matches!(reply, HookReply::Done(None)));
        }
    }
}
