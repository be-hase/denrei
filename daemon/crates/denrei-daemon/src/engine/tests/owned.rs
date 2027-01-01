//! Claude Code sessions the daemon runs itself: a launch binds at once and starts a
//! process, instructions go to it, and the process is let go when idle, on
//! `session.release`, or when the conversation is opened at the Mac, and started again by
//! the next instruction. The driver isn't run: the tests read the actions the engine hands
//! it and report back as it would.

use super::launching::*;
use super::*;
use crate::owned::OwnedAction;
use crate::owned::mac::MacHold;
use denrei_proto::{LaunchSettings, LaunchState};

pub(super) fn held(e: &Engine) -> Option<String> {
    e.session(LSID).unwrap().launch.and_then(|l| l.held)
}

pub(super) fn notices(evs: &[EventBody], code: &str) -> Vec<String> {
    evs.iter()
        .filter_map(|b| match b {
            EventBody::Notice { code: c, text, .. } if c == code => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// The turn of the process ends: its `Stop`, made of the stream's `result`.
pub(super) fn turn_ends(e: &mut Engine) -> HookReply {
    claude_hook(e, UUID, "Stop", json!({"last_assistant_message": "done"}))
}

/// Writes the conversation's transcript where Claude Code keeps it, so a later start
/// resumes it.
pub(super) fn write_transcript(e: &Engine) {
    let path = e.sessions[LSID].rec.transcript_path.clone().unwrap();
    std::fs::create_dir_all(std::path::Path::new(&path).parent().unwrap()).unwrap();
    std::fs::write(&path, "").unwrap();
}

/// A launch whose first turn ran and ended: the process waits.
pub(super) fn idle_owned(lab: &Lab, e: &mut Engine) -> (String, StopWait) {
    let id = bound_claude(lab, e, "go");
    let HookReply::StopWait(w) = turn_ends(e) else {
        panic!("expected a wait")
    };
    (id, w)
}

fn release(e: &mut Engine, interrupt: bool) -> CommandResult {
    e.command(
        "phone",
        &cmd(CommandOp::SessionRelease {
            s: LSID.into(),
            interrupt,
        }),
    )
}

#[test]
fn a_launch_binds_at_once_and_its_process_takes_the_instruction() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let mut events = e.subscribe();
    let id = start_claude(&lab, &mut e, "fix the build");
    // Nothing for the runner: the daemon starts the process itself.
    assert!(e.take_launch_actions().is_empty());
    let spawn = opened(&mut e);
    assert_eq!(spawn.sid, LSID);
    assert_eq!(spawn.conversation, UUID);
    assert_eq!(spawn.cwd, lab.repo);
    assert!(!spawn.resume && !spawn.worktree);
    assert_eq!(spawn.name.as_deref(), Some("fix the build"));
    let args = crate::owned::claude_args(&spawn);
    assert!(args.windows(2).any(|w| w == ["--session-id", UUID]));
    assert!(
        args.windows(2)
            .any(|w| w == ["--permission-prompt-tool", "stdio"])
    );
    assert!(!args.iter().any(|a| a == "--bg" || a == "--fork-session"));
    assert_eq!(e.launches[&id].rec.state, LaunchState::Bound);
    let s = e.session(LSID).unwrap();
    assert!(s.rc && s.synced);
    let l = s.launch.unwrap();
    assert_eq!(l.held.as_deref(), Some("daemon"));
    // No command to open it at the Mac while the daemon has it.
    assert_eq!(l.attach_hint, None);
    assert_eq!(s.queue, 1);
    // The process starts: it gets the instruction.
    let HookReply::Deliver(d) = started(&mut e, LSID, spawn.run) else {
        panic!("expected the instruction")
    };
    assert_eq!(d.text, "fix the build");
    assert!(e.confirm_delivery(&d));
    assert_eq!(turn_of(&e, LSID), TurnState::Running);
    let evs = drain(&mut events);
    assert!(
        evs.iter()
            .any(|b| matches!(b, EventBody::MessageUser { text, .. } if text == "fix the build"))
    );
    // Its turn ends: it waits for the next one, which is delivered at once.
    let HookReply::StopWait(w) = turn_ends(&mut e) else {
        panic!("expected a wait")
    };
    assert_eq!(turn_of(&e, LSID), TurnState::Idle);
    let r = lab_send(&mut e, LSID, "and the tests");
    assert!(r.ok, "{r:?}");
    let StopPoll::Deliver(d) = e.stop_poll(LSID, w.waiter) else {
        panic!("expected a delivery")
    };
    assert_eq!(d.text, "and the tests");
}

#[test]
fn an_idle_process_is_let_go_and_the_next_instruction_starts_it_again() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (_, _w) = idle_owned(&lab, &mut e);
    write_transcript(&e);
    let run = e.launches.values().next().unwrap().run;
    e.take_owned_actions();
    // A timer of an earlier run is ignored.
    e.owned_idle(LSID, run - 1);
    assert!(e.take_owned_actions().is_empty());
    e.owned_idle(LSID, run);
    assert_eq!(
        e.take_owned_actions(),
        vec![OwnedAction::Close {
            sid: LSID.into(),
            run,
            interrupt: false
        }]
    );
    // Free once its process is gone, and the command that opens it at the Mac is given.
    assert_eq!(held(&e).as_deref(), Some("releasing"));
    assert_eq!(e.session(LSID).unwrap().launch.unwrap().attach_hint, None);
    // Devices see the session as before.
    assert!(e.session(LSID).unwrap().rc);
    e.owned_exited(LSID, run, None);
    assert!(e.take_owned_actions().is_empty());
    assert_eq!(held(&e).as_deref(), Some("released"));
    assert_eq!(
        e.session(LSID)
            .unwrap()
            .launch
            .unwrap()
            .attach_hint
            .as_deref(),
        Some("claude --resume b3372839-fda9-47d8-b7f2-3e6aa5b5761c")
    );
    // The next instruction starts the process again, resuming the conversation.
    let r = lab_send(&mut e, LSID, "next");
    assert!(r.ok, "{r:?}");
    assert_eq!(
        r.message.as_deref(),
        Some("queued; starting Claude Code to deliver it")
    );
    let spawn = opened(&mut e);
    assert!(spawn.resume && spawn.name.is_none() && spawn.run == run + 1);
    let args = crate::owned::claude_args(&spawn);
    assert!(args.windows(2).any(|w| w == ["--resume", UUID]));
    assert_eq!(held(&e).as_deref(), Some("daemon"));
    let HookReply::Deliver(d) = started(&mut e, LSID, spawn.run) else {
        panic!("expected the instruction")
    };
    assert_eq!(d.text, "next");
}

#[test]
fn an_idle_process_stays_while_something_waits_in_it() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    bound_claude(&lab, &mut e, "go");
    let run = e.launches.values().next().unwrap().run;
    e.take_owned_actions();
    // A turn runs.
    e.owned_idle(LSID, run);
    assert!(e.take_owned_actions().is_empty());
    // An approval waits on devices.
    claude_hook(
        &mut e,
        UUID,
        "PreToolUse",
        json!({"tool_name": "Bash", "tool_input": {"command": "make"}, "tool_use_id": "t1"}),
    );
    let HookReply::PermWait(_p) = claude_hook(
        &mut e,
        UUID,
        "PermissionRequest",
        json!({"tool_name": "Bash", "tool_input": {"command": "make"}, "tool_use_id": "t1"}),
    ) else {
        panic!("expected an approval wait")
    };
    e.owned_idle(LSID, run);
    assert!(e.take_owned_actions().is_empty());
    assert_eq!(held(&e).as_deref(), Some("daemon"));
}

#[test]
fn a_stop_interrupts_the_turn() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    bound_claude(&lab, &mut e, "go");
    let run = e.launches.values().next().unwrap().run;
    e.take_owned_actions();
    let r = e.command(
        "phone",
        &cmd(CommandOp::TurnStop {
            s: LSID.into(),
            generation: None,
        }),
    );
    assert!(r.ok, "{r:?}");
    assert_eq!(
        e.take_owned_actions(),
        vec![OwnedAction::Interrupt {
            sid: LSID.into(),
            run,
            turn_gen: e.sessions[LSID].rec.turn_gen
        }]
    );
    assert_eq!(turn_of(&e, LSID), TurnState::Stopping);
    // Its result ends the turn.
    turn_ends(&mut e);
    assert_eq!(turn_of(&e, LSID), TurnState::Idle);
}

#[test]
fn settings_change_in_place_during_a_turn_too() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let mut events = e.subscribe();
    bound_claude(&lab, &mut e, "go");
    let run = e.launches.values().next().unwrap().run;
    e.take_owned_actions();
    let new = LaunchSettings {
        model: Some("opus".into()),
        effort: Some("high".into()),
        mode: Some("plan".into()),
    };
    let r = e.command(
        "phone",
        &cmd(CommandOp::LaunchSettings {
            s: LSID.into(),
            model: new.model.clone(),
            effort: new.effort.clone(),
            mode: new.mode.clone(),
            keep: vec![],
        }),
    );
    assert!(r.ok, "{r:?}");
    assert_eq!(
        e.take_owned_actions(),
        vec![OwnedAction::Settings {
            sid: LSID.into(),
            run,
            settings: new.clone(),
            prev: LaunchSettings::default(),
            seq: 1,
        }]
    );
    assert_eq!(e.session(LSID).unwrap().launch.unwrap().settings, new);
    assert_eq!(
        notices(&drain(&mut events), "launch.settings_changed"),
        ["Claude Code runs with the new settings."]
    );
    // Claude Code refused the model: it goes back to the one the process runs with.
    use crate::owned::Setting;
    // A refusal of an older process's (one let go of) changes nothing.
    e.owned_settings_failed(
        LSID,
        run - 1,
        Setting::Model,
        1,
        Some(None),
        Text::plain("no such model"),
    );
    assert_eq!(e.session(LSID).unwrap().launch.unwrap().settings, new);
    e.owned_settings_failed(
        LSID,
        run,
        Setting::Model,
        1,
        Some(None),
        Text::plain("no such model"),
    );
    let shown = e.session(LSID).unwrap().launch.unwrap().settings;
    assert_eq!(
        shown,
        LaunchSettings {
            model: None,
            ..new.clone()
        }
    );
    // A later change of it still to be answered: left to that answer.
    e.owned_settings_failed(LSID, run, Setting::Effort, 1, None, Text::plain("no"));
    assert_eq!(e.session(LSID).unwrap().launch.unwrap().settings, shown);
    assert_eq!(
        notices(&drain(&mut events), "launch.settings_failed").len(),
        2
    );
    // Claude Code's own mode changes (an approved plan) show as the session's once the mode
    // asked for is answered; an older process's don't.
    e.owned_settings_taken(LSID, run, Setting::Mode, 1, Some("plan".into()));
    e.owned_mode(LSID, run - 1, "plan");
    assert_eq!(
        e.session(LSID)
            .unwrap()
            .launch
            .unwrap()
            .settings
            .mode
            .as_deref(),
        Some("plan")
    );
    e.owned_mode(LSID, run - 1, "acceptEdits");
    assert_eq!(
        e.session(LSID)
            .unwrap()
            .launch
            .unwrap()
            .settings
            .mode
            .as_deref(),
        Some("plan")
    );
    e.owned_mode(LSID, run, "acceptEdits");
    assert_eq!(
        e.session(LSID)
            .unwrap()
            .launch
            .unwrap()
            .settings
            .mode
            .as_deref(),
        Some("acceptEdits")
    );
    e.owned_mode(LSID, run, "default");
    assert_eq!(
        e.session(LSID)
            .unwrap()
            .launch
            .unwrap()
            .settings
            .mode
            .as_deref(),
        Some("manual")
    );
}

