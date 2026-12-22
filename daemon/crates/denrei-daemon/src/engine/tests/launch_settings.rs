//! A launched session's settings: chosen at `launch.start`, changed with `launch.settings`
//! while the session is idle (a Claude Code restart that binds the session back, a Codex
//! wake that switches the thread), and what failures leave. As in `launching.rs`, the
//! agents' commands are not run: the tests read the runner's actions and report back.

use super::launching::*;
use super::*;
use crate::launch::{Action, launch_prompt, wake_prompt};
use denrei_proto::{LaunchSettings, LaunchState};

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

/// A bound Claude launch whose bind turn ended: its `Stop` hook waits.
fn idle_claude(lab: &Lab, e: &mut Engine) -> (String, StopWait) {
    let id = bound_claude(lab, e, "");
    let HookReply::StopWait(w) =
        claude_hook(e, UUID, "Stop", json!({"last_assistant_message": "ready"}))
    else {
        panic!("expected a wait")
    };
    e.take_launch_actions();
    (id, w)
}

/// Changes an idle Claude session's settings: returns the restart's token.
fn restart(e: &mut Engine, id: &str, s: &LaunchSettings) -> String {
    let r = change(e, LSID, s);
    assert!(r.ok, "{r:?}");
    assert_eq!(r.message.as_deref(), Some("restarting"));
    match &e.take_launch_actions()[..] {
        [
            Action::Restart {
                id: l,
                token,
                short_id,
                session_uuid,
                settings,
                ..
            },
        ] => {
            assert_eq!(
                (
                    l.as_str(),
                    short_id.as_str(),
                    session_uuid.as_str(),
                    settings
                ),
                (id, "b3372839", UUID, s)
            );
            token.clone()
        }
        other => panic!("expected a restart, got {other:?}"),
    }
}

