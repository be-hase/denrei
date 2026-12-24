//! A launched session's settings: chosen at `launch.start`, changed with `launch.settings`
//! (in place for Claude Code, whose process the daemon runs; for Codex from its next turn,
//! each of which names them), and what failures leave. As in `launching.rs`, the agents
//! are not run: the tests read the drivers' actions and report back.

use super::launching::*;
use super::*;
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
            take_over: None,
            copy: false,
        }),
    )
}

fn change(e: &mut Engine, sid: &str, s: &LaunchSettings) -> CommandResult {
    change_but(e, sid, s, &[])
}

fn change_but(e: &mut Engine, sid: &str, s: &LaunchSettings, keep: &[&str]) -> CommandResult {
    e.command(
        "phone",
        &cmd(CommandOp::LaunchSettings {
            s: sid.into(),
            model: s.model.clone(),
            effort: s.effort.clone(),
            mode: s.mode.clone(),
            keep: keep.iter().map(|k| k.to_string()).collect(),
        }),
    )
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

/// A device that changes one setting sends the others as it last saw them. Another device may
/// have changed those meanwhile: named in `keep`, they aren't put back.
#[test]
fn settings_kept_are_the_sessions_own() {
    let lab = Lab::new();
    let rollout = lab_rollout(&lab);
    let mut e = lab.engine(Config::default());
    let (_, _w) = waiting_codex(&lab, &mut e, &rollout);
    let auto = chosen(Some("gpt-a"), Some("low"), Some("auto"));
    assert!(change(&mut e, CSID, &auto).ok);
    assert!(
        change(
            &mut e,
            CSID,
            &chosen(Some("gpt-a"), Some("low"), Some("manual"))
        )
        .ok
    );
    // From a device that still shows `auto`, and has no effort yet.
    let r = change_but(
        &mut e,
        CSID,
        &chosen(Some("gpt-b"), None, Some("auto")),
        &["mode", "effort", "later"],
    );
    assert!(r.ok, "{r:?}");
    let settings = |e: &Engine| e.session(CSID).unwrap().launch.unwrap().settings;
    let now = chosen(Some("gpt-b"), Some("low"), Some("manual"));
    assert_eq!(settings(&e), now);
    // Without it, all are taken as given.
    assert!(change(&mut e, CSID, &auto).ok);
    assert_eq!(settings(&e), auto);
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
        let run = opened(&mut e).run;
        assert!(matches!(
            codex_opened(&mut e, &id, run, &lab.repo, &rollout),
            crate::engine::CodexStart::Wait(HookReply::Deliver(_))
        ));
    }
    let e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    assert_eq!(e.session(CSID).unwrap().launch.unwrap().settings, s);
    assert_eq!(e.welcome_launches()[0].settings, s);
    // Its next turn still names them.
    assert_eq!(e.codex_settings(CSID), Some((s, false)));
}

/// A launched Codex session whose first turn ran and ended: it waits.
fn waiting_codex(lab: &Lab, e: &mut Engine, rollout: &str) -> (String, StopWait) {
    let id = codex_launch(lab, e, rollout, "first");
    let HookReply::StopWait(w) = codex_hook(
        e,
        rollout,
        "Stop",
        json!({"stop_hook_active": false, "last_assistant_message": "done"}),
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
        let spawn = opened(&mut e);
        assert_eq!((spawn.agent, spawn.settings), (Agent::Codex, ok));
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