#[test]
fn a_release_waits_for_the_turn_or_interrupts_it() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    bound_claude(&lab, &mut e, "go");
    let run = e.launches.values().next().unwrap().run;
    e.take_owned_actions();
    // During a turn: the process goes when it ends, and nothing more is taken. The
    // command that opens it at the Mac comes once it is gone.
    let mut events = e.subscribe();
    let r = release(&mut e, false);
    assert!(r.ok, "{r:?}");
    assert_eq!(
        r.message
            .as_deref()
            .map(|m| m.starts_with("Denrei lets go")),
        Some(true)
    );
    assert_eq!(r.data.as_ref().unwrap().get("attach_hint"), None);
    assert!(e.take_owned_actions().is_empty());
    let r = lab_send(&mut e, LSID, "more");
    assert_eq!(r.code.as_deref(), Some("busy"));
    assert!(matches!(turn_ends(&mut e), HookReply::Done(None)));
    assert_eq!(
        e.take_owned_actions(),
        vec![OwnedAction::Close {
            sid: LSID.into(),
            run,
            interrupt: false
        }]
    );
    assert_eq!(held(&e).as_deref(), Some("releasing"));
    // Asked again meanwhile: still on its way.
    let r = release(&mut e, false);
    assert_eq!(r.data.as_ref().unwrap()["held"], "releasing");
    e.owned_exited(LSID, run, None);
    assert_eq!(held(&e).as_deref(), Some("released"));
    // The command's result said so; devices aren't told again.
    assert!(notices(&drain(&mut events), "session.released").is_empty());
    // Let go already: said again, with the command.
    let r = release(&mut e, false);
    assert_eq!(
        r.data.as_ref().unwrap()["attach_hint"],
        format!("claude --resume {UUID}")
    );
    assert!(e.take_owned_actions().is_empty());

    // With an interrupt, at once.
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    bound_claude(&lab, &mut e, "go");
    let run = e.launches.values().next().unwrap().run;
    e.take_owned_actions();
    assert!(release(&mut e, true).ok);
    assert_eq!(
        e.take_owned_actions(),
        vec![
            OwnedAction::Interrupt {
                sid: LSID.into(),
                run,
                turn_gen: e.sessions[LSID].rec.turn_gen
            },
            // Interrupted as Stop does: no second interrupt.
            OwnedAction::Close {
                sid: LSID.into(),
                run,
                interrupt: false
            }
        ]
    );
    assert_eq!(held(&e).as_deref(), Some("releasing"));
    // Its exit as let go: nothing failed.
    let mut events = e.subscribe();
    e.owned_exited(LSID, run, None);
    assert!(notices(&drain(&mut events), "session.exited").is_empty());
    assert_eq!(turn_of(&e, LSID), TurnState::Idle);
    assert_eq!(held(&e).as_deref(), Some("released"));
}

/// The reason and position of each `prompt.state` among `evs`.
fn prompt_states(evs: &[EventBody]) -> Vec<(PromptState, Option<String>)> {
    evs.iter()
        .filter_map(|b| match b {
            EventBody::PromptState { state, reason, .. } => Some((*state, reason.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn a_conversation_opened_at_the_mac_is_given_up_and_instructions_wait_until_it_is_closed_there() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (_, _w) = idle_owned(&lab, &mut e);
    write_transcript(&e);
    let run = e.launches.values().next().unwrap().run;
    e.take_owned_actions();
    // The watcher looks for it, apart from the daemon's own process.
    let watched = e.owned_watch_list();
    assert_eq!(watched.len(), 1);
    assert_eq!(
        (watched[0].conversation.as_str(), watched[0].pid),
        (UUID, Some(4242))
    );
    // Idle: the process goes at once.
    e.owned_mac(LSID, Some(MacHold::TERMINAL));
    assert_eq!(
        e.take_owned_actions(),
        vec![OwnedAction::Close {
            sid: LSID.into(),
            run,
            interrupt: false
        }]
    );
    // Instructions wait while its process ends, and while it is open at the Mac once it
    // is gone; they start nothing.
    assert_eq!(held(&e).as_deref(), Some("releasing"));
    let mut events = e.subscribe();
    let queued = "queued; it will be delivered once the conversation is closed at the Mac";
    let r = lab_send(&mut e, LSID, "one");
    assert_eq!((r.ok, r.message.as_deref()), (true, Some(queued)), "{r:?}");
    e.owned_exited(LSID, run, None);
    assert_eq!(held(&e).as_deref(), Some("mac"));
    let r = lab_send(&mut e, LSID, "two");
    assert_eq!((r.ok, r.message.as_deref()), (true, Some(queued)), "{r:?}");
    assert!(e.take_owned_actions().is_empty());
    assert_eq!(
        prompt_states(&drain(&mut events)),
        [
            (PromptState::Queued, Some(queued.to_owned())),
            (PromptState::Queued, Some(queued.to_owned()))
        ]
    );
    // Closed at the Mac: the daemon opens it again and delivers them, in order.
    e.owned_mac(LSID, None);
    assert_eq!(held(&e).as_deref(), Some("daemon"));
    let spawn = opened(&mut e);
    assert!(spawn.resume);
    let HookReply::Deliver(d) = started(&mut e, LSID, spawn.run) else {
        panic!("expected the instruction")
    };
    assert_eq!(d.text, "one");
}

#[test]
fn a_conversation_opened_at_the_mac_during_a_turn_is_given_up_after_it() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let mut events = e.subscribe();
    bound_claude(&lab, &mut e, "go");
    let run = e.launches.values().next().unwrap().run;
    e.take_owned_actions();
    e.owned_mac(LSID, Some(MacHold::TERMINAL));
    assert!(e.take_owned_actions().is_empty());
    assert_eq!(notices(&drain(&mut events), "session.at_mac").len(), 1);
    // Told again (as the watcher does): once.
    e.owned_mac(LSID, Some(MacHold::TERMINAL));
    assert!(notices(&drain(&mut events), "session.at_mac").is_empty());
    // What is sent meanwhile isn't given to the daemon's process: it waits for the Mac.
    let r = lab_send(&mut e, LSID, "more");
    assert!(r.ok, "{r:?}");
    terminal_record(&lab);
    assert!(matches!(turn_ends(&mut e), HookReply::Done(None)));
    assert_eq!(
        e.take_owned_actions(),
        vec![OwnedAction::Close {
            sid: LSID.into(),
            run,
            interrupt: false
        }]
    );
    e.owned_exited(LSID, run, None);
    assert_eq!(held(&e).as_deref(), Some("mac"));
    assert_eq!(e.sessions[LSID].queue.len(), 1);
    assert!(e.take_owned_actions().is_empty());
    e.owned_mac(LSID, None);
    let spawn = opened(&mut e);
    let HookReply::Deliver(d) = started(&mut e, LSID, spawn.run) else {
        panic!("expected the instruction")
    };
    assert_eq!(d.text, "more");

    // Closed there again before the turn ended: the daemon keeps it.
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    bound_claude(&lab, &mut e, "go");
    e.take_owned_actions();
    e.owned_mac(LSID, Some(MacHold::TERMINAL));
    e.owned_mac(LSID, None);
    assert!(matches!(turn_ends(&mut e), HookReply::StopWait(_)));
    assert!(e.take_owned_actions().is_empty());
    assert_eq!(held(&e).as_deref(), Some("daemon"));
    assert!(lab_send(&mut e, LSID, "more").ok);
}

#[test]
fn the_history_marks_a_conversation_open_at_the_mac() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (_, _w) = idle_owned(&lab, &mut e);
    let path = e.sessions[LSID].rec.transcript_path.clone().unwrap();
    std::fs::create_dir_all(std::path::Path::new(&path).parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        format!(
            "{}\n",
            json!({"type": "user", "cwd": lab.repo, "sessionId": UUID,
                "message": {"role": "user", "content": "go"}})
        ),
    )
    .unwrap();
    let history = |e: &mut Engine| {
        let r = lab.command(
            e,
            &cmd(CommandOp::LaunchHistory {
                agent: Agent::Claude,
                path: lab.repo.clone(),
                cursor: None,
            }),
        );
        assert!(r.ok, "{r:?}");
        let c = r.data.unwrap()["conversations"].clone();
        c.as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == UUID)
            .cloned()
            .unwrap()
    };
    let c = history(&mut e);
    assert_eq!(
        (c["running"].clone(), c.get("at_mac").cloned()),
        (json!(true), None)
    );
    e.owned_mac(LSID, Some(MacHold::TERMINAL));
    let c = history(&mut e);
    assert_eq!(
        (c["running"].clone(), c["at_mac"].clone()),
        (json!(true), json!(true))
    );
    assert_eq!(c["mac"], json!({"place": "terminal", "state": "idle"}));
}

#[test]
fn a_process_that_ends_on_its_own_says_why_and_starts_again_for_the_next_instruction() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let mut events = e.subscribe();
    bound_claude(&lab, &mut e, "go");
    let run = e.launches.values().next().unwrap().run;
    e.take_owned_actions();
    e.owned_exited(
        LSID,
        run,
        Some(Text::plain("exit status: 1: not logged in")),
    );
    let evs = drain(&mut events);
    assert_eq!(
        notices(&evs, "session.exited"),
        [
            "Claude Code ended (exit status: 1: not logged in). The next instruction starts it again."
        ]
    );
    assert_eq!(turn_of(&e, LSID), TurnState::Idle);
    assert_eq!(held(&e).as_deref(), Some("released"));
    assert!(e.session(LSID).unwrap().rc);
    // A late report of the same run changes nothing.
    e.owned_exited(LSID, run, None);
    assert!(drain(&mut events).is_empty());
    assert!(lab_send(&mut e, LSID, "again").ok);
    assert_eq!(opened(&mut e).run, run + 1);
}

#[test]
fn a_process_that_doesnt_start_drops_what_was_queued() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let mut events = e.subscribe();
    start_claude(&lab, &mut e, "go");
    let run = opened(&mut e).run;
    e.owned_exited(LSID, run, Some(Text::command_not_found("claude")));
    let evs = drain(&mut events);
    assert!(evs.iter().any(|b| matches!(
        b,
        EventBody::PromptState {
            state: PromptState::Discarded,
            ..
        }
    )));
    assert_eq!(e.session(LSID).unwrap().queue, 0);
    // Nothing queued: it isn't started again on its own.
    assert!(e.take_owned_actions().is_empty());
}

#[test]
fn ending_the_session_lets_the_process_go() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = bound_claude(&lab, &mut e, "go");
    let run = e.launches[&id].run;
    e.take_owned_actions();
    let r = e.command(
        "phone",
        &cmd(CommandOp::SessionEnd {
            s: Some(LSID.into()),
            launch: None,
        }),
    );
    assert!(r.ok, "{r:?}");
    let acts = e.take_owned_actions();
    assert!(acts.contains(&OwnedAction::Close {
        sid: LSID.into(),
        run,
        interrupt: true
    }));
    assert_eq!(e.launches[&id].rec.state, LaunchState::Ended);
    assert!(!e.session(LSID).unwrap().rc);
    // Its exit afterwards changes nothing more.
    e.owned_exited(LSID, run, None);
    assert!(e.take_owned_actions().is_empty());
}

#[test]
fn rc_off_lets_the_process_go() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = bound_claude(&lab, &mut e, "go");
    let run = e.launches[&id].run;
    e.take_owned_actions();
    assert!(
        e.command("phone", &cmd(CommandOp::SessionRcOff { s: LSID.into() }))
            .ok
    );
    assert!(e.take_owned_actions().contains(&OwnedAction::Close {
        sid: LSID.into(),
        run,
        interrupt: true
    }));
    assert_eq!(e.launches[&id].rec.state, LaunchState::Ended);
}

#[test]
fn compact_is_an_instruction_to_the_process() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let mut events = e.subscribe();
    let (_, w) = idle_owned(&lab, &mut e);
    let r = e.command(
        "phone",
        &cmd(CommandOp::SessionCommand {
            s: LSID.into(),
            name: "compact".into(),
            args: Some("keep the plan".into()),
        }),
    );
    assert!(r.ok, "{r:?}");
    let StopPoll::Deliver(d) = e.stop_poll(LSID, w.waiter) else {
        panic!("expected a delivery")
    };
    assert_eq!(d.text, "/compact keep the plan");
    e.confirm_delivery(&d);
    e.owned_compacted(LSID, Some(50000), Some(4000));
    let evs = drain(&mut events);
    assert_eq!(notices(&evs, "command.compacted").len(), 1);
    assert!(evs.iter().any(|b| matches!(
        b,
        EventBody::MessageUser { command: Some(c), .. } if c.name == "compact"
    )));
}

#[test]
fn a_cleared_conversation_ends_the_launch() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = bound_claude(&lab, &mut e, "go");
    e.owned_reset(LSID);
    assert_eq!(e.launches[&id].rec.state, LaunchState::Ended);
}