#[test]
fn launch_settings_are_checked_and_passed() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let mut events = e.subscribe();
    let s = chosen(Some("opus"), Some("high"), Some("plan"));
    let id = launch_id(&start_with(&lab, &mut e, Agent::Claude, &s));
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Start { settings, .. }] if *settings == s
    ));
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
    // The session says what it runs with once bound.
    e.launch_started(&id, Some("b3372839".into()), None);
    assert_eq!(
        done(claude_hook(
            &mut e,
            UUID,
            "UserPromptSubmit",
            json!({"prompt": launch_prompt(&id)})
        )),
        confirmed()
    );
    let l = e.session(LSID).unwrap().launch.unwrap();
    assert_eq!((l.settings, l.restarting), (s, false));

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
fn a_claude_session_restarts_with_new_settings_and_binds_back() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, w) = idle_claude(&lab, &mut e);
    let epoch = e.sessions[LSID].rec.rc_epoch;
    let old_secret = e.launches[&id].rec.secret.clone();
    let mut events = e.subscribe();
    let new = chosen(Some("sonnet"), Some("max"), Some("acceptEdits"));
    let token = restart(&mut e, &id, &new);
    // It shows the settings it runs with until it is bound back.
    let l = e.session(LSID).unwrap().launch.unwrap();
    assert!(l.restarting && l.settings.is_default());
    assert_ne!(e.launches[&id].rec.secret, old_secret);
    // Busy while it restarts.
    assert_eq!(
        change(&mut e, LSID, &chosen(None, None, None))
            .code
            .as_deref(),
        Some("busy")
    );

    // An instruction sent meanwhile is queued, not handed to the old process's `Stop`.
    let r = lab_send(&mut e, LSID, "next step");
    assert!(r.ok, "{r:?}");
    assert_eq!(
        r.message.as_deref(),
        Some("queued; it will be delivered once the session has restarted")
    );
    assert!(matches!(e.stop_poll(LSID, w.waiter), StopPoll::Wait));
    // The old process stops: its end doesn't close the session.
    assert!(e.launch_restart_may_stop(&id, &token, None));
    e.launch_restart_stopped(&id, &token);
    e.stop_wait_ended(LSID, w.waiter, true);
    assert_eq!(
        done(claude_hook(
            &mut e,
            UUID,
            "SessionEnd",
            json!({"reason": "other"})
        )),
        None
    );
    let s = e.session(LSID).unwrap();
    assert!(s.rc && s.status == SessionStatus::Active && s.queue == 1);
    e.launch_restart_resumed(&id, &token);
    assert!(e.take_launch_actions().is_empty());

    // The old marker binds nothing; the new one binds the same session back, rc on in the
    // same epoch.
    let stale = done(claude_hook(
        &mut e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": launch_prompt(&old_secret), "prompt_id": "r0"}),
    ));
    assert_eq!(stale.unwrap()["decision"], "block");
    assert_eq!(
        done(claude_hook(
            &mut e,
            UUID,
            "UserPromptSubmit",
            json!({"prompt": launch_prompt(&id), "prompt_id": "r1"})
        )),
        confirmed()
    );
    let s = e.session(LSID).unwrap();
    assert!(s.rc && s.synced);
    assert_eq!(e.sessions[LSID].rec.rc_epoch, epoch);
    let l = s.launch.unwrap();
    assert!(!l.restarting && l.settings == new);
    assert_eq!(e.launches[&id].rec.state, LaunchState::Bound);
    assert!(!e.launch_restart_wanted(&id, &token));
    let evs = drain(&mut events);
    assert_eq!(
        notices(&evs, "launch.settings_changed"),
        ["Claude Code restarted with the new settings."]
    );
    assert!(
        !evs.iter()
            .any(|b| matches!(b, EventBody::SessionDisconnected { .. }))
    );
    // The stopped process's `SessionEnd` can come late: during the check turn, it is its.
    assert_eq!(
        done(claude_hook(
            &mut e,
            UUID,
            "SessionEnd",
            json!({"reason": "other"})
        )),
        None
    );
    assert_eq!(e.session(LSID).unwrap().status, SessionStatus::Active);
    // The check turn uses no tools; its `Stop` delivers what was queued.
    let out = done(claude_hook(
        &mut e,
        UUID,
        "PreToolUse",
        json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_use_id": "t1"}),
    ))
    .unwrap();
    assert_eq!(out["hookSpecificOutput"]["permissionDecision"], "deny");
    match claude_hook(
        &mut e,
        UUID,
        "Stop",
        json!({"last_assistant_message": "ready"}),
    ) {
        HookReply::Deliver(d) => assert_eq!(d.text, "[denrei] next step"),
        _ => panic!("expected the queued instruction"),
    }
    // The marker is used up.
    let again = done(claude_hook(
        &mut e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": launch_prompt(&id), "prompt_id": "r2"}),
    ));
    assert_eq!(again.unwrap()["decision"], "block");
}

#[test]
fn settings_change_only_while_idle_and_only_for_launched_sessions() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let new = chosen(Some("opus"), None, None);
    assert_eq!(
        change(&mut e, "claude:nope", &new).code.as_deref(),
        Some("no_session")
    );
    let id = bound_claude(&lab, &mut e, "");
    e.take_launch_actions();
    // The bind turn runs.
    let r = change(&mut e, LSID, &new);
    assert_eq!(
        (r.code.as_deref(), r.message.as_deref()),
        (
            Some("busy"),
            Some("a turn is running; change the settings when it is idle")
        )
    );
    assert!(e.take_launch_actions().is_empty());
    let HookReply::StopWait(_w) = claude_hook(
        &mut e,
        UUID,
        "Stop",
        json!({"last_assistant_message": "ready"}),
    ) else {
        panic!("expected a wait")
    };
    // Bad values are refused before anything else.
    let r = change(&mut e, LSID, &chosen(None, None, Some("bypassPermissions")));
    assert_eq!(r.code.as_deref(), Some("bad_setting"));
    let r = change(&mut e, LSID, &chosen(Some("-x"), None, None));
    assert_eq!(r.code.as_deref(), Some("bad_setting"));
    // The same settings: nothing to do.
    let r = change(&mut e, LSID, &LaunchSettings::default());
    assert_eq!(r.message.as_deref(), Some("unchanged"));
    assert!(e.take_launch_actions().is_empty());
    // A session turned on at the PC has no launch.
    let _w = on_and_wait(&mut e);
    assert_eq!(
        change(&mut e, SID, &new).code.as_deref(),
        Some("not_launched")
    );
    // rc off: refused as for other commands.
    assert!(
        e.command("phone", &cmd(CommandOp::SessionRcOff { s: LSID.into() }))
            .ok
    );
    assert_eq!(change(&mut e, LSID, &new).code.as_deref(), Some("rc_off"));
    assert!(e.launches[&id].restart.is_none());
}