#[test]
fn after_a_daemon_restart_the_conversation_goes_on_at_the_next_instruction() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let id = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let id = bound_claude(&lab, &mut e, "go");
        write_transcript(&e);
        id
    };
    // The process ended with the daemon, mid-turn.
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    e.set_launch_locations(lab.locations());
    let mut events = e.subscribe();
    // Its process, as stored, is ended if it outlived the daemon: until then the
    // conversation isn't free.
    assert_eq!(
        e.take_owned_actions(),
        vec![OwnedAction::Leftover {
            launch: id.clone(),
            pid: 4242,
            start: "1700000000.000001".into(),
        }]
    );
    assert!(e.take_launch_actions().is_empty());
    assert_eq!(e.launches[&id].rec.state, LaunchState::Bound);
    assert_eq!(held(&e).as_deref(), Some("releasing"));
    assert_eq!(e.session(LSID).unwrap().launch.unwrap().attach_hint, None);
    assert_eq!(e.owned_watch_list()[0].pid, Some(4242));
    let s = e.session(LSID).unwrap();
    assert!(s.rc && s.synced);
    assert_eq!(s.turn, TurnState::Idle);
    e.owned_leftover_done(&id, 4242, true);
    assert_eq!(e.launches[&id].rec.exec_pid, None);
    // Not shown free before the watcher has looked for it.
    assert_eq!(held(&e).as_deref(), Some("releasing"));
    assert_eq!(e.session(LSID).unwrap().launch.unwrap().attach_hint, None);
    e.owned_scanned(LSID);
    assert_eq!(held(&e).as_deref(), Some("released"));
    assert!(
        e.session(LSID)
            .unwrap()
            .launch
            .unwrap()
            .attach_hint
            .is_some()
    );
    let r = lab_send(&mut e, LSID, "go on");
    assert!(r.ok, "{r:?}");
    let spawn = opened(&mut e);
    assert!(spawn.resume);
    let _ = drain(&mut events);
}

#[test]
fn a_session_ended_during_a_turn_is_over_once_its_leftover_is_dealt_with() {
    // The process is ended, can't be ended, or can't be told apart from another.
    for gone in [Some(true), Some(false), None] {
        let lab = Lab::new();
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("denrei.db");
        let id = {
            let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
            e.set_launch_locations(lab.locations());
            let id = bound_claude(&lab, &mut e, "go");
            let end = CommandOp::SessionEnd {
                s: Some(LSID.into()),
                launch: None,
            };
            assert!(e.command("phone", &cmd(end)).ok);
            if gone.is_none() {
                e.launches.get_mut(&id).unwrap().rec.exec_start = None;
                e.launch_changed(&id);
            }
            e.commit();
            id
        };
        // The daemon went before the process had: nothing tells of the turn's end.
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        e.end_attached_sessions();
        let close =
            |e: &mut Engine| e.command("phone", &cmd(CommandOp::SessionClose { s: LSID.into() }));
        let mut events = e.subscribe();
        if let Some(gone) = gone {
            // Its stop is under way until the process is dealt with.
            assert_eq!(e.session(LSID).unwrap().turn, TurnState::Stopping);
            assert_eq!(close(&mut e).code.as_deref(), Some("busy"));
            e.owned_leftover_done(&id, 4242, gone);
            assert!(drain(&mut events).iter().any(|b| matches!(
                b,
                EventBody::TurnUpdated {
                    state: TurnState::Idle,
                    ..
                }
            )));
        }
        let s = e.session(LSID).unwrap();
        assert!(!s.rc && s.synced);
        assert_eq!(s.turn, TurnState::Idle);
        let r = close(&mut e);
        assert!(r.ok, "{gone:?}: {r:?}");
        assert_eq!(e.session(LSID).unwrap().status, SessionStatus::Closed);
    }
}

#[test]
fn an_instruction_before_a_leftover_is_gone_starts_after_it() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let id = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let id = bound_claude(&lab, &mut e, "go");
        write_transcript(&e);
        id
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    e.set_launch_locations(lab.locations());
    let actions = e.take_owned_actions();
    assert!(matches!(actions[..], [OwnedAction::Leftover { .. }]));
    // Queued: nothing starts until the leftover is dealt with.
    assert!(lab_send(&mut e, LSID, "go on").ok);
    assert!(e.take_owned_actions().is_empty());
    assert_eq!(held(&e).as_deref(), Some("releasing"));
    // Gone: the instruction starts the process.
    e.owned_leftover_done(&id, 4242, true);
    let spawn = opened(&mut e);
    assert_eq!(held(&e).as_deref(), Some("daemon"));
    assert_eq!(e.launches[&id].run, spawn.run);
}

#[test]
fn a_leftover_that_cant_be_ended_holds_the_conversation_and_offers_nothing() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let id = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        bound_claude(&lab, &mut e, "go")
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    e.set_launch_locations(lab.locations());
    let mut events = e.subscribe();
    e.owned_leftover_done(&id, 4242, false);
    assert_eq!(held(&e).as_deref(), Some("leftover"));
    // Nothing offers it: no command for the Mac, no start, no resume.
    assert_eq!(e.session(LSID).unwrap().launch.unwrap().attach_hint, None);
    assert!(e.owned_watch_list().is_empty());
    // Still known by its pid and start time.
    assert_eq!(e.launches[&id].rec.exec_pid, Some(4242));
    let r = lab_send(&mut e, LSID, "go on");
    assert!(!r.ok);
    assert_eq!(
        r.detail.as_ref().and_then(|d| d["code"].as_str()),
        Some("leftover_running")
    );
    assert!(
        e.take_owned_actions()
            .iter()
            .all(|a| !matches!(a, OwnedAction::Open(_)))
    );
    let r = release(&mut e, false);
    assert!(r.ok);
    assert_eq!(r.data.as_ref().unwrap()["held"], "leftover");
    assert!(r.data.as_ref().unwrap().get("attach_hint").is_none());
    // The driver looks again, and finds it gone.
    assert_eq!(
        e.owned_stuck(),
        vec![(id.clone(), 4242, "1700000000.000001".to_owned())]
    );
    e.owned_leftover_done(&id, 4242, true);
    e.owned_scanned(LSID);
    assert_eq!(held(&e).as_deref(), Some("released"));
    assert_eq!(e.launches[&id].rec.exec_pid, None);
    let _ = drain(&mut events);
}

#[test]
fn the_command_for_the_mac_is_given_only_while_the_conversation_is_released() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, _w) = idle_owned(&lab, &mut e);
    let run = e.launches[&id].run;
    assert!(release(&mut e, false).ok);
    e.owned_exited(LSID, run, None);
    assert!(
        e.session(LSID)
            .unwrap()
            .launch
            .unwrap()
            .attach_hint
            .is_some()
    );
    // Opened at the Mac: following the command again would fork it.
    e.owned_mac(LSID, Some(MacHold::TERMINAL));
    assert_eq!(held(&e).as_deref(), Some("mac"));
    assert_eq!(e.session(LSID).unwrap().launch.unwrap().attach_hint, None);
    let r = release(&mut e, false);
    assert!(r.ok);
    assert_eq!(r.data.as_ref().unwrap()["held"], "mac");
    assert!(r.data.as_ref().unwrap().get("attach_hint").is_none());
}

#[test]
fn a_process_not_known_by_its_start_isnt_ended_after_a_restart() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let id = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let id = bound_claude(&lab, &mut e, "go");
        e.launches.get_mut(&id).unwrap().rec.exec_start = None;
        e.launch_changed(&id);
        e.commit();
        id
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    e.set_launch_locations(lab.locations());
    assert!(e.take_owned_actions().is_empty());
    assert_eq!(e.launches[&id].rec.exec_pid, None);
    // Not shown free before the watcher has looked for it.
    assert_eq!(held(&e).as_deref(), Some("releasing"));
    assert_eq!(e.session(LSID).unwrap().launch.unwrap().attach_hint, None);
    e.owned_scanned(LSID);
    assert_eq!(held(&e).as_deref(), Some("released"));
}

#[test]
fn an_end_lets_go_of_the_conversation_only_once_its_process_is_gone() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = bound_claude(&lab, &mut e, "go");
    let run = e.launches[&id].run;
    let r = e.command(
        "phone",
        &cmd(CommandOp::SessionEnd {
            s: Some(LSID.into()),
            launch: None,
        }),
    );
    assert!(r.ok, "{r:?}");
    assert_eq!(e.launches[&id].rec.state, LaunchState::Ended);
    assert_eq!(e.launches[&id].held, Held::Releasing);
    assert!(e.launches[&id].rec.exec_pid.is_some());
    // Not free: no command for the Mac, and no resume from a device.
    assert_eq!(e.launches[&id].held.as_str(), "releasing");
    assert_eq!(e.session(LSID).unwrap().launch.unwrap().attach_hint, None);
    assert!(e.conversation_held(Agent::Claude, UUID, None));
    e.owned_exited(LSID, run, None);
    assert_eq!(e.launches[&id].held, Held::Released);
    assert!(
        e.session(LSID)
            .unwrap()
            .launch
            .unwrap()
            .attach_hint
            .is_some()
    );
    assert!(!e.conversation_held(Agent::Claude, UUID, None));
}

#[test]
fn an_ended_launchs_process_left_by_a_crash_is_ended_after_the_restart() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let id = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let id = bound_claude(&lab, &mut e, "go");
        let r = e.command(
            "phone",
            &cmd(CommandOp::SessionEnd {
                s: Some(LSID.into()),
                launch: None,
            }),
        );
        assert!(r.ok, "{r:?}");
        e.commit();
        id
    };
    // Killed before the process ended: it may still run.
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    e.set_launch_locations(lab.locations());
    assert_eq!(e.launches[&id].rec.state, LaunchState::Ended);
    assert_eq!(
        e.take_owned_actions(),
        vec![OwnedAction::Leftover {
            launch: id.clone(),
            pid: 4242,
            start: "1700000000.000001".into(),
        }]
    );
    assert!(e.conversation_held(Agent::Claude, UUID, None));
    e.owned_leftover_done(&id, 4242, true);
    assert!(!e.conversation_held(Agent::Claude, UUID, None));
    assert_eq!(e.launches[&id].held, Held::Released);
}

#[test]
fn a_turn_cut_by_a_daemon_restart_is_reported_as_interrupted() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        bound_claude(&lab, &mut e, "go");
        assert_eq!(turn_of(&e, LSID), TurnState::Running);
        // The driver lets the process go as the daemon stops: nothing failed, and the
        // turn is left for the next start to report.
        let mut events = e.subscribe();
        let run = e.launches.values().next().unwrap().run;
        e.owned_exited(LSID, run, None);
        assert!(notices(&drain(&mut events), "session.exited").is_empty());
        assert_eq!(turn_of(&e, LSID), TurnState::Running);
        e.commit();
    }
    let e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    assert_eq!(turn_of(&e, LSID), TurnState::Idle);
    let welcome = e.events_page(LSID, 0);
    assert!(welcome.iter().any(|ev| matches!(
        &ev.body,
        EventBody::Notice { code, .. } if code == "turn.stopped"
    )));
}

#[test]
fn a_background_launch_from_before_is_ended_and_left_running() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let id = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let id = bound_claude(&lab, &mut e, "go");
        // As a launch from before the daemon ran Claude Code itself was stored.
        let l = e.launches.get_mut(&id).unwrap();
        l.rec.owned = false;
        let rec = l.rec.clone();
        e.ops.push(StoreOp::Launch(Box::new(rec)));
        e.commit();
        id
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    // Nothing is stopped: its process, if any, is left as it is.
    assert!(e.take_launch_actions().is_empty());
    assert!(e.take_owned_actions().is_empty());
    assert_eq!(e.launches[&id].rec.state, LaunchState::Ended);
    assert!(!e.session(LSID).unwrap().rc);
}

/// A device-started turn of the process asks to run `command`.
fn owned_permission(e: &mut Engine, command: &str) -> PermWait {
    let tool_input = json!({"command": command});
    claude_hook(
        e,
        UUID,
        "PreToolUse",
        json!({"tool_name": "Bash", "tool_input": tool_input, "tool_use_id": "t1"}),
    );
    match claude_hook(
        e,
        UUID,
        "PermissionRequest",
        json!({"tool_name": "Bash", "tool_input": tool_input, "tool_use_id": "t1"}),
    ) {
        HookReply::PermWait(p) => p,
        _ => panic!("expected an approval wait"),
    }
}

fn resolutions(evs: &[EventBody]) -> Vec<ApprovalResolution> {
    evs.iter()
        .filter_map(|b| match b {
            EventBody::ApprovalResolved { decision, .. } => Some(*decision),
            _ => None,
        })
        .collect()
}

#[test]
fn an_approval_with_no_terminal_to_go_to_is_denied() {
    // Its wait runs out: closed, and the driver denies it; the turn goes on.
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    bound_claude(&lab, &mut e, "go");
    let mut events = e.subscribe();
    let mut p = owned_permission(&mut e, "rm -rf build");
    assert_eq!(turn_of(&e, LSID), TurnState::AwaitingApproval);
    e.approval_wait_ended(LSID, p.key);
    assert_eq!(
        resolutions(&drain(&mut events)),
        [ApprovalResolution::Expired]
    );
    assert!(p.rx.try_recv().is_err());
    assert!(e.sessions[LSID].approvals.is_empty());
    assert_eq!(turn_of(&e, LSID), TurnState::Running);
    // An answer that comes after: the request is closed.
    let r = e.command(
        "phone",
        &cmd(CommandOp::ApprovalDecide {
            s: LSID.into(),
            n: 1,
            decision: Decision::Allow,
            reason: None,
            digest: None,
        }),
    );
    assert_eq!(r.code.as_deref(), Some("closed"));

    // Rc off: closed with it, not handed to a terminal.
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    bound_claude(&lab, &mut e, "go");
    let mut events = e.subscribe();
    let mut p = owned_permission(&mut e, "rm -rf build");
    assert!(
        e.command("phone", &cmd(CommandOp::SessionRcOff { s: LSID.into() }))
            .ok
    );
    assert_eq!(
        resolutions(&drain(&mut events)),
        [ApprovalResolution::Expired]
    );
    assert!(p.rx.try_recv().is_err());
}

#[test]
fn a_process_that_ends_while_it_was_to_be_let_go_leaves_nothing_behind() {
    // A release after the turn: the next instruction starts the process again.
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    bound_claude(&lab, &mut e, "go");
    write_transcript(&e);
    let run = e.launches.values().next().unwrap().run;
    assert!(release(&mut e, false).ok);
    e.owned_exited(LSID, run, Some(Text::plain("it exited")));
    assert_eq!(held(&e).as_deref(), Some("released"));
    assert!(lab_send(&mut e, LSID, "again").ok);
    assert_eq!(opened(&mut e).run, run + 1);

    // Opened at the Mac during the turn: the Mac's, until closed there.
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    bound_claude(&lab, &mut e, "go");
    write_transcript(&e);
    let run = e.launches.values().next().unwrap().run;
    e.owned_mac(LSID, Some(MacHold::TERMINAL));
    e.owned_exited(LSID, run, Some(Text::plain("it exited")));
    assert_eq!(held(&e).as_deref(), Some("mac"));
    assert!(lab_send(&mut e, LSID, "again").ok);
    assert!(e.take_owned_actions().is_empty());
    e.owned_mac(LSID, None);
    assert_eq!(opened(&mut e).run, run + 1);
}

#[test]
fn a_process_let_go_of_reports_nothing_into_the_next_run() {
    // Released with an interrupt, then an instruction: the next run waits for this one.
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    bound_claude(&lab, &mut e, "go");
    write_transcript(&e);
    let run = e.launches.values().next().unwrap().run;
    assert!(release(&mut e, true).ok);
    assert!(lab_send(&mut e, LSID, "next").ok);
    assert_eq!(opened(&mut e).run, run + 1);
    // The old process's late result: no wait in it, and the instruction stays queued.
    let reply = claude_hook(
        &mut e,
        UUID,
        "Stop",
        json!({"last_assistant_message": "done", "denrei_run": run}),
    );
    assert!(matches!(reply, HookReply::Done(None)));
    assert!(e.sessions[LSID].waiter.is_none());
    assert_eq!(e.session(LSID).unwrap().queue, 1);
    // It exits; the next run takes the instruction.
    e.owned_exited(LSID, run, None);
    assert_eq!(turn_of(&e, LSID), TurnState::Idle);
    let HookReply::Deliver(d) = started(&mut e, LSID, run + 1) else {
        panic!("expected the instruction")
    };
    assert_eq!(d.text, "next");
}

#[test]
fn a_process_let_go_of_that_exits_mid_turn_ends_the_turn() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    bound_claude(&lab, &mut e, "go");
    write_transcript(&e);
    let run = e.launches.values().next().unwrap().run;
    assert!(release(&mut e, true).ok);
    assert!(lab_send(&mut e, LSID, "next").ok);
    assert_ne!(turn_of(&e, LSID), TurnState::Idle);
    // Killed before its result.
    e.owned_exited(LSID, run, None);
    assert_eq!(turn_of(&e, LSID), TurnState::Idle);
    assert_eq!(e.session(LSID).unwrap().queue, 1);
}

#[test]
fn every_process_starts_in_a_named_mode_the_daemon_allows() {
    // No mode chosen: Claude Code's default, named.
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    start_claude(&lab, &mut e, "go");
    let spawn = opened(&mut e);
    assert!(
        crate::owned::claude_args(&spawn)
            .windows(2)
            .any(|w| w == ["--permission-mode", "default"])
    );
    assert!(!spawn.allow_unsafe);
    // A stored mode no longer allowed (`allow_unsafe_modes` turned off since): nothing
    // starts, and the instruction is dropped with why.
    let run = spawn.run;
    e.owned_idle(LSID, run);
    let _ = started(&mut e, LSID, run);
    e.owned_exited(LSID, run, Some(Text::plain("it exited")));
    let lid = e.launches.keys().next().unwrap().clone();
    e.launches.get_mut(&lid).unwrap().rec.settings.mode = Some("bypassPermissions".into());
    let mut events = e.subscribe();
    assert!(lab_send(&mut e, LSID, "go on").ok);
    assert!(e.take_owned_actions().is_empty());
    assert_eq!(e.session(LSID).unwrap().queue, 0);
    assert!(drain(&mut events).iter().any(|b| matches!(b,
        EventBody::PromptState { reason: Some(r), .. } if r.starts_with("this session's permission mode"))));
}

#[test]
fn process_numbers_are_never_reused_across_launches() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = bound_claude(&lab, &mut e, "go");
    let first = e.launches[&id].run;
    assert!(
        e.command(
            "phone",
            &cmd(CommandOp::SessionEnd {
                s: Some(LSID.into()),
                launch: None,
            }),
        )
        .ok
    );
    e.take_owned_actions();
    // Another launch, of another conversation: its process has a number of its own, so a
    // late report of the first one can't be taken for it.
    crate::engine::owned::NEXT_CONVERSATION
        .with(|n| *n.borrow_mut() = Some("5d0a4c1e-3f0e-4c55-9a51-0d6f3f0c2b7a".into()));
    lab.start(&mut e, Agent::Claude, &lab.repo, "again");
    let second = opened(&mut e).run;
    assert!(second > first, "{second} after {first}");
}

#[test]
fn an_instruction_while_the_process_ends_starts_it_again_after() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (_, _w) = idle_owned(&lab, &mut e);
    let run = e.launches.values().next().unwrap().run;
    e.take_owned_actions();
    assert!(release(&mut e, false).ok);
    assert_eq!(held(&e).as_deref(), Some("releasing"));
    // Sent from the phone before it is gone: the phone has it again.
    assert!(lab_send(&mut e, LSID, "one more").ok);
    let spawn = opened(&mut e);
    assert!(spawn.run > run && spawn.resume);
    assert_eq!(held(&e).as_deref(), Some("daemon"));
    // The old process's end changes nothing of the new one's.
    e.owned_exited(LSID, run, None);
    assert_eq!(held(&e).as_deref(), Some("daemon"));
    let HookReply::Deliver(d) = started(&mut e, LSID, spawn.run) else {
        panic!("expected the instruction")
    };
    assert_eq!(d.text, "one more");
}

#[test]
fn a_conversation_found_open_right_before_a_start_is_the_macs() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (_, _w) = idle_owned(&lab, &mut e);
    let run = e.launches.values().next().unwrap().run;
    e.owned_idle(LSID, run);
    e.owned_exited(LSID, run, None);
    e.take_owned_actions();
    assert!(lab_send(&mut e, LSID, "go on").ok);
    let spawn = opened(&mut e);
    e.owned_open_elsewhere(LSID, spawn.run, MacHold::TERMINAL);
    assert_eq!(held(&e).as_deref(), Some("mac"));
    // What was sent waits for the Mac, with what is sent after it.
    assert_eq!(e.session(LSID).unwrap().queue, 1);
    assert!(lab_send(&mut e, LSID, "again").ok);
    assert_eq!(e.session(LSID).unwrap().queue, 2);
    e.take_owned_actions();
    e.owned_mac(LSID, None);
    let spawn = opened(&mut e);
    let HookReply::Deliver(d) = started(&mut e, LSID, spawn.run) else {
        panic!("expected the instruction")
    };
    assert_eq!(d.text, "go on");
}

#[test]
fn a_start_found_open_at_the_mac_after_its_release_is_the_macs() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (_, _w) = idle_owned(&lab, &mut e);
    let run = e.launches.values().next().unwrap().run;
    e.owned_idle(LSID, run);
    e.owned_exited(LSID, run, None);
    e.take_owned_actions();
    // An instruction asks for a process, and a release lets it go before it started.
    assert!(lab_send(&mut e, LSID, "go on").ok);
    let spawn = opened(&mut e);
    assert!(release(&mut e, false).ok);
    assert_eq!(held(&e).as_deref(), Some("releasing"));
    // The check right before it starts finds the Mac has it.
    e.owned_open_elsewhere(LSID, spawn.run, MacHold::TERMINAL);
    assert_eq!(held(&e).as_deref(), Some("mac"));
}

#[test]
fn the_turn_of_a_process_being_let_go_of_doesnt_hold_the_next() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = bound_claude(&lab, &mut e, "a long one");
    let old = e.launches[&id].run;
    e.take_owned_actions();
    // Let go of with an interrupt: its turn stops, and the process is ending.
    assert!(release(&mut e, true).ok);
    assert_eq!(held(&e).as_deref(), Some("releasing"));
    // An instruction for the next process, then a release without an interrupt: the old
    // turn isn't the next process's, so nothing waits for it to end.
    assert!(lab_send(&mut e, LSID, "go on").ok);
    let next = opened(&mut e).run;
    let r = release(&mut e, false);
    assert_eq!(
        r.detail.as_ref().and_then(|d| d["code"].as_str()),
        Some("releasing")
    );
    let acts = e.take_owned_actions();
    assert!(acts.contains(&OwnedAction::Close {
        sid: LSID.into(),
        run: next,
        interrupt: false
    }));
    e.owned_exited(LSID, old, None);
    e.owned_exited(LSID, next, None);
    assert_eq!(held(&e).as_deref(), Some("released"));
    assert!(!e.launches[&id].release_after_turn);
}

#[test]
fn an_ended_launchs_late_exit_leaves_the_session_opened_again_alone() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = bound_claude(&lab, &mut e, "go");
    let run = e.launches[&id].run;
    e.take_owned_actions();
    assert!(
        e.command(
            "phone",
            &cmd(CommandOp::SessionEnd {
                s: Some(LSID.into()),
                launch: None,
            }),
        )
        .ok
    );
    // Before the process exits, a launch of the conversation opens the session again, and a
    // turn of it runs.
    bound_claude(&lab, &mut e, "again");
    assert!(e.session(LSID).unwrap().rc);
    e.owned_exited(LSID, run, None);
    assert_eq!(turn_of(&e, LSID), TurnState::Running);
    assert!(e.session(LSID).unwrap().rc);
}

#[test]
fn a_conversation_let_go_of_tells_devices_nothing() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (_, _w) = idle_owned(&lab, &mut e);
    let run = e.launches.values().next().unwrap().run;
    e.take_owned_actions();
    assert!(release(&mut e, false).ok);
    assert!(lab_send(&mut e, LSID, "one more").ok);
    let next = opened(&mut e).run;
    e.owned_exited(LSID, run, None);
    let HookReply::Deliver(d) = started(&mut e, LSID, next) else {
        panic!("expected the instruction")
    };
    assert!(e.confirm_delivery(&d));
    e.owned_init(LSID, next, None, Some("default"));
    let HookReply::StopWait(_w) = turn_ends(&mut e) else {
        panic!("expected a wait")
    };
    // Let go of later when idle, a release asked for before it or not: the session goes
    // on as before for devices.
    let mut events = e.subscribe();
    e.owned_idle(LSID, next);
    e.owned_exited(LSID, next, None);
    assert_eq!(held(&e).as_deref(), Some("released"));
    assert!(notices(&drain(&mut events), "session.released").is_empty());
}