#[test]
fn a_restart_that_couldnt_stop_the_session_leaves_it_running() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, w) = idle_claude(&lab, &mut e);
    let mut events = e.subscribe();
    let token = restart(&mut e, &id, &chosen(Some("haiku"), None, None));
    assert!(lab_send(&mut e, LSID, "later").ok);
    e.launch_restart_failed(
        &id,
        &token,
        Text::plain("claude stop: no such session"),
        false,
        false,
    );
    let s = e.session(LSID).unwrap();
    assert!(s.rc);
    let l = s.launch.unwrap();
    assert!(!l.restarting && l.settings.is_default());
    assert_eq!(
        notices(&drain(&mut events), "launch.settings_failed"),
        [
            "Claude Code couldn't restart with the new settings (claude stop: no such session). It keeps running with its previous settings."
        ]
    );
    // What was queued goes to the `Stop` hook that still waits.
    assert!(matches!(e.stop_poll(LSID, w.waiter), StopPoll::Deliver(_)));
    assert!(e.take_launch_actions().is_empty());
}

#[test]
fn a_restart_that_fails_once_stopped_turns_rc_off() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, w) = idle_claude(&lab, &mut e);
    let mut events = e.subscribe();
    let token = restart(&mut e, &id, &chosen(None, Some("low"), None));
    assert!(lab_send(&mut e, LSID, "later").ok);
    e.launch_restart_stopped(&id, &token);
    e.stop_wait_ended(LSID, w.waiter, true);
    e.launch_restart_failed(&id, &token, Text::plain("Not logged in"), true, true);
    let s = e.session(LSID).unwrap();
    assert!(!s.rc);
    assert!(!s.launch.unwrap().restarting);
    let evs = drain(&mut events);
    assert_eq!(
        notices(&evs, "launch.settings_failed"),
        [
            "Claude Code couldn't restart with the new settings (Not logged in). The session was stopped and rc is off; continue it at the Mac with claude attach b3372839."
        ]
    );
    assert!(evs.iter().any(|b| matches!(
        b,
        EventBody::SessionDisconnected { reason, .. } if reason == "the restart with new settings failed"
    )));
    // What was queued is discarded with rc off; what may run under the session id is stopped.
    assert!(evs.iter().any(|b| matches!(
        b,
        EventBody::PromptState {
            state: PromptState::Discarded,
            ..
        }
    )));
    assert_eq!(
        e.take_launch_actions(),
        vec![Action::Stop {
            id: id.clone(),
            agent: Agent::Claude,
            short_id: Some("b3372839".into())
        }]
    );
    assert_eq!(e.launches[&id].rec.state, LaunchState::Bound);
    // A late marked prompt binds nothing.
    let late = done(claude_hook(
        &mut e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": launch_prompt(&id), "prompt_id": "r1"}),
    ));
    assert_eq!(late.unwrap()["decision"], "block");
}

#[test]
fn a_restart_not_bound_back_in_time_fails() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, _w) = idle_claude(&lab, &mut e);
    let token = restart(&mut e, &id, &chosen(Some("opus"), None, None));
    e.launch_restart_stopped(&id, &token);
    e.launch_restart_resumed(&id, &token);
    // A timeout of another restart changes nothing.
    e.launch_restart_timeout(&id, "zzzzzzzz");
    assert!(e.session(LSID).unwrap().rc);
    e.launch_restart_timeout(&id, &token);
    assert!(!e.session(LSID).unwrap().rc);
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Stop { .. }]
    ));
}