#[test]
fn a_stop_between_an_offer_and_its_claim_leaves_the_process_waiting() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, w) = idle_owned(&lab, &mut e);
    let run = e.launches[&id].run;
    assert!(lab_send(&mut e, LSID, "one").ok);
    let StopPoll::Deliver(d) = e.stop_poll(LSID, w.waiter) else {
        panic!("expected the instruction")
    };
    // The stop comes between the driver's offer and its claim: the claim fails, and the
    // waiter with it.
    let stop = CommandOp::TurnStop {
        s: LSID.into(),
        generation: None,
    };
    assert!(e.command("phone", &cmd(stop)).ok);
    assert!(!e.confirm_delivery(&d));
    assert!(e.sessions[LSID].waiter.is_none());
    // The driver waits again, so the next instruction is delivered.
    let HookReply::StopWait(w) = e.owned_rewait(LSID, run) else {
        panic!("expected a wait")
    };
    assert!(lab_send(&mut e, LSID, "two").ok);
    let StopPoll::Deliver(d) = e.stop_poll(LSID, w.waiter) else {
        panic!("expected the instruction")
    };
    assert_eq!(d.text, "two");
    assert!(e.confirm_delivery(&d));
    // Not for a process that isn't the current one.
    assert!(matches!(
        e.owned_rewait(LSID, run + 1),
        HookReply::Done(None)
    ));
}

#[test]
fn a_release_or_the_mac_while_an_offer_stood_lets_the_process_go_when_the_claim_fails() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, w) = idle_owned(&lab, &mut e);
    let run = e.launches[&id].run;
    assert!(lab_send(&mut e, LSID, "one").ok);
    let StopPoll::Deliver(d) = e.stop_poll(LSID, w.waiter) else {
        panic!("expected the instruction")
    };
    e.take_owned_actions();
    // Being given an instruction: the release waits for its turn.
    assert!(release(&mut e, false).ok);
    assert!(e.launches[&id].release_after_turn);
    let stop = CommandOp::TurnStop {
        s: LSID.into(),
        generation: None,
    };
    assert!(e.command("phone", &cmd(stop)).ok);
    assert!(!e.confirm_delivery(&d));
    // No turn comes: it goes now.
    assert!(matches!(e.owned_rewait(LSID, run), HookReply::Done(None)));
    assert_eq!(held(&e).as_deref(), Some("releasing"));
    assert!(e.take_owned_actions().contains(&OwnedAction::Close {
        sid: LSID.into(),
        run,
        interrupt: false
    }));
}

#[test]
fn an_instruction_is_known_in_the_transcript_by_the_text_the_agent_got() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let tmp = tempfile::tempdir().unwrap();
    e.set_attachments_dir(crate::attach::ensure_dir(&tmp.path().join("attachments")).unwrap());
    let (_, w) = idle_owned(&lab, &mut e);
    let image =
        super::attachments::upload(&mut e, "dev1", &crate::attach::tests::png(64, 48, false))
            .expect("uploaded");
    let send = CommandOp::PromptSend {
        s: LSID.into(),
        text: "look".into(),
        attachments: vec![image],
        epoch: None,
        after_seq: None,
        command: None,
    };
    assert!(e.device_command("phone", "dev1", &cmd(send)).ok);
    let StopPoll::Deliver(d) = e.stop_poll(LSID, w.waiter) else {
        panic!("expected the instruction")
    };
    assert!(
        d.text.starts_with("look") && d.text.len() > "look".len(),
        "{}",
        d.text
    );
    e.sessions
        .get_mut(LSID)
        .unwrap()
        .rec
        .transcript_echoes
        .clear();
    assert!(e.confirm_delivery(&d));
    // The agent writes what it was given, the images' block included.
    assert_eq!(
        e.sessions[LSID].rec.transcript_echoes,
        [crate::transcript::prompt_key(&d.text)]
    );
}

#[test]
fn an_offer_isnt_claimed_once_the_conversation_is_opened_at_the_mac() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, w) = idle_owned(&lab, &mut e);
    let run = e.launches[&id].run;
    e.launches.get_mut(&id).unwrap().pid = Some(4242);
    assert!(lab_send(&mut e, LSID, "one").ok);
    let StopPoll::Deliver(d) = e.stop_poll(LSID, w.waiter) else {
        panic!("expected the instruction")
    };
    e.take_owned_actions();
    // The offer counts as busy: the watcher keeps the process for the turn it would start.
    e.owned_mac(LSID, Some(MacHold::TERMINAL));
    assert!(e.launches[&id].mac_open);
    terminal_record(&lab);
    // The claim fails, and the instruction stays queued; the driver, waiting again, lets the
    // process go to the Mac.
    assert!(!e.confirm_delivery(&d));
    assert_eq!(e.session(LSID).unwrap().queue, 1);
    assert_eq!(e.sessions[LSID].rec.turn, TurnState::Idle);
    assert!(matches!(e.owned_rewait(LSID, run), HookReply::Done(None)));
    assert_eq!(e.launches[&id].releasing_to, Held::Mac);
    assert!(e.take_owned_actions().contains(&OwnedAction::Close {
        sid: LSID.into(),
        run,
        interrupt: false
    }));
    e.owned_exited(LSID, run, None);
    assert_eq!(e.launches[&id].held, Held::Mac);
    assert_eq!(e.session(LSID).unwrap().queue, 1);
}

#[test]
fn an_ended_launchs_start_found_open_at_the_mac_leaves_it_the_macs() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = start_claude(&lab, &mut e, "go");
    let run = opened(&mut e).run;
    let end = CommandOp::SessionEnd {
        s: Some(LSID.into()),
        launch: None,
    };
    assert!(e.command("phone", &cmd(end)).ok);
    assert_eq!(e.launches[&id].held, Held::Releasing);
    e.owned_open_elsewhere(LSID, run, MacHold::TERMINAL);
    assert_eq!(e.launches[&id].held, Held::Mac);
}

#[test]
fn a_bound_launch_waits_for_a_leftover_of_an_ended_launch_of_its_conversation() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let (bound, ended) = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let bound = bound_claude(&lab, &mut e, "go");
        // An ended launch of the same conversation whose process may still run, and a
        // bound one whose process the daemon knows nothing of.
        let mut rec = e.launches[&bound].rec.clone();
        rec.id = "ended-launch".into();
        rec.command_id = "c-ended".into();
        rec.state = LaunchState::Ended;
        rec.exec_pid = Some(4343);
        rec.exec_start = Some("1700000000.000002".into());
        e.ops.push(StoreOp::Launch(Box::new(rec)));
        let l = e.launches.get_mut(&bound).unwrap();
        l.rec.exec_pid = None;
        l.rec.exec_start = None;
        e.launch_changed(&bound);
        e.commit();
        (bound, "ended-launch".to_owned())
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    e.set_launch_locations(lab.locations());
    let mut events = e.subscribe();
    assert_eq!(e.launches[&ended].held, Held::Releasing);
    assert_eq!(e.launches[&bound].held, Held::Releasing);
    assert_eq!(e.session(LSID).unwrap().launch.unwrap().attach_hint, None);
    // A release asked for meanwhile: free once the leftover is gone.
    let r = release(&mut e, false);
    assert!(r.ok, "{r:?}");
    assert_eq!(
        r.detail.as_ref().and_then(|d| d["code"].as_str()),
        Some("releasing")
    );
    e.owned_leftover_done(&ended, 4343, true);
    assert_eq!(e.launches[&bound].held, Held::Released);
    assert_eq!(e.launches[&ended].held, Held::Released);
    e.owned_scanned(LSID);
    assert!(
        e.session(LSID)
            .unwrap()
            .launch
            .unwrap()
            .attach_hint
            .is_some()
    );
    assert!(notices(&drain(&mut events), "session.released").is_empty());
}

#[test]
fn a_refusal_of_a_setting_never_undoes_a_later_change_of_it() {
    use crate::owned::Setting;
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, _w) = idle_owned(&lab, &mut e);
    let run = e.launches[&id].run;
    let set = |e: &mut Engine, model: &str| {
        let r = e.command(
            "phone",
            &cmd(CommandOp::LaunchSettings {
                s: LSID.into(),
                model: Some(model.into()),
                effort: None,
                mode: None,
                keep: vec![],
            }),
        );
        assert!(r.ok, "{r:?}");
    };
    let model = |e: &Engine| e.session(LSID).unwrap().launch.unwrap().settings.model;
    set(&mut e, "a");
    set(&mut e, "b");
    // The refusal of `a` comes before the driver has `b`: `b` stands.
    e.owned_settings_failed(LSID, run, Setting::Model, 1, Some(None), Text::plain("no"));
    assert_eq!(model(&e).as_deref(), Some("b"));
    e.owned_settings_taken(LSID, run, Setting::Model, 2, Some("b".into()));
    assert_eq!(model(&e).as_deref(), Some("b"));
    // `c` refused while `d`... none later: it goes back to what the process runs with,
    // and an earlier change it took after is kept.
    set(&mut e, "c");
    set(&mut e, "d");
    e.owned_settings_failed(LSID, run, Setting::Model, 4, None, Text::plain("no"));
    assert_eq!(model(&e).as_deref(), Some("d"));
    e.owned_settings_taken(LSID, run, Setting::Model, 3, Some("c".into()));
    assert_eq!(model(&e).as_deref(), Some("c"));
    // Stored as such.
    assert_eq!(e.launches[&id].rec.settings.model.as_deref(), Some("c"));
}

#[test]
fn an_instruction_is_delivered_once_written_even_after_its_turn_reported_first() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (_, w) = idle_owned(&lab, &mut e);
    let mut events = e.subscribe();
    assert!(lab_send(&mut e, LSID, "one").ok);
    let StopPoll::Deliver(d) = e.stop_poll(LSID, w.waiter) else {
        panic!("expected the instruction")
    };
    assert!(e.confirm_delivery(&d));
    // The turn's first tool call is handled before the writer's word.
    claude_hook(
        &mut e,
        UUID,
        "PreToolUse",
        json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_use_id": "t1"}),
    );
    e.owned_written(LSID, &d.command_id);
    let states: Vec<PromptState> = drain(&mut events)
        .into_iter()
        .filter_map(|b| match b {
            EventBody::PromptState {
                command_id, state, ..
            } if command_id == d.command_id => Some(state),
            _ => None,
        })
        .collect();
    assert_eq!(states.last(), Some(&PromptState::Delivered), "{states:?}");
    // Once only.
    e.owned_written(LSID, &d.command_id);
    assert!(
        drain(&mut events)
            .iter()
            .all(|b| !matches!(b, EventBody::PromptState { .. }))
    );
}

#[test]
fn each_instruction_waits_for_its_own_write_even_once_the_next_is_taken() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (_, w) = idle_owned(&lab, &mut e);
    let mut events = e.subscribe();
    assert!(lab_send(&mut e, LSID, "one").ok);
    let StopPoll::Deliver(a) = e.stop_poll(LSID, w.waiter) else {
        panic!("expected the first instruction")
    };
    assert!(e.confirm_delivery(&a));
    assert!(lab_send(&mut e, LSID, "two").ok);
    // The first turn ends, and the next instruction is taken, before the first write is
    // answered.
    let b = match turn_ends(&mut e) {
        HookReply::StopWait(w) => {
            let StopPoll::Deliver(b) = e.stop_poll(LSID, w.waiter) else {
                panic!("expected the second instruction")
            };
            b
        }
        HookReply::Deliver(b) => b,
        _ => panic!("expected the second instruction"),
    };
    assert!(e.confirm_delivery(&b));
    e.owned_written(LSID, &a.command_id);
    e.owned_written(LSID, &b.command_id);
    let delivered: Vec<String> = drain(&mut events)
        .into_iter()
        .filter_map(|ev| match ev {
            EventBody::PromptState {
                command_id,
                state: PromptState::Delivered,
                ..
            } => Some(command_id),
            _ => None,
        })
        .collect();
    assert_eq!(delivered, vec![a.command_id.clone(), b.command_id.clone()]);
}

#[test]
fn an_end_keeps_a_conversation_open_at_the_mac_the_macs() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, _w) = idle_owned(&lab, &mut e);
    let run = e.launches[&id].run;
    assert!(release(&mut e, false).ok);
    e.owned_exited(LSID, run, None);
    e.owned_mac(LSID, Some(MacHold::TERMINAL));
    assert_eq!(held(&e).as_deref(), Some("mac"));
    let r = e.command(
        "phone",
        &cmd(CommandOp::SessionEnd {
            s: Some(LSID.into()),
            launch: None,
        }),
    );
    assert!(r.ok, "{r:?}");
    assert_eq!(e.launches[&id].rec.state, LaunchState::Ended);
    // Still the Mac's: no command, and the watcher still follows it.
    assert_eq!(held(&e).as_deref(), Some("mac"));
    assert_eq!(e.session(LSID).unwrap().launch.unwrap().attach_hint, None);
    assert!(
        e.owned_watch_list()
            .iter()
            .any(|w| w.sid == LSID && w.at_mac)
    );
    // Closed there: free.
    e.owned_mac(LSID, None);
    assert_eq!(held(&e).as_deref(), Some("released"));
    assert!(
        e.session(LSID)
            .unwrap()
            .launch
            .unwrap()
            .attach_hint
            .is_some()
    );
    // And opened there again: the Mac's again.
    e.owned_mac(LSID, Some(MacHold::TERMINAL));
    assert_eq!(held(&e).as_deref(), Some("mac"));
}

#[test]
fn an_end_during_a_turn_opened_at_the_mac_leaves_it_the_macs() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, w) = idle_owned(&lab, &mut e);
    let run = e.launches[&id].run;
    assert!(lab_send(&mut e, LSID, "one").ok);
    let StopPoll::Deliver(d) = e.stop_poll(LSID, w.waiter) else {
        panic!("expected the instruction")
    };
    assert!(e.confirm_delivery(&d));
    // Opened at the Mac during the turn, then ended.
    e.owned_mac(LSID, Some(MacHold::TERMINAL));
    assert!(e.launches[&id].mac_open);
    let r = e.command(
        "phone",
        &cmd(CommandOp::SessionEnd {
            s: Some(LSID.into()),
            launch: None,
        }),
    );
    assert!(r.ok, "{r:?}");
    e.owned_exited(LSID, run, None);
    assert_eq!(held(&e).as_deref(), Some("mac"));
    assert_eq!(e.session(LSID).unwrap().launch.unwrap().attach_hint, None);
}

#[test]
fn an_instruction_waits_for_a_leftover_and_is_dropped_if_it_stays() {
    for gone in [true, false] {
        let lab = Lab::new();
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("denrei.db");
        let id = {
            let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
            e.set_launch_locations(lab.locations());
            bound_claude(&lab, &mut e, "go")
        };
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let _ = e.take_owned_actions();
        assert_eq!(held(&e).as_deref(), Some("releasing"));
        let mut events = e.subscribe();
        // Sent while the leftover is still to be dealt with: queued, nothing started.
        let r = lab_send(&mut e, LSID, "go on");
        assert!(r.ok, "{r:?}");
        assert_eq!(e.launches[&id].run, 0);
        assert!(
            e.take_owned_actions()
                .iter()
                .all(|a| !matches!(a, OwnedAction::Open(_)))
        );
        e.owned_leftover_done(&id, 4242, gone);
        let opened = e
            .take_owned_actions()
            .iter()
            .any(|a| matches!(a, OwnedAction::Open(_)));
        let states: Vec<PromptState> = drain(&mut events)
            .into_iter()
            .filter_map(|b| match b {
                EventBody::PromptState { state, .. } => Some(state),
                _ => None,
            })
            .collect();
        if gone {
            // Gone: the instruction starts the process.
            assert!(opened);
            assert_eq!(held(&e).as_deref(), Some("daemon"));
        } else {
            // Still there: held, and the instruction dropped with why.
            assert!(!opened);
            assert_eq!(held(&e).as_deref(), Some("leftover"));
            assert_eq!(e.launches[&id].run, 0);
            assert!(e.sessions[LSID].queue.is_empty());
            assert_eq!(states.last(), Some(&PromptState::Discarded), "{states:?}");
        }
    }
}

#[test]
fn a_mode_reported_before_a_change_was_answered_doesnt_undo_it() {
    use crate::owned::Setting;
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, _w) = idle_owned(&lab, &mut e);
    let run = e.launches[&id].run;
    let r = e.command(
        "phone",
        &cmd(CommandOp::LaunchSettings {
            s: LSID.into(),
            model: None,
            effort: None,
            mode: Some("acceptEdits".into()),
            keep: vec![],
        }),
    );
    assert!(r.ok, "{r:?}");
    let mode = |e: &Engine| e.launches[&id].rec.settings.mode.clone();
    // A turn's `system/init` from before the change: it doesn't overwrite what was saved.
    e.owned_init(LSID, run, None, Some("default"));
    assert_eq!(mode(&e).as_deref(), Some("acceptEdits"));
    e.owned_settings_taken(LSID, run, Setting::Mode, 1, Some("acceptEdits".into()));
    assert_eq!(mode(&e).as_deref(), Some("acceptEdits"));
    // Answered: what it reports from now on is what it runs with.
    e.owned_mode(LSID, run, "plan");
    assert_eq!(mode(&e).as_deref(), Some("plan"));
}

#[test]
fn what_waits_for_a_leftover_goes_with_a_release_and_waits_for_the_mac() {
    for mac in [false, true] {
        let lab = Lab::new();
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("denrei.db");
        let id = {
            let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
            e.set_launch_locations(lab.locations());
            bound_claude(&lab, &mut e, "go")
        };
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let _ = e.take_owned_actions();
        let mut events = e.subscribe();
        assert!(lab_send(&mut e, LSID, "go on").ok);
        if mac {
            // Opened at the Mac while the leftover is dealt with.
            e.owned_mac(LSID, Some(MacHold::TERMINAL));
        } else {
            // A release drops it.
            assert!(release(&mut e, false).ok);
            assert!(e.sessions[LSID].queue.is_empty());
        }
        e.owned_leftover_done(&id, 4242, true);
        assert!(
            e.take_owned_actions()
                .iter()
                .all(|a| !matches!(a, OwnedAction::Open(_)))
        );
        assert_eq!(e.sessions[LSID].queue.len(), usize::from(mac));
        e.owned_scanned(LSID);
        let evs = drain(&mut events);
        assert!(notices(&evs, "session.released").is_empty());
        if mac {
            assert_eq!(held(&e).as_deref(), Some("mac"));
            // Closed there: what waited is delivered.
            e.owned_mac(LSID, None);
            let spawn = opened(&mut e);
            let HookReply::Deliver(d) = started(&mut e, LSID, spawn.run) else {
                panic!("expected the instruction")
            };
            assert_eq!(d.text, "go on");
        } else {
            assert_eq!(held(&e).as_deref(), Some("released"));
        }
    }
}

#[test]
fn a_read_the_daemons_process_asks_about_fails_closed_once_its_launch_ended() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, _w) = idle_owned(&lab, &mut e);
    let tmp = tempfile::tempdir().unwrap();
    let dir = crate::attach::ensure_dir(&tmp.path().join("attachments")).unwrap();
    e.set_attachments_dir(dir.clone());
    // rc off while the check of the file ran off the lock, and the check ran out of time.
    let r = e.command("phone", &cmd(CommandOp::SessionRcOff { s: LSID.into() }));
    assert!(r.ok, "{r:?}");
    assert_eq!(e.launches[&id].rec.state, LaunchState::Ended);
    let (d, _) = e.read_check_dir().unwrap();
    let mut check = crate::attach::ReadCheck::by_name("/elsewhere/alias.png", None, &d);
    check.late = true;
    e.set_hook_read(Some(check));
    let reply = e.hook(call(
        "PreToolUse",
        json!({"session_id": UUID, "cwd": lab.repo, "tool_name": "Read",
            "tool_input": {"file_path": "/elsewhere/alias.png"}, "tool_use_id": "t1",
            "denrei_run": e.launches[&id].run}),
    ));
    let HookReply::Done(Some(out)) = reply else {
        panic!("expected a denial")
    };
    assert_eq!(out["hookSpecificOutput"]["permissionDecision"], "deny");
}

#[test]
fn a_release_before_the_first_look_after_a_restart_shows_free_after_it() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let id = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let id = bound_claude(&lab, &mut e, "go");
        e.launches.get_mut(&id).unwrap().rec.exec_start = None;
        e.launch_changed(&id);
        e.commit();
        id
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    e.set_launch_locations(lab.locations());
    assert_eq!(e.launches[&id].held, Held::Released);
    let mut events = e.subscribe();
    let r = release(&mut e, false);
    assert!(r.ok, "{r:?}");
    assert_eq!(r.data.as_ref().unwrap()["held"], "releasing");
    assert!(r.data.as_ref().unwrap().get("attach_hint").is_none());
    assert!(notices(&drain(&mut events), "session.released").is_empty());
    // The watcher looked, and nothing else has it open.
    let w = e.owned_watch_list();
    assert!(w.iter().any(|w| w.sid == LSID && w.unscanned));
    e.owned_scanned(LSID);
    assert_eq!(held(&e).as_deref(), Some("released"));
    assert!(
        e.session(LSID)
            .unwrap()
            .launch
            .unwrap()
            .attach_hint
            .is_some()
    );
    assert!(notices(&drain(&mut events), "session.released").is_empty());
}

#[test]
fn an_instruction_of_a_run_let_go_of_is_delivered_after_the_next_run_started() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, w) = idle_owned(&lab, &mut e);
    let first = e.launches[&id].run;
    let mut events = e.subscribe();
    assert!(lab_send(&mut e, LSID, "one").ok);
    let StopPoll::Deliver(a) = e.stop_poll(LSID, w.waiter) else {
        panic!("expected the instruction")
    };
    assert!(e.confirm_delivery(&a));
    // Let go of with an interrupt; the next instruction starts the next run before the
    // first run's write is answered.
    assert!(release(&mut e, true).ok);
    assert!(lab_send(&mut e, LSID, "two").ok);
    assert!(e.launches[&id].run > first);
    e.owned_written(LSID, &a.command_id);
    let delivered: Vec<String> = drain(&mut events)
        .into_iter()
        .filter_map(|ev| match ev {
            EventBody::PromptState {
                command_id,
                state: PromptState::Delivered,
                ..
            } => Some(command_id),
            _ => None,
        })
        .collect();
    assert_eq!(delivered, vec![a.command_id.clone()]);
    // The first run's driver has accounted for its writes once it reports its end.
    e.owned_exited(LSID, first, None);
    assert!(e.launches[&id].unacked.is_empty());
}

/// Writes a session record of Claude Code's for a live process (this test's own) that has
/// `body` in it.
fn mac_record(lab: &Lab, body: &str) {
    let dir = lab.locations().claude.join("sessions");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{}.json", std::process::id())), body).unwrap();
}

#[test]
fn a_release_answered_with_a_command_looks_at_the_mac_first() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, _w) = idle_owned(&lab, &mut e);
    let run = e.launches[&id].run;
    assert!(release(&mut e, false).ok);
    e.owned_exited(LSID, run, None);
    assert_eq!(held(&e).as_deref(), Some("released"));
    // Opened at the Mac since, before the watcher looked: the answer says so, with no command.
    mac_record(
        &lab,
        &json!({"pid": std::process::id(), "sessionId": UUID}).to_string(),
    );
    let r = release(&mut e, false);
    assert!(r.ok);
    assert_eq!(r.data.as_ref().unwrap()["held"], "mac");
    assert!(r.data.as_ref().unwrap().get("attach_hint").is_none());
    assert_eq!(held(&e).as_deref(), Some("mac"));
    assert_eq!(e.session(LSID).unwrap().launch.unwrap().attach_hint, None);
}

#[test]
fn a_process_let_go_of_while_the_mac_has_the_conversation_publishes_the_mac() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, _w) = idle_owned(&lab, &mut e);
    let run = e.launches[&id].run;
    let mut events = e.subscribe();
    assert!(release(&mut e, false).ok);
    mac_record(
        &lab,
        &json!({"pid": std::process::id(), "sessionId": UUID}).to_string(),
    );
    e.owned_exited(LSID, run, None);
    assert_eq!(held(&e).as_deref(), Some("mac"));
    assert_eq!(e.session(LSID).unwrap().launch.unwrap().attach_hint, None);
    assert!(notices(&drain(&mut events), "session.released").is_empty());
}