#[test]
fn a_restart_resumed_as_unsafe_is_refused() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, _w) = idle_claude(&lab, &mut e);
    let token = restart(&mut e, &id, &chosen(None, None, Some("plan")));
    e.launch_restart_stopped(&id, &token);
    let out = done(claude_hook(
        &mut e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": launch_prompt(&id), "prompt_id": "r1", "permission_mode": "bypassPermissions"}),
    ));
    assert_eq!(out.unwrap()["decision"], "block");
    assert!(!e.session(LSID).unwrap().rc);
    assert!(e.launches[&id].restart.is_none());
}

#[test]
fn ending_a_session_while_it_restarts_stops_what_the_restart_resumes() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, _w) = idle_claude(&lab, &mut e);
    let token = restart(&mut e, &id, &chosen(Some("opus"), None, None));
    let r = e.command(
        "phone",
        &cmd(CommandOp::SessionEnd {
            s: Some(LSID.into()),
            launch: None,
        }),
    );
    assert!(r.ok, "{r:?}");
    assert!(!e.launch_restart_wanted(&id, &token));
    assert_eq!(e.launches[&id].rec.state, LaunchState::Ended);
    assert!(!e.session(LSID).unwrap().launch.unwrap().restarting);
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Stop { .. }]
    ));
    // The resume came after End's stop: it is stopped again.
    e.launch_stopped(&id);
    e.launch_restart_resumed(&id, &token);
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Stop { .. }]
    ));
    e.launch_stopped(&id);
    // So is what a failed resume may have started.
    e.launch_restart_failed(&id, &token, Text::plain("x"), true, true);
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Stop { .. }]
    ));
}

#[test]
fn rc_off_during_a_restart_stops_what_it_resumes() {
    let off = |e: &mut Engine| {
        assert!(
            e.command("phone", &cmd(CommandOp::SessionRcOff { s: LSID.into() }))
                .ok
        );
    };
    // Before the resume: it is stopped once the runner reports it resumed.
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, _w) = idle_claude(&lab, &mut e);
    let token = restart(&mut e, &id, &chosen(Some("opus"), None, None));
    assert!(e.launch_restart_may_stop(&id, &token, None));
    e.launch_restart_stopped(&id, &token);
    off(&mut e);
    assert!(!e.launch_restart_wanted(&id, &token));
    assert!(e.take_launch_actions().is_empty());
    // Kept across a restart of the daemon, whose recovery runs `claude stop`.
    assert!(e.launches[&id].rec.stop_pending);
    e.launch_restart_resumed(&id, &token);
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Stop { short_id: Some(s), .. }] if s == "b3372839"
    ));
    e.launch_stopped(&id);
    assert!(!e.launches[&id].rec.stop_pending);
    assert_eq!(e.launches[&id].rec.state, LaunchState::Bound);

    // Before its stop was let run, or between a failed stop and its next try: nothing of
    // the restart runs, and nothing is left to stop (a restart of the daemon included).
    for failed_try in [false, true] {
        let lab = Lab::new();
        let mut e = lab.engine(Config::default());
        let (id, _w) = idle_claude(&lab, &mut e);
        let token = restart(&mut e, &id, &chosen(Some("opus"), None, None));
        if failed_try {
            assert!(e.launch_restart_may_stop(&id, &token, None));
            e.launch_restart_stop_retried(&id, &token);
        }
        off(&mut e);
        assert!(!e.launches[&id].rec.stop_pending && !e.launches[&id].rec.restarting);
        assert!(!e.launch_restart_may_stop(&id, &token, None));
        assert!(e.take_launch_actions().is_empty());
    }

    // A withdrawn restart that resumed nothing leaves nothing to stop.
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, _w) = idle_claude(&lab, &mut e);
    let token = restart(&mut e, &id, &chosen(Some("opus"), None, None));
    assert!(e.launch_restart_may_stop(&id, &token, None));
    off(&mut e);
    assert!(e.launches[&id].rec.stop_pending);
    e.launch_restart_failed(
        &id,
        &token,
        Text::plain("the restart was withdrawn"),
        true,
        false,
    );
    assert!(e.take_launch_actions().is_empty());
    assert!(!e.launches[&id].rec.stop_pending);

    // After the resume: it is stopped at once.
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, _w) = idle_claude(&lab, &mut e);
    let token = restart(&mut e, &id, &chosen(Some("opus"), None, None));
    e.launch_restart_stopped(&id, &token);
    e.launch_restart_resumed(&id, &token);
    off(&mut e);
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Stop { .. }]
    ));
}