#[test]
fn a_record_that_cant_be_read_gives_no_command() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, _w) = idle_owned(&lab, &mut e);
    let run = e.launches[&id].run;
    assert!(release(&mut e, false).ok);
    e.owned_exited(LSID, run, None);
    assert_eq!(held(&e).as_deref(), Some("released"));
    // A live process's record that says nothing of its conversation may be the Mac's.
    mac_record(&lab, "{not json");
    let r = release(&mut e, false);
    assert!(r.ok);
    assert_ne!(r.data.as_ref().unwrap()["held"], "released");
    assert!(r.data.as_ref().unwrap().get("attach_hint").is_none());
    assert_eq!(held(&e).as_deref(), Some("releasing"));
    assert_eq!(e.session(LSID).unwrap().launch.unwrap().attach_hint, None);
}

#[test]
fn an_old_process_that_ends_while_its_replacement_is_queued_leaves_no_pid() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, _w) = idle_owned(&lab, &mut e);
    let run = e.launches[&id].run;
    e.take_owned_actions();
    assert!(release(&mut e, false).ok);
    // An instruction asks for the next process while the old one ends.
    assert!(lab_send(&mut e, LSID, "one more").ok);
    let spawn = opened(&mut e);
    assert!(spawn.run > run);
    e.owned_exited(LSID, run, None);
    assert_eq!(e.launches[&id].rec.exec_pid, None);
    assert_eq!(e.launches[&id].pid, None);
    // The next one finds the conversation open at the Mac before it starts.
    e.owned_open_elsewhere(LSID, spawn.run, MacHold::TERMINAL);
    assert_eq!(held(&e).as_deref(), Some("mac"));
    assert_eq!(e.launches[&id].rec.exec_pid, None);
    // Ended, and closed at the Mac: nothing holds the conversation.
    let r = e.command(
        "phone",
        &cmd(CommandOp::SessionEnd {
            s: Some(LSID.into()),
            launch: None,
        }),
    );
    assert!(r.ok, "{r:?}");
    e.owned_mac(LSID, None);
    assert!(!e.conversation_held(Agent::Claude, UUID, None));
}

#[test]
fn a_process_that_ends_while_the_next_is_asked_for_leaves_no_pid() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, _w) = idle_owned(&lab, &mut e);
    let run = e.launches[&id].run;
    e.take_owned_actions();
    assert!(release(&mut e, false).ok);
    assert!(lab_send(&mut e, LSID, "one more").ok);
    let spawn = opened(&mut e);
    // The next one starts first; then the old one's end changes nothing of it.
    let _ = started(&mut e, LSID, spawn.run);
    e.owned_exited(LSID, run, None);
    assert_eq!(e.launches[&id].rec.exec_pid, Some(4242));
    e.owned_exited(LSID, spawn.run, None);
    assert_eq!(e.launches[&id].rec.exec_pid, None);
    assert_eq!(e.launches[&id].pid, None);
}

#[test]
fn a_process_that_ends_on_its_own_while_the_mac_has_the_conversation_leaves_it_the_macs() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    bound_claude(&lab, &mut e, "go");
    let run = e.launches.values().next().unwrap().run;
    e.take_owned_actions();
    // Opened at the Mac before the watcher looked, and the process crashed.
    mac_record(
        &lab,
        &json!({"pid": std::process::id(), "sessionId": UUID}).to_string(),
    );
    e.owned_exited(LSID, run, Some(Text::plain("killed")));
    assert_eq!(held(&e).as_deref(), Some("mac"));
    assert_eq!(e.session(LSID).unwrap().launch.unwrap().attach_hint, None);
}

#[test]
fn a_conversation_open_at_the_mac_is_followed_there_and_only_there() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (_, _w) = idle_owned(&lab, &mut e);
    write_transcript(&e);
    let path = e.sessions[LSID].rec.transcript_path.clone().unwrap();
    let run = e.launches.values().next().unwrap().run;
    // The daemon's own process runs it: its transcript is read only as its turns run.
    assert!(e.tails_wanted().is_empty());
    e.owned_mac(LSID, Some(MacHold::TERMINAL));
    e.owned_exited(LSID, run, None);
    assert_eq!(held(&e).as_deref(), Some("mac"));
    let wants = e.tails_wanted();
    assert_eq!(wants.len(), 1);
    assert!(wants[0].1.mac);
    // An instruction the daemon wrote there before it lost track of the transcript was
    // shown as the device's.
    e.sessions
        .get_mut(LSID)
        .unwrap()
        .rec
        .transcript_echoes
        .push(crate::transcript::prompt_key("from the phone"));
    let said = |text: &str, stop: &str| {
        json!({"type": "assistant", "sessionId": UUID,
            "message": {"content": [{"type": "text", "text": text}], "stop_reason": stop}})
    };
    // What a turn that failed ended with is no reply.
    let mut failed = said("API Error: overloaded", "stop_sequence");
    failed["isApiErrorMessage"] = json!(true);
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        for v in [
            json!({"type": "user", "sessionId": UUID, "message": {"content": "from the phone"}}),
            said("replied", "end_turn"),
            json!({"type": "user", "sessionId": UUID, "message": {"content": "at the Mac"}}),
            said("Looking.", "tool_use"),
            said("Here.", "end_turn"),
            json!({"type": "user", "sessionId": UUID, "message": {"content": "and there"}}),
            failed,
        ] {
            writeln!(f, "{v}").unwrap();
        }
    }
    let mut events = e.subscribe();
    for (sid, want) in e.tails_wanted() {
        let tail = want.read();
        e.apply_tail(&sid, tail, std::time::Instant::now());
    }
    let shown: Vec<String> = drain(&mut events)
        .into_iter()
        .filter_map(|b| match b {
            EventBody::MessageUser { origin, text, .. } => Some(format!("{origin:?}: {text}")),
            EventBody::MessageAssistant {
                is_final, markdown, ..
            } => Some(format!(
                "{}: {markdown}",
                if is_final { "final" } else { "text" }
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        shown,
        [
            "Pc: at the Mac",
            "text: Looking.",
            "final: Here.",
            "Pc: and there",
            "text: API Error: overloaded"
        ]
    );
    let s = &e.sessions[LSID];
    assert!(s.rec.transcript_echoes.is_empty());
    assert_eq!(
        s.rec.transcript_offset,
        std::fs::metadata(&path).unwrap().len()
    );
    assert_eq!(turn_of(&e, LSID), TurnState::Idle);
    // Rewritten while open there: mirroring goes on there, from where the read says.
    let (sid, want) = e.tails_wanted().remove(0);
    let tail = crate::transcript::Tail {
        path: want.path,
        offset: want.offset,
        turn: want.turn,
        mac: true,
        found: crate::transcript::TailFound::Rewritten(3),
    };
    e.apply_tail(&sid, tail, std::time::Instant::now());
    assert_eq!(e.sessions[LSID].rec.transcript_offset, 3);
    assert_eq!(e.sessions[LSID].rec.transcript_file, None);
    assert_eq!(e.tails_wanted()[0].1.offset, 3);
    // Closed there: no longer followed.
    e.owned_mac(LSID, None);
    assert!(e.tails_wanted().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reply_written_at_the_mac_right_before_it_closes_is_shown_then() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (_, _w) = idle_owned(&lab, &mut e);
    write_transcript(&e);
    let path = e.sessions[LSID].rec.transcript_path.clone().unwrap();
    let run = e.launches.values().next().unwrap().run;
    e.owned_mac(LSID, Some(MacHold::TERMINAL));
    e.owned_exited(LSID, run, None);
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        for v in [
            json!({"type": "user", "sessionId": UUID, "message": {"content": "at the Mac"}}),
            json!({"type": "assistant", "sessionId": UUID,
                "message": {"content": [{"type": "text", "text": "Done."}], "stop_reason": "end_turn"}}),
        ] {
            writeln!(f, "{v}").unwrap();
        }
    }
    let mut events = e.subscribe();
    let engine = std::sync::Arc::new(std::sync::Mutex::new(e));
    // The terminal closed before the transcript's next read: the watcher reads it once more.
    crate::control::drain_mac_tail(&engine, LSID).await;
    let mut e = engine.lock().unwrap();
    let shown: Vec<String> = drain(&mut events)
        .into_iter()
        .filter_map(|b| match b {
            EventBody::MessageUser { text, .. } => Some(text),
            EventBody::MessageAssistant { markdown, .. } => Some(markdown),
            _ => None,
        })
        .collect();
    assert_eq!(shown, ["at the Mac", "Done."]);
    assert_eq!(
        e.sessions[LSID].rec.transcript_offset,
        std::fs::metadata(&path).unwrap().len()
    );
    e.owned_mac(LSID, None);
    // Closed: nothing more is read for it.
    assert!(e.mac_tail_wanted(LSID).is_none());
}

#[test]
fn a_last_read_overtaken_by_the_periodic_one_is_made_again() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (_, _w) = idle_owned(&lab, &mut e);
    write_transcript(&e);
    let path = e.sessions[LSID].rec.transcript_path.clone().unwrap();
    let run = e.launches.values().next().unwrap().run;
    e.owned_mac(LSID, Some(MacHold::TERMINAL));
    e.owned_exited(LSID, run, None);
    let append = |v: Value| {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(f, "{v}").unwrap();
    };
    let mut events = e.subscribe();
    // The periodic read gets as far as the prompt; the last read, begun at the same place,
    // finds the reply too, but is applied after it.
    append(json!({"type": "user", "sessionId": UUID, "message": {"content": "at the Mac"}}));
    let periodic = e.mac_tail_wanted(LSID).unwrap().read();
    append(json!({"type": "assistant", "sessionId": UUID,
        "message": {"content": [{"type": "text", "text": "Done."}], "stop_reason": "end_turn"}}));
    let last = e.mac_tail_wanted(LSID).unwrap().read();
    e.apply_tail(LSID, periodic, std::time::Instant::now());
    assert!(crate::control::apply_drained(&mut e, LSID, last));
    let again = e.mac_tail_wanted(LSID).unwrap().read();
    assert!(!crate::control::apply_drained(&mut e, LSID, again));
    let shown: Vec<String> = drain(&mut events)
        .into_iter()
        .filter_map(|b| match b {
            EventBody::MessageUser { text, .. } => Some(text),
            EventBody::MessageAssistant { markdown, .. } => Some(markdown),
            _ => None,
        })
        .collect();
    assert_eq!(shown, ["at the Mac", "Done."]);
}

#[test]
fn a_turn_at_the_mac_is_a_turn_of_the_pc_and_its_reply_is_caught_up_once_closed() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (_, _w) = idle_owned(&lab, &mut e);
    write_transcript(&e);
    let path = e.sessions[LSID].rec.transcript_path.clone().unwrap();
    let run = e.launches.values().next().unwrap().run;
    e.owned_mac(LSID, Some(MacHold::TERMINAL));
    e.owned_exited(LSID, run, None);
    let append = |lines: &[Value]| {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        for v in lines {
            writeln!(f, "{v}").unwrap();
        }
    };
    let follow = |e: &mut Engine| {
        for (sid, want) in e.tails_wanted() {
            let tail = want.read();
            e.apply_tail(&sid, tail, std::time::Instant::now());
        }
    };
    // A reply bound to what the device saw last, queued while the conversation is open at
    // the Mac.
    let (epoch, seq) = (e.sessions[LSID].rec.rc_epoch, e.sessions[LSID].rec.last_seq);
    let reply = CommandOp::PromptSend {
        s: LSID.into(),
        text: "yes, that one".into(),
        attachments: vec![],
        epoch: Some(epoch),
        after_seq: Some(seq),
        command: None,
    };
    assert!(e.command("phone", &cmd(reply)).ok);
    assert_eq!(e.session(LSID).unwrap().queue, 1);
    // A prompt typed there: a turn of the PC, which the reply no longer answers.
    append(&[json!({"type": "user", "sessionId": UUID, "message": {"content": "q1"}})]);
    let mut events = e.subscribe();
    follow(&mut e);
    let shown = drain(&mut events);
    assert!(shown.iter().any(
        |b| matches!(b, EventBody::MessageUser { origin: Origin::Pc, text, .. } if text == "q1")
    ));
    assert_eq!(e.session(LSID).unwrap().queue, 0);
    assert!(shown.iter().any(|b| matches!(
        b,
        EventBody::PromptState {
            state: PromptState::Discarded,
            ..
        }
    )));
    let at = e.sessions[LSID].rec.transcript_offset;
    assert_eq!(e.sessions[LSID].rec.transcript_reply_at, Some(at));
    // A newer reply is taken.
    let seq = e.sessions[LSID].rec.last_seq;
    let reply = CommandOp::PromptSend {
        s: LSID.into(),
        text: "and then?".into(),
        attachments: vec![],
        epoch: Some(epoch),
        after_seq: Some(seq),
        command: None,
    };
    assert!(e.command("phone", &cmd(reply)).ok);
    // Its reply is written, and the terminal closes before the next read: the catch-up as
    // the daemon opens the conversation again shows the rest of it, not the prompt again.
    append(&[json!({"type": "assistant", "sessionId": UUID,
            "message": {"content": [{"type": "text", "text": "Answer."}], "stop_reason": "end_turn"}})]);
    e.owned_mac(LSID, None);
    let spawn = opened(&mut e);
    let want = e
        .catch_up_wanted(LSID, spawn.run, None)
        .expect("a catch-up");
    assert!(want.continues);
    let read = want.read();
    e.caught_up(LSID, spawn.run, want, Some(read));
    let shown: Vec<String> = drain(&mut events)
        .into_iter()
        .filter_map(|b| match b {
            EventBody::MessageUser { origin, text, .. } => Some(format!("{origin:?}: {text}")),
            EventBody::MessageAssistant {
                is_final, markdown, ..
            } => Some(format!(
                "{}: {markdown}",
                if is_final { "final" } else { "text" }
            )),
            _ => None,
        })
        .collect();
    assert_eq!(shown, ["final: Answer."]);
    assert_eq!(e.sessions[LSID].rec.transcript_reply_at, None);
    assert_eq!(e.session(LSID).unwrap().queue, 1);

    // What a turn that failed ended with is no reply.
    let failed = (None, vec!["Looking.".into(), "API Error".into()], true);
    e.mirror_exchanges(LSID, [failed].into_iter(), 0, Vec::new());
    e.commit();
    let last = drain(&mut events).into_iter().rev().find_map(|b| match b {
        EventBody::MessageAssistant {
            is_final, markdown, ..
        } => Some((is_final, markdown)),
        _ => None,
    });
    assert_eq!(last, Some((false, "API Error".to_owned())));
}

/// `denrei end`: as End from the device, a turn under way included, and what it ended can be
/// resumed.
#[test]
fn ending_at_the_mac_ends_the_session_and_its_process() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = bound_claude(&lab, &mut e, "go");
    e.take_owned_actions();
    assert!(e.cli_end(Some("claude:other")).is_empty());
    assert!(e.session(LSID).unwrap().rc);
    let mut events = e.subscribe();
    let conversation = LSID.strip_prefix("claude:").unwrap();
    assert_eq!(e.cli_end(Some(conversation)), [LSID]);
    assert!(!e.session(LSID).unwrap().rc);
    assert_eq!(e.launches[&id].rec.state, LaunchState::Ended);
    assert!(matches!(
        e.take_owned_actions()[..],
        [OwnedAction::Close {
            interrupt: true,
            ..
        }]
    ));
    assert!(drain(&mut events).iter().any(|ev| matches!(
        ev,
        EventBody::SessionDisconnected { by: Origin::Pc, detail: Some(d), .. } if d["code"] == "ended_at_mac"
    )));
    // Every session, of which none is left.
    assert!(e.cli_end(None).is_empty());
}

/// A terminal at the Mac, as Claude Code's records have it.
fn terminal_record(lab: &Lab) {
    let record = json!({"pid": std::process::id(), "sessionId": UUID, "kind": "interactive",
        "entrypoint": "cli", "status": "busy"});
    mac_record(lab, &record.to_string());
}

#[test]
fn a_process_whose_conversation_was_closed_at_the_mac_again_is_kept_at_the_turns_end() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = bound_claude(&lab, &mut e, "go");
    let turn = |e: &mut Engine, w: &StopWait| {
        assert!(lab_send(e, LSID, "one").ok);
        let StopPoll::Deliver(d) = e.stop_poll(LSID, w.waiter) else {
            panic!("expected the instruction")
        };
        assert!(e.confirm_delivery(&d));
        e.owned_mac(LSID, Some(MacHold::TERMINAL));
        assert!(e.launches[&id].mac_open);
        e.take_owned_actions();
    };
    // Seen there during the turn, and gone from there since the watcher looked.
    e.owned_mac(LSID, Some(MacHold::APP));
    assert!(e.launches[&id].mac_open);
    let HookReply::StopWait(w) = turn_ends(&mut e) else {
        panic!("expected a wait")
    };
    assert_eq!(e.launches[&id].held, Held::Daemon);
    assert!(!e.launches[&id].mac_open && e.mac_unseen(LSID));
    assert!(e.take_owned_actions().is_empty());
    // Still there: it goes.
    turn(&mut e, &w);
    terminal_record(&lab);
    assert!(matches!(turn_ends(&mut e), HookReply::Done(None)));
    assert_eq!(e.launches[&id].releasing_to, Held::Mac);
    assert_eq!(e.take_owned_actions().len(), 1);
}

#[test]
fn a_process_goes_at_the_turns_end_when_the_records_cant_be_read() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = bound_claude(&lab, &mut e, "go");
    e.owned_mac(LSID, Some(MacHold::TERMINAL));
    mac_record(&lab, "{");
    assert!(matches!(turn_ends(&mut e), HookReply::Done(None)));
    assert_eq!(e.launches[&id].releasing_to, Held::Mac);
}

#[test]
fn a_delivered_instruction_stays_delivered_after_a_restart() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let unknown = |written: bool| {
        let _ = std::fs::remove_file(&db);
        {
            let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
            e.set_launch_locations(lab.locations());
            let (_, w) = idle_owned(&lab, &mut e);
            assert!(lab_send(&mut e, LSID, "one").ok);
            let StopPoll::Deliver(d) = e.stop_poll(LSID, w.waiter) else {
                panic!("expected the instruction")
            };
            assert!(e.confirm_delivery(&d));
            if written {
                e.owned_written(LSID, &d.command_id);
            }
        }
        let e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.events_page(LSID, 0).iter().any(|ev| {
            matches!(
                &ev.body,
                EventBody::PromptState {
                    state: PromptState::Unknown,
                    ..
                }
            )
        })
    };
    assert!(!unknown(true));
    assert!(unknown(false));
}

#[test]
fn what_a_stop_of_the_daemon_ends_is_told() {
    for (orderly, asks) in [(true, false), (false, false), (true, true), (false, true)] {
        let lab = Lab::new();
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("denrei.db");
        {
            let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
            e.set_launch_locations(lab.locations());
            idle_owned(&lab, &mut e);
            let run = e.launches.values().next().unwrap().run;
            let (door, _asks) = tokio::sync::mpsc::unbounded_channel();
            e.tasks_door(LSID, run, door);
            let list = json!({"background_tasks": [
                {"id": "b1", "type": "shell", "status": "running", "description": "npm run dev"},
                {"id": "c1", "type": "schedule", "status": "running", "description": "check"},
            ]});
            e.owned_background(LSID, run, &list);
            if asks {
                // A background subagent waits for an approval, with no turn.
                e.aside_turn(LSID);
                assert_ne!(turn_of(&e, LSID), TurnState::Idle);
            }
            if orderly {
                e.stop_owned_driver();
            }
            e.shutdown();
        }
        let e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        let bodies: Vec<_> = e
            .events_page(LSID, 0)
            .into_iter()
            .map(|ev| ev.body)
            .collect();
        let told = notices(&bodies, "background.stopped");
        assert_eq!(told.len(), 1, "{orderly} {asks}");
        assert!(told[0].ends_with(": npm run dev"));
        assert!(
            notices(&bodies, "turn.stopped").is_empty(),
            "{orderly} {asks}"
        );
        assert_eq!(turn_of(&e, LSID), TurnState::Idle);
        // One that was killed can't say what was scheduled.
        let waits = notices(&bodies, "schedule.waits");
        assert_eq!(waits.len(), usize::from(orderly));
    }
}

#[test]
fn settings_changed_while_the_mac_has_it_are_said_to_come_later() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, _w) = idle_owned(&lab, &mut e);
    let run = e.launches[&id].run;
    e.owned_mac(LSID, Some(MacHold::TERMINAL));
    e.owned_exited(LSID, run, None);
    let mut events = e.subscribe();
    let settings = LaunchSettings {
        effort: Some("high".into()),
        ..e.launches[&id].rec.settings.clone()
    };
    let r = e.owned_settings("c", &id, LSID, settings);
    e.commit();
    assert_eq!(
        r.text()
            .and_then(|t| t.code().map(str::to_owned))
            .as_deref(),
        Some("claude_settings_later")
    );
    let told = notices(&drain(&mut events), "launch.settings_changed");
    assert_eq!(
        told,
        ["The new settings apply once the conversation goes on here."]
    );
}

#[test]
fn an_instruction_queued_says_what_it_is() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    bound_claude(&lab, &mut e, "go");
    let mut events = e.subscribe();
    let key = "sk-abcdefghijklmnopqrstuvwxyz012345";
    assert!(lab_send(&mut e, LSID, &format!("then use {key}")).ok);
    assert!(lab_send(&mut e, LSID, &"x".repeat(MESSAGE_WITH_PREVIEWS + 1)).ok);
    let texts: Vec<_> = drain(&mut events)
        .into_iter()
        .filter_map(|b| match b {
            EventBody::PromptState { text, .. } => text,
            _ => None,
        })
        .collect();
    assert_eq!(texts.len(), 2);
    assert!(texts[0].starts_with("then use [REDACTED"), "{}", texts[0]);
    assert!(texts[1].len() < MESSAGE_WITH_PREVIEWS);
}

/// Devices are told the model the conversation's replies come from, wherever it was chosen.
#[test]
fn the_model_shown_is_the_one_that_replies() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, _w) = idle_owned(&lab, &mut e);
    let model = |e: &Engine| e.session(LSID).unwrap().launch.unwrap().model;
    let run = e.launches[&id].run;
    let read = |e: &mut Engine| {
        for (sid, path, conversation) in e.models_wanted() {
            let m = crate::transcript::last_model(&path, &conversation);
            e.model_read(&sid, Some(m));
        }
    };
    let write = |e: &Engine, lines: &[Value]| {
        use std::io::Write;
        let path = e.sessions[LSID].rec.transcript_path.clone().unwrap();
        let mut f = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        for v in lines {
            writeln!(f, "{v}").unwrap();
        }
    };
    let said = |by: &str| {
        json!({"type": "assistant", "sessionId": UUID, "message": {"model": by,
            "content": [{"type": "text", "text": "ok"}], "stop_reason": "end_turn"}})
    };
    write_transcript(&e);
    let mut subagent = said("claude-haiku-5-5");
    subagent["isSidechain"] = json!(true);
    write(
        &e,
        &[
            said("claude-sonnet-5-6"),
            said("claude-opus-5-6"),
            subagent,
            said("<synthetic>"),
        ],
    );
    // As after a restart: from the transcript, once.
    assert_eq!(model(&e), None);
    assert!(e.any_tail_followed());
    // A read that didn't finish in time is made again.
    e.model_read(LSID, None);
    read(&mut e);
    assert_eq!(model(&e).as_deref(), Some("claude-opus-5-6"));
    assert!(e.models_wanted().is_empty());

    // The daemon's process says it with each reply.
    e.owned_model(LSID, run, "claude-sonnet-5-6".into());
    assert_eq!(model(&e).as_deref(), Some("claude-sonnet-5-6"));
    // Another one set: not known until it replies.
    let set = LaunchSettings {
        model: Some("claude-haiku-5-5".into()),
        ..Default::default()
    };
    e.owned_settings("c", &id, LSID, set);
    assert_eq!(model(&e), None);
    assert!(e.models_wanted().is_empty());

    // Open at the Mac: what replies there, whatever is set here.
    e.owned_mac(LSID, Some(MacHold::TERMINAL));
    e.owned_exited(LSID, run, None);
    write(
        &e,
        &[
            json!({"type": "user", "sessionId": UUID, "message": {"content": "at the Mac"}}),
            said("claude-opus-5-6"),
        ],
    );
    for (sid, want) in e.tails_wanted() {
        let tail = want.read();
        e.apply_tail(&sid, tail, std::time::Instant::now());
    }
    assert_eq!(model(&e).as_deref(), Some("claude-opus-5-6"));
    e.owned_settings("d", &id, LSID, LaunchSettings::default());
    assert_eq!(model(&e).as_deref(), Some("claude-opus-5-6"));
}