#[test]
fn a_daemon_restart_during_a_restart_stops_it_and_turns_rc_off() {
    daemon_restart_during_a_restart(true);
}

#[test]
fn a_daemon_restart_before_a_restart_stopped_anything_leaves_the_session_running() {
    daemon_restart_during_a_restart(false);
}

/// The daemon restarts while a launch restarts with new settings: once its stop was let
/// run (`stop_let_run`), or before.
fn daemon_restart_during_a_restart(stop_let_run: bool) {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let before = chosen(Some("opus"), None, Some("plan"));
    let id = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let id = launch_id(&start_with(&lab, &mut e, Agent::Claude, &before));
        e.launch_started(&id, Some("b3372839".into()), None);
        done(claude_hook(
            &mut e,
            UUID,
            "UserPromptSubmit",
            json!({"prompt": launch_prompt(&id)}),
        ));
        // The bind turn's `Stop` gets the launch's prompt; the next one waits.
        let HookReply::Deliver(d) = claude_hook(
            &mut e,
            UUID,
            "Stop",
            json!({"last_assistant_message": "ready"}),
        ) else {
            panic!("expected the prompt")
        };
        e.confirm_delivery(&d).unwrap();
        let HookReply::StopWait(_w) = claude_hook(
            &mut e,
            UUID,
            "Stop",
            json!({"last_assistant_message": "done", "stop_hook_active": true}),
        ) else {
            panic!("expected a wait")
        };
        e.take_launch_actions();
        let token = restart(&mut e, &id, &chosen(Some("sonnet"), None, None));
        if stop_let_run {
            assert!(e.launch_restart_may_stop(&id, &token, None));
        }
        id
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    let actions = e.take_launch_actions();
    if !stop_let_run {
        // Its stop never ran: the session runs as it did, connected, with its settings, and
        // devices are told the change didn't happen.
        assert!(!actions.iter().any(|a| matches!(a, Action::Stop { .. })));
        let s = e.session(LSID).unwrap();
        assert!(s.rc);
        let l = s.launch.unwrap();
        assert!(!l.restarting && l.settings == before);
        let texts: Vec<String> = e
            .events_page(LSID, 0)
            .into_iter()
            .filter_map(|ev| match ev.body {
                EventBody::Notice { code, text, .. } if code == "launch.settings_failed" => {
                    Some(text)
                }
                _ => None,
            })
            .collect();
        assert_eq!(texts.len(), 1, "{texts:?}");
        assert!(
            texts[0].contains("the denrei daemon restarted"),
            "{texts:?}"
        );
        return;
    }
    assert!(actions.contains(&Action::Stop {
        id: id.clone(),
        agent: Agent::Claude,
        short_id: Some("b3372839".into())
    }));
    let s = e.session(LSID).unwrap();
    assert!(!s.rc);
    let l = s.launch.unwrap();
    // The settings it ran with before.
    assert!(!l.restarting && l.settings == before);
    assert!(!e.launches[&id].rec.restarting);
    let out = done(claude_hook(
        &mut e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": launch_prompt(&id), "prompt_id": "r1"}),
    ));
    assert_eq!(out.unwrap()["decision"], "block");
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
        e.launch_started(&id, None, None);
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
        [Action::Stop {
            agent: Agent::Codex,
            ..
        }]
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
    e.launch_started(&id, None, Some(fake_exec(4242)));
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
    e.launch_started(&id, None, Some(fake_exec(4242)));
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
