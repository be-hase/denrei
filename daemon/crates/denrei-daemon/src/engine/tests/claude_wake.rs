//! Waking a launched Claude Code session (docs/spec/02-agent-adapters.md#waking-a-claude-session):
//! after a restart of the daemon, or when something is queued and no `Stop` hook waits, an
//! instruction from a device makes the daemon restart the session with its own settings.
//! Right before each `claude stop` the engine is asked whether the process may still be
//! stopped, with what `claude agents` says then. As in `launching.rs`, the agents' commands
//! are not run: the tests read the runner's actions and report back.

use super::launching::*;
use super::*;
use crate::launch::{Action, agents::Activity, launch_prompt};
use denrei_proto::LaunchState;

fn notices(evs: &[EventBody], code: &str) -> Vec<String> {
    evs.iter()
        .filter_map(|b| match b {
            EventBody::Notice { code: c, text, .. } if c == code => Some(text.clone()),
            _ => None,
        })
        .collect()
}

const HINT: &str = "it can also be continued at the Mac with claude attach b3372839.";

fn not_resumed(why: &str) -> String {
    format!("denrei didn't resume Claude Code ({why}). The next instruction tries again; {HINT}")
}

/// A bound Claude launch whose bind turn ended, its `Stop` hook waiting, in a database at
/// `db`; then the daemon restarts. Returns the engine after the restart and the launch.
fn restarted(lab: &Lab, db: &std::path::Path) -> (Engine, String) {
    let id = {
        let mut e = Engine::new(Config::default(), Store::open(db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let id = bound_claude(lab, &mut e, "");
        let HookReply::StopWait(_) = claude_hook(
            &mut e,
            UUID,
            "Stop",
            json!({"last_assistant_message": "ready"}),
        ) else {
            panic!("expected a wait")
        };
        id
    };
    let (e, _) = reopened(lab, db);
    (e, id)
}

/// The daemon restarts on the database at `db`. Returns the actions recovery asked for.
fn reopened(lab: &Lab, db: &std::path::Path) -> (Engine, Vec<Action>) {
    let mut e = Engine::new(Config::default(), Store::open(db).unwrap()).unwrap();
    e.set_launch_locations(lab.locations());
    let actions = e.take_launch_actions();
    let s = e.session(LSID).unwrap();
    assert!(s.rc && !s.synced);
    (e, actions)
}

/// The wake's restart the engine asked for: the launch's own settings. Returns its token.
fn wake_of(e: &mut Engine, id: &str) -> String {
    let settings = e.launches[id].rec.settings.clone();
    match &e.take_launch_actions()[..] {
        [
            Action::Restart {
                id: l,
                token,
                short_id,
                session_uuid,
                settings: s,
                wake: true,
                ..
            },
        ] => {
            assert_eq!(
                (l.as_str(), short_id.as_str(), session_uuid.as_str(), s),
                (id, "b3372839", UUID, &settings)
            );
            token.clone()
        }
        other => panic!("expected a wake, got {other:?}"),
    }
}

/// An instruction for the unsynced session: refused, and a wake asked for. Returns its
/// token.
fn refused_and_waking(e: &mut Engine, id: &str) -> String {
    let r = lab_send(e, LSID, "next");
    assert_eq!(r.code.as_deref(), Some("unsynced"));
    assert_eq!(
        r.message.as_deref(),
        Some("resuming the Claude session if it is idle; try again in a moment")
    );
    wake_of(e, id)
}

/// `claude agents` found the agent idle right before the stop: the stop is let run, and
/// the wake is stored.
fn stopping(e: &mut Engine, id: &str, token: &str) {
    assert!(e.launch_restart_may_stop(id, token, Some(Activity::Idle)));
    assert!(e.launches[id].rec.waking);
    assert!(e.take_launch_actions().is_empty());
}

/// The wake's `claude stop` and `claude --bg --resume` ran, and the resumed session's
/// marked prompt binds it back.
fn bound_back(e: &mut Engine, id: &str, token: &str) {
    e.launch_restart_stopped(id, token);
    assert_eq!(
        done(claude_hook(
            e,
            UUID,
            "SessionEnd",
            json!({"reason": "other"})
        )),
        None
    );
    e.launch_restart_resumed(id, token);
    assert_eq!(
        done(claude_hook(
            e,
            UUID,
            "UserPromptSubmit",
            json!({"prompt": launch_prompt(id), "prompt_id": "w1"})
        )),
        confirmed()
    );
    // Stored until the check turn ends.
    assert!(e.launches[id].rec.waking);
}

#[test]
fn after_a_restart_an_instruction_wakes_an_idle_claude_session() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let (mut e, id) = restarted(&lab, &dir.path().join("denrei.db"));
    let epoch = e.sessions[LSID].rec.rc_epoch;
    let mut events = e.subscribe();
    let token = refused_and_waking(&mut e, &id);
    // One wake at a time: another instruction meanwhile asks for nothing more.
    let r = lab_send(&mut e, LSID, "again");
    assert_eq!(r.code.as_deref(), Some("unsynced"));
    assert!(
        r.message
            .unwrap()
            .starts_with("resuming the Claude session")
    );
    assert!(e.take_launch_actions().is_empty());
    // A report of another restart lets nothing stop.
    assert!(!e.launch_restart_may_stop(&id, "otherone", Some(Activity::Idle)));
    // Not shown as restarting with new settings, and not stored until its stop runs.
    let l = e.session(LSID).unwrap().launch.unwrap();
    assert!(!l.restarting);
    assert!(!e.launches[&id].rec.restarting && !e.launches[&id].rec.waking);
    stopping(&mut e, &id, &token);
    // Still refused while it restarts; the settings can't change meanwhile.
    let r = lab_send(&mut e, LSID, "meanwhile");
    assert!(
        r.message
            .unwrap()
            .starts_with("resuming the Claude session")
    );
    assert!(e.take_launch_actions().is_empty());

    bound_back(&mut e, &id, &token);
    let s = e.session(LSID).unwrap();
    assert!(s.rc && s.synced && s.status == SessionStatus::Active);
    assert_eq!(e.sessions[LSID].rec.rc_epoch, epoch);
    assert!(!e.launch_restart_wanted(&id, &token));
    assert_eq!(e.launches[&id].rec.state, LaunchState::Bound);
    let evs = drain(&mut events);
    // Nothing the device chose changed, and nothing failed.
    assert!(notices(&evs, "launch.settings_changed").is_empty());
    assert!(notices(&evs, "launch.wake_failed").is_empty());
    // The check turn uses no tools, and isn't mirrored.
    let out = done(claude_hook(
        &mut e,
        UUID,
        "PreToolUse",
        json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_use_id": "t1"}),
    ))
    .unwrap();
    assert_eq!(out["hookSpecificOutput"]["permissionDecision"], "deny");
    // That hook showed the check turn running: its timer has nothing left to do.
    assert_eq!(e.launch_restart_timeout(&id, &token), None);
    // Its `Stop` waits, and ends the wake; the next instruction is delivered to it.
    let HookReply::StopWait(w) = claude_hook(
        &mut e,
        UUID,
        "Stop",
        json!({"last_assistant_message": "ready"}),
    ) else {
        panic!("expected a wait")
    };
    assert!(!e.launches[&id].rec.waking);
    let r = lab_send(&mut e, LSID, "next");
    assert!(r.ok, "{r:?}");
    assert_eq!(r.message.as_deref(), Some("delivering"));
    let StopPoll::Deliver(d) = e.stop_poll(LSID, w.waiter) else {
        panic!("expected a delivery")
    };
    assert!(d.text.ends_with("next"));
    assert!(e.take_launch_actions().is_empty());
}

#[test]
fn a_claude_session_that_isnt_idle_right_before_the_stop_isnt_stopped() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let (mut e, id) = restarted(&lab, &dir.path().join("denrei.db"));
    let mut events = e.subscribe();
    for (activity, why) in [
        (Activity::Busy, "a turn is running in it"),
        (Activity::AtMac, "it is open in a terminal at the Mac"),
        (
            Activity::Blocked,
            "it may be waiting at the Mac for a permission or an answer",
        ),
        (
            Activity::Unknown("claude agents: it took too long".into()),
            "denrei couldn't tell whether it is idle",
        ),
    ] {
        let token = refused_and_waking(&mut e, &id);
        assert!(!e.launch_restart_may_stop(&id, &token, Some(activity)));
        assert!(e.take_launch_actions().is_empty());
        assert!(!e.launch_restart_wanted(&id, &token));
        assert!(!e.launches[&id].rec.waking);
        let s = e.session(LSID).unwrap();
        assert!(s.rc && !s.synced);
        assert_eq!(
            notices(&drain(&mut events), "launch.wake_failed"),
            [not_resumed(why)]
        );
    }
    // A turn that was running ends: its `Stop` re-syncs the session, which then takes
    // instructions as usual.
    let HookReply::StopWait(w) = claude_hook(
        &mut e,
        UUID,
        "Stop",
        json!({"last_assistant_message": "done"}),
    ) else {
        panic!("expected a wait")
    };
    assert_eq!(
        lab_send(&mut e, LSID, "go").message.as_deref(),
        Some("delivering")
    );
    assert!(matches!(e.stop_poll(LSID, w.waiter), StopPoll::Deliver(_)));
    assert!(e.take_launch_actions().is_empty());
}

#[test]
fn a_hook_before_the_stop_withdraws_the_wake() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let (mut e, id) = restarted(&lab, &dir.path().join("denrei.db"));
    let mut events = e.subscribe();
    let token = refused_and_waking(&mut e, &id);
    // The user typed at the Mac: a turn starts there, after `claude agents` said idle.
    done(claude_hook(
        &mut e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": "hello", "prompt_id": "p1"}),
    ));
    assert!(e.session(LSID).unwrap().synced);
    assert!(!e.launch_restart_may_stop(&id, &token, Some(Activity::Idle)));
    assert!(e.take_launch_actions().is_empty());
    assert!(e.launches[&id].restart.is_none());
    // Withdrawn quietly: the session is fine.
    assert!(notices(&drain(&mut events), "launch.wake_failed").is_empty());
}

#[test]
fn a_turn_since_the_wake_began_stops_it_even_once_stopping() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = bound_claude(&lab, &mut e, "");
    let HookReply::StopWait(w) = claude_hook(
        &mut e,
        UUID,
        "Stop",
        json!({"last_assistant_message": "ready"}),
    ) else {
        panic!("expected a wait")
    };
    e.stop_wait_ended(LSID, w.waiter, true);
    e.take_launch_actions();
    assert!(lab_send(&mut e, LSID, "first").ok);
    let token = wake_of(&mut e, &id);
    let mut events = e.subscribe();
    // The first `claude stop` was let run, and failed; a turn started before the next try.
    assert!(e.launch_restart_may_stop(&id, &token, Some(Activity::Idle)));
    if let Some(s) = e.sessions.get_mut(LSID) {
        s.rec.turn_gen += 1;
    }
    assert!(!e.launch_restart_may_stop(&id, &token, Some(Activity::Idle)));
    assert!(e.take_launch_actions().is_empty());
    assert!(e.launches[&id].restart.is_none() && !e.launches[&id].rec.waking);
    assert_eq!(
        notices(&drain(&mut events), "launch.wake_failed"),
        [not_resumed("a turn is running in it")]
    );
}

#[test]
fn a_failed_stop_is_tried_again_with_the_same_checks() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let (mut e, id) = restarted(&lab, &dir.path().join("denrei.db"));
    let mut events = e.subscribe();
    let token = refused_and_waking(&mut e, &id);
    stopping(&mut e, &id, &token);
    // The first `claude stop` failed: the next try is let run too, if still idle.
    assert!(e.launch_restart_may_stop(&id, &token, Some(Activity::Idle)));
    assert!(e.launch_restart_wanted(&id, &token));
    // A try that finds a turn running ends the wake, and says so: the stored wake goes.
    assert!(!e.launch_restart_may_stop(&id, &token, Some(Activity::Busy)));
    assert!(!e.launch_restart_wanted(&id, &token));
    assert!(!e.launches[&id].rec.waking);
    assert_eq!(
        notices(&drain(&mut events), "launch.wake_failed"),
        [not_resumed("a turn is running in it")]
    );
    let s = e.session(LSID).unwrap();
    assert!(s.rc && !s.synced);
    // The next instruction tries again.
    refused_and_waking(&mut e, &id);
}

#[test]
fn a_stop_of_the_turn_withdraws_a_wake() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = bound_claude(&lab, &mut e, "");
    let HookReply::StopWait(w) = claude_hook(
        &mut e,
        UUID,
        "Stop",
        json!({"last_assistant_message": "ready"}),
    ) else {
        panic!("expected a wait")
    };
    e.stop_wait_ended(LSID, w.waiter, true);
    e.take_launch_actions();
    assert!(lab_send(&mut e, LSID, "first").ok);
    let token = wake_of(&mut e, &id);
    // A stop with nothing running clears the queue: nothing is left to wake it for.
    let r = e.command(
        "phone",
        &cmd(CommandOp::TurnStop {
            s: LSID.into(),
            generation: None,
        }),
    );
    assert!(r.ok, "{r:?}");
    assert_eq!(e.session(LSID).unwrap().queue, 0);
    assert!(!e.launch_restart_may_stop(&id, &token, Some(Activity::Idle)));
    assert!(e.take_launch_actions().is_empty());
}

#[test]
fn only_an_instruction_that_would_be_taken_wakes() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let (mut e, _) = restarted(&lab, &dir.path().join("denrei.db"));
    let send = |e: &mut Engine, text: &str, ago: i64, epoch: Option<i64>, after: Option<i64>| {
        let mut c = cmd(CommandOp::PromptSend {
            s: LSID.into(),
            text: text.into(),
            attachments: vec![],
            epoch,
            after_seq: after,
            command: None,
        });
        c.sent_at -= ago;
        e.command("phone", &c)
    };
    // Stale.
    let r = send(&mut e, "old", 60 * 60 * 1000, None, None);
    assert_eq!(r.code.as_deref(), Some("unsynced"));
    assert!(e.take_launch_actions().is_empty());
    // A reply to an earlier rc epoch, or to no event.
    let epoch = e.sessions[LSID].rec.rc_epoch;
    let r = send(&mut e, "reply", 0, Some(epoch - 1), Some(1));
    assert_eq!(r.code.as_deref(), Some("unsynced"));
    assert!(e.take_launch_actions().is_empty());
    let r = send(&mut e, "reply", 0, Some(epoch), Some(1_000_000));
    assert_eq!(r.code.as_deref(), Some("unsynced"));
    assert!(e.take_launch_actions().is_empty());
    // Empty.
    let r = send(&mut e, "  ", 0, None, None);
    assert_eq!(r.code.as_deref(), Some("unsynced"));
    assert!(e.take_launch_actions().is_empty());
    // Images that aren't uploads of the device's.
    let r = e.command(
        "phone",
        &cmd(CommandOp::PromptSend {
            s: LSID.into(),
            text: String::new(),
            attachments: vec!["a0000000000000000000000000000000".into()],
            epoch: None,
            after_seq: None,
            command: None,
        }),
    );
    assert_eq!(r.code.as_deref(), Some("unsynced"));
    assert!(e.take_launch_actions().is_empty());
}

#[test]
fn settings_no_longer_allowed_arent_resumed() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let (mut e, id) = restarted(&lab, &dir.path().join("denrei.db"));
    let mut events = e.subscribe();
    // Launched in an unsafe mode, which isn't allowed any more.
    e.launches.get_mut(&id).unwrap().rec.settings.mode = Some("bypassPermissions".into());
    let r = lab_send(&mut e, LSID, "next");
    assert_eq!(r.code.as_deref(), Some("unsynced"));
    assert!(e.take_launch_actions().is_empty());
    let shown = notices(&drain(&mut events), "launch.wake_failed");
    assert_eq!(shown.len(), 1);
    assert!(
        shown[0].starts_with("denrei didn't resume Claude Code ("),
        "{shown:?}"
    );
    assert!(e.session(LSID).unwrap().rc);
}

#[test]
fn a_queue_no_stop_hook_waits_for_wakes_the_session() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = bound_claude(&lab, &mut e, "");
    let HookReply::StopWait(w) = claude_hook(
        &mut e,
        UUID,
        "Stop",
        json!({"last_assistant_message": "ready"}),
    ) else {
        panic!("expected a wait")
    };
    // The hook went away (a hook killed): nothing waits.
    e.stop_wait_ended(LSID, w.waiter, true);
    e.take_launch_actions();
    let r = lab_send(&mut e, LSID, "first");
    assert!(r.ok, "{r:?}");
    assert_eq!(
        r.message.as_deref(),
        Some("queued; resuming the Claude session to deliver it if it is idle")
    );
    let token = wake_of(&mut e, &id);
    // Busy changing settings meanwhile.
    let r = e.command(
        "phone",
        &cmd(CommandOp::LaunchSettings {
            s: LSID.into(),
            model: Some("sonnet".into()),
            effort: None,
            mode: None,
        }),
    );
    assert_eq!(r.code.as_deref(), Some("busy"));
    assert_eq!(
        r.message.as_deref(),
        Some("the session is being resumed; try again in a moment")
    );
    stopping(&mut e, &id, &token);
    // Queued while it restarts.
    let r = lab_send(&mut e, LSID, "second");
    assert_eq!(
        r.message.as_deref(),
        Some("queued; resuming the Claude session to deliver it if it is idle")
    );
    assert!(e.take_launch_actions().is_empty());
    bound_back(&mut e, &id, &token);
    assert_eq!(e.session(LSID).unwrap().queue, 2);
    // The check turn's `Stop` delivers what was queued, in order.
    let HookReply::Deliver(d) = claude_hook(
        &mut e,
        UUID,
        "Stop",
        json!({"last_assistant_message": "ready"}),
    ) else {
        panic!("expected a delivery")
    };
    assert!(d.text.ends_with("first"));
}

#[test]
fn a_session_whose_stop_hook_doesnt_wait_isnt_woken_again_for_nothing() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let (mut e, id) = restarted(&lab, &dir.path().join("denrei.db"));
    let token = refused_and_waking(&mut e, &id);
    stopping(&mut e, &id, &token);
    bound_back(&mut e, &id, &token);
    // The check turn's `Stop` returns at once (its hook doesn't wait).
    let HookReply::StopWait(w) = claude_hook(
        &mut e,
        UUID,
        "Stop",
        json!({"last_assistant_message": "ready"}),
    ) else {
        panic!("expected a wait")
    };
    e.stop_wait_ended(LSID, w.waiter, true);
    let r = lab_send(&mut e, LSID, "first");
    assert!(r.ok, "{r:?}");
    assert!(r.message.unwrap().starts_with("queued, but the agent"));
    assert!(e.take_launch_actions().is_empty());
    // A turn at the Mac: its `Stop` delivers what is queued as the turn ends, which shows
    // nothing of waiting.
    done(claude_hook(
        &mut e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": "hello", "prompt_id": "p3"}),
    ));
    let HookReply::Deliver(d) = claude_hook(
        &mut e,
        UUID,
        "Stop",
        json!({"last_assistant_message": "hi", "prompt_id": "p3"}),
    ) else {
        panic!("expected a delivery")
    };
    assert!(e.confirm_delivery(&d).is_some());
    done(claude_hook(
        &mut e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": d.text, "prompt_id": "p4"}),
    ));
    let HookReply::StopWait(w) = claude_hook(
        &mut e,
        UUID,
        "Stop",
        json!({"last_assistant_message": "done", "prompt_id": "p4"}),
    ) else {
        panic!("expected a wait")
    };
    e.stop_wait_ended(LSID, w.waiter, true);
    assert!(lab_send(&mut e, LSID, "second").ok);
    assert!(e.take_launch_actions().is_empty());
    // An instruction a `Stop` hook waited for shows its hooks wait after all.
    done(claude_hook(
        &mut e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": "hello", "prompt_id": "p5"}),
    ));
    let HookReply::Deliver(d) = claude_hook(
        &mut e,
        UUID,
        "Stop",
        json!({"last_assistant_message": "hi", "prompt_id": "p5"}),
    ) else {
        panic!("expected a delivery")
    };
    assert!(e.confirm_delivery(&d).is_some());
    done(claude_hook(
        &mut e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": d.text, "prompt_id": "p6"}),
    ));
    let HookReply::StopWait(w) = claude_hook(
        &mut e,
        UUID,
        "Stop",
        json!({"last_assistant_message": "done", "prompt_id": "p6"}),
    ) else {
        panic!("expected a wait")
    };
    assert_eq!(
        lab_send(&mut e, LSID, "third").message.as_deref(),
        Some("delivering")
    );
    let StopPoll::Deliver(d) = e.stop_poll(LSID, w.waiter) else {
        panic!("expected a delivery")
    };
    assert!(e.confirm_delivery(&d).is_some());
    done(claude_hook(
        &mut e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": d.text, "prompt_id": "p7"}),
    ));
    let HookReply::StopWait(w) = claude_hook(
        &mut e,
        UUID,
        "Stop",
        json!({"last_assistant_message": "done", "prompt_id": "p7"}),
    ) else {
        panic!("expected a wait")
    };
    e.stop_wait_ended(LSID, w.waiter, true);
    e.take_launch_actions();
    assert!(lab_send(&mut e, LSID, "fourth").ok);
    wake_of(&mut e, &id);
}

#[test]
fn a_session_whose_background_subagent_runs_isnt_woken() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    bound_claude(&lab, &mut e, "");
    // Its `Stop` returns at once while the subagent runs: the result starts a turn.
    let out = claude_hook(
        &mut e,
        UUID,
        "Stop",
        json!({"last_assistant_message": "ready", "background_tasks": [
            {"id": "a1", "type": "subagent", "status": "running", "description": "look", "agent_type": "Explore"}
        ]}),
    );
    assert!(matches!(out, HookReply::Done(None)));
    e.take_launch_actions();
    let r = lab_send(&mut e, LSID, "first");
    assert!(r.ok, "{r:?}");
    assert!(r.message.unwrap().starts_with("queued, but the agent"));
    assert!(e.take_launch_actions().is_empty());
}

#[test]
fn a_failed_wake_turns_rc_off_or_leaves_the_session() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let (mut e, id) = restarted(&lab, &dir.path().join("denrei.db"));
    let mut events = e.subscribe();

    // `claude stop` failed: the session is as it was, and the next instruction tries again.
    let token = refused_and_waking(&mut e, &id);
    stopping(&mut e, &id, &token);
    e.launch_restart_failed(
        &id,
        &token,
        Text::claude_stop_failed(&Text::it_failed()),
        false,
        false,
    );
    let s = e.session(LSID).unwrap();
    assert!(s.rc && !s.synced);
    assert!(!e.launches[&id].rec.waking);
    assert_eq!(
        notices(&drain(&mut events), "launch.wake_failed"),
        [not_resumed("claude stop: it failed")]
    );
    assert!(e.take_launch_actions().is_empty());

    // Past the stop (`--bg --resume` failed): rc off, with the attach hint. No retry.
    let token = refused_and_waking(&mut e, &id);
    stopping(&mut e, &id, &token);
    e.launch_restart_stopped(&id, &token);
    e.launch_restart_failed(&id, &token, Text::bg_failed(), true, false);
    let s = e.session(LSID).unwrap();
    assert!(!s.rc);
    let evs = drain(&mut events);
    assert_eq!(
        notices(&evs, "launch.wake_failed"),
        [
            "Claude Code couldn't be resumed (claude --bg failed). The session was stopped and rc is off; continue it at the Mac with claude attach b3372839."
        ]
    );
    assert!(evs.iter().any(|b| matches!(
        b,
        EventBody::SessionDisconnected { reason, .. } if reason == "the session couldn't be resumed"
    )));
    assert!(e.take_launch_actions().is_empty());
    let r = lab_send(&mut e, LSID, "more");
    assert_eq!(r.code.as_deref(), Some("rc_off"));
    assert!(e.take_launch_actions().is_empty());
}

#[test]
fn a_wake_not_bound_back_in_time_turns_rc_off_and_stops_what_it_resumed() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let (mut e, id) = restarted(&lab, &dir.path().join("denrei.db"));
    let token = refused_and_waking(&mut e, &id);
    stopping(&mut e, &id, &token);
    e.launch_restart_stopped(&id, &token);
    e.launch_restart_resumed(&id, &token);
    assert_eq!(e.launch_restart_timeout(&id, &token), None);
    assert!(!e.session(LSID).unwrap().rc);
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Stop { short_id: Some(s), .. }] if s == "b3372839"
    ));
    // Its late marked prompt is blocked.
    let late = done(claude_hook(
        &mut e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": launch_prompt(&id), "prompt_id": "w9"}),
    ));
    assert_eq!(late.unwrap()["decision"], "block");
}

#[test]
fn a_timeout_while_the_resume_may_still_run_cleans_up_after_it() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let (mut e, id) = restarted(&lab, &dir.path().join("denrei.db"));
    let mut events = e.subscribe();
    let token = refused_and_waking(&mut e, &id);
    stopping(&mut e, &id, &token);
    e.launch_restart_stopped(&id, &token);
    // The 2 minutes are up while `claude --bg --resume` waits for a place, or runs.
    assert_eq!(e.launch_restart_timeout(&id, &token), None);
    assert!(!e.session(LSID).unwrap().rc);
    assert_eq!(
        notices(&drain(&mut events), "launch.wake_failed"),
        [
            "Claude Code couldn't be resumed (the session didn't come back within 2 minutes). The session was stopped and rc is off; continue it at the Mac with claude attach b3372839."
        ]
    );
    // Nothing is stopped before the runner says what it resumed, and it may resume no more.
    assert!(e.take_launch_actions().is_empty());
    assert!(!e.launch_restart_wanted(&id, &token));
    assert!(e.launches[&id].rec.stop_pending);
    // It resumed the session after all: that is stopped now.
    e.launch_restart_resumed(&id, &token);
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Stop { short_id: Some(s), .. }] if s == "b3372839"
    ));

    // Before the stop was let run: the session is as it was.
    let (mut e, id) = restarted(&lab, &dir.path().join("other.db"));
    let mut events = e.subscribe();
    let token = refused_and_waking(&mut e, &id);
    assert_eq!(e.launch_restart_timeout(&id, &token), None);
    assert!(e.session(LSID).unwrap().rc);
    assert_eq!(
        notices(&drain(&mut events), "launch.wake_failed"),
        [not_resumed("the session didn't come back within 2 minutes")]
    );
    assert!(!e.launch_restart_may_stop(&id, &token, Some(Activity::Idle)));
    assert!(e.take_launch_actions().is_empty());
    assert!(!e.launches[&id].rec.stop_pending);
}

#[test]
fn a_check_turn_no_hook_shows_running_is_settled() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let (mut e, id) = restarted(&lab, &dir.path().join("denrei.db"));
    let mut events = e.subscribe();
    let token = refused_and_waking(&mut e, &id);
    stopping(&mut e, &id, &token);
    bound_back(&mut e, &id, &token);
    assert_eq!(turn_of(&e, LSID), TurnState::Running);
    // The stopped process's end, late: it shows nothing of the check turn.
    assert_eq!(
        done(claude_hook(
            &mut e,
            UUID,
            "SessionEnd",
            json!({"reason": "other"})
        )),
        None
    );
    assert!(e.launches[&id].rebound_watch.is_some());
    // The 2 minutes from the start: the check turn is younger, so the timer waits on.
    assert!(e.launch_restart_timeout(&id, &token).is_some());
    // The hook client never got the answer, and blocked the prompt: no later hook comes.
    e.launches
        .get_mut(&id)
        .unwrap()
        .rebound_watch
        .as_mut()
        .unwrap()
        .at -= 3 * 60 * 1000;
    assert_eq!(e.launch_restart_timeout(&id, &token), None);
    assert_eq!(turn_of(&e, LSID), TurnState::Idle);
    assert_eq!(
        notices(&drain(&mut events), "launch.wake_failed"),
        [not_resumed("its turn didn't run")]
    );
    assert!(!e.launches[&id].rec.waking);
    // Waking it again would likely be in vain: the next instruction waits.
    let r = lab_send(&mut e, LSID, "next");
    assert!(r.ok, "{r:?}");
    assert!(e.take_launch_actions().is_empty());
}

#[test]
fn a_restart_of_the_daemon_before_the_stop_forgets_a_wake() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let id = {
        let (mut e, id) = restarted(&lab, &db);
        refused_and_waking(&mut e, &id);
        id
    };
    // Nothing was stopped: nothing to stop or to bind back.
    let (mut e, actions) = reopened(&lab, &db);
    assert!(actions.is_empty());
    assert!(!e.launches[&id].wake_left);
    let late = done(claude_hook(
        &mut e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": launch_prompt(&id), "prompt_id": "w9"}),
    ));
    assert_eq!(late.unwrap()["decision"], "block");
    refused_and_waking(&mut e, &id);
}

#[test]
fn a_restart_of_the_daemon_during_a_wake_keeps_the_session() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let id = {
        let (mut e, id) = restarted(&lab, &db);
        let token = refused_and_waking(&mut e, &id);
        stopping(&mut e, &id, &token);
        id
    };
    // `claude stop` ran as the daemon went away. Not a restart with new settings: the
    // session stays connected, and nothing is stopped.
    let (mut e, actions) = reopened(&lab, &db);
    assert!(actions.is_empty());
    assert!(e.launches[&id].wake_left);
    // The stopped process's end, heard by the new daemon, closes nothing.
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
    assert!(s.rc && s.status == SessionStatus::Active);
    // What the wake resumed binds back, and its check turn re-syncs the session.
    assert_eq!(
        done(claude_hook(
            &mut e,
            UUID,
            "UserPromptSubmit",
            json!({"prompt": launch_prompt(&id), "prompt_id": "w1"})
        )),
        confirmed()
    );
    assert!(!e.launches[&id].wake_left && e.launches[&id].rec.waking);
    let watch = match &e.take_launch_actions()[..] {
        [Action::WatchRestart { id: l, token }] if l == &id => token.clone(),
        other => panic!("expected a watch, got {other:?}"),
    };
    assert!(e.launch_restart_timeout(&id, &watch).is_some());
    let HookReply::StopWait(_) = claude_hook(
        &mut e,
        UUID,
        "Stop",
        json!({"last_assistant_message": "ready"}),
    ) else {
        panic!("expected a wait")
    };
    assert!(e.session(LSID).unwrap().synced);
    assert!(!e.launches[&id].rec.waking);
    // A later end of the session closes it as usual.
    done(claude_hook(
        &mut e,
        UUID,
        "SessionEnd",
        json!({"reason": "other"}),
    ));
    assert_ne!(
        e.session(LSID).map(|s| s.status),
        Some(SessionStatus::Active)
    );

    // Nothing was resumed: the next instruction wakes it again.
    let db = dir.path().join("other.db");
    let id = {
        let (mut e, id) = restarted(&lab, &db);
        let token = refused_and_waking(&mut e, &id);
        stopping(&mut e, &id, &token);
        id
    };
    let (mut e, _) = reopened(&lab, &db);
    done(claude_hook(
        &mut e,
        UUID,
        "SessionEnd",
        json!({"reason": "other"}),
    ));
    assert!(e.session(LSID).unwrap().rc);
    refused_and_waking(&mut e, &id);
}

#[test]
fn end_withdraws_a_wake() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let (mut e, id) = restarted(&lab, &dir.path().join("denrei.db"));
    let token = refused_and_waking(&mut e, &id);
    let r = e.command(
        "phone",
        &cmd(CommandOp::SessionEnd {
            s: Some(LSID.into()),
            launch: None,
        }),
    );
    assert!(r.ok, "{r:?}");
    let actions = e.take_launch_actions();
    assert!(matches!(&actions[..], [Action::Stop { .. }]), "{actions:?}");
    assert!(!e.launch_restart_may_stop(&id, &token, Some(Activity::Idle)));
    assert!(e.take_launch_actions().is_empty());
    assert_eq!(e.launches[&id].rec.state, LaunchState::Ended);
}

#[test]
fn a_stopping_turn_isnt_woken() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        bound_claude(&lab, &mut e, "go");
        // The prompt's turn runs; a device stops it, and the daemon restarts before the
        // stop is confirmed.
        claude_hook(
            &mut e,
            UUID,
            "Stop",
            json!({"last_assistant_message": "ready"}),
        );
        e.take_launch_actions();
        done(claude_hook(
            &mut e,
            UUID,
            "UserPromptSubmit",
            json!({"prompt": "work", "prompt_id": "p2"}),
        ));
        let r = e.command(
            "phone",
            &cmd(CommandOp::TurnStop {
                s: LSID.into(),
                generation: None,
            }),
        );
        assert!(r.ok, "{r:?}");
    }
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    e.take_launch_actions();
    assert_eq!(turn_of(&e, LSID), TurnState::Stopping);
    let r = lab_send(&mut e, LSID, "next");
    assert_eq!(r.code.as_deref(), Some("unsynced"));
    assert!(e.take_launch_actions().is_empty());
}

#[test]
fn a_settings_restart_doesnt_stop_a_turn_that_began_meanwhile() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = bound_claude(&lab, &mut e, "");
    claude_hook(
        &mut e,
        UUID,
        "Stop",
        json!({"last_assistant_message": "ready"}),
    );
    e.take_launch_actions();
    let mut events = e.subscribe();
    let r = e.command(
        "phone",
        &cmd(CommandOp::LaunchSettings {
            s: LSID.into(),
            model: Some("sonnet".into()),
            effort: None,
            mode: None,
        }),
    );
    assert!(r.ok, "{r:?}");
    let token = match &e.take_launch_actions()[..] {
        [
            Action::Restart {
                token, wake: false, ..
            },
        ] => token.clone(),
        other => panic!("expected a restart, got {other:?}"),
    };
    // A turn starts at the Mac before the runner gets to `claude stop`.
    done(claude_hook(
        &mut e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": "hello", "prompt_id": "p2"}),
    ));
    assert!(!e.launch_restart_may_stop(&id, &token, None));
    assert!(e.take_launch_actions().is_empty());
    assert_eq!(
        notices(&drain(&mut events), "launch.settings_failed").len(),
        1
    );
    assert!(e.session(LSID).unwrap().rc);
}

#[test]
fn a_wake_tried_again_after_a_restart_of_the_daemon_keeps_what_the_first_resumed() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let id = {
        let (mut e, id) = restarted(&lab, &db);
        let token = refused_and_waking(&mut e, &id);
        stopping(&mut e, &id, &token);
        id
    };
    let (mut e, _) = reopened(&lab, &db);
    let secret = e.launches[&id].rec.secret.clone();
    // Tried again (nothing may have been resumed), and refused: what the first wake stored
    // stays, and the old process's end closes nothing.
    let token = refused_and_waking(&mut e, &id);
    assert_eq!(e.launches[&id].rec.secret, secret);
    assert!(!e.launch_restart_may_stop(&id, &token, Some(Activity::Busy)));
    assert!(e.launches[&id].wake_left && e.launches[&id].rec.waking);
    assert_eq!(
        done(claude_hook(
            &mut e,
            UUID,
            "SessionEnd",
            json!({"reason": "other"})
        )),
        None
    );
    assert!(e.session(LSID).unwrap().status == SessionStatus::Active);
    // Tried again, and what the first wake resumed binds back during the check: the try is
    // withdrawn, and the session is bound back with the stored secret.
    let token = refused_and_waking(&mut e, &id);
    let cwd = e.launches[&id].rec.cwd.clone();
    assert_eq!(
        done(claude_hook(
            &mut e,
            UUID,
            "UserPromptSubmit",
            json!({"prompt": launch_prompt(&secret), "prompt_id": "w1", "cwd": cwd})
        )),
        confirmed()
    );
    assert!(!e.launch_restart_may_stop(&id, &token, Some(Activity::Idle)));
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::WatchRestart { .. }]
    ));
    assert!(e.session(LSID).unwrap().synced);
    assert_eq!(
        done(claude_hook(
            &mut e,
            UUID,
            "SessionEnd",
            json!({"reason": "other"})
        )),
        None
    );
    assert!(e.session(LSID).unwrap().status == SessionStatus::Active);
}

#[test]
fn a_restart_of_the_daemon_before_the_check_turn_ends_keeps_the_session() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let id = {
        let (mut e, id) = restarted(&lab, &db);
        let token = refused_and_waking(&mut e, &id);
        stopping(&mut e, &id, &token);
        e.launch_restart_stopped(&id, &token);
        e.launch_restart_resumed(&id, &token);
        assert_eq!(
            done(claude_hook(
                &mut e,
                UUID,
                "UserPromptSubmit",
                json!({"prompt": launch_prompt(&id), "prompt_id": "w1"})
            )),
            confirmed()
        );
        id
    };
    // The stopped process's end comes after the daemon restarted: it closes nothing.
    let (mut e, _) = reopened(&lab, &db);
    assert!(e.launches[&id].wake_left);
    assert_eq!(
        done(claude_hook(
            &mut e,
            UUID,
            "SessionEnd",
            json!({"reason": "other"})
        )),
        None
    );
    assert!(e.session(LSID).unwrap().status == SessionStatus::Active);
    // The check turn's `Stop` re-syncs the session: the wake is over.
    let HookReply::StopWait(_) = claude_hook(
        &mut e,
        UUID,
        "Stop",
        json!({"last_assistant_message": "ready", "prompt_id": "w1"}),
    ) else {
        panic!("expected a wait")
    };
    assert!(!e.launches[&id].wake_left && !e.launches[&id].rec.waking);
}

#[test]
fn a_stop_hook_whose_time_ran_out_shows_nothing_against_wakes() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let (mut e, id) = restarted(&lab, &dir.path().join("denrei.db"));
    let token = refused_and_waking(&mut e, &id);
    stopping(&mut e, &id, &token);
    bound_back(&mut e, &id, &token);
    let HookReply::StopWait(w) = claude_hook(
        &mut e,
        UUID,
        "Stop",
        json!({"last_assistant_message": "ready"}),
    ) else {
        panic!("expected a wait")
    };
    // It waited its whole time (`stop_wait`, however short): its hooks wait.
    e.stop_wait_ended(LSID, w.waiter, false);
    e.take_launch_actions();
    assert!(lab_send(&mut e, LSID, "first").ok);
    wake_of(&mut e, &id);
}

#[test]
fn a_session_claude_code_retired_while_its_stop_hook_waited_is_woken() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let (mut e, id) = restarted(&lab, &dir.path().join("denrei.db"));
    let token = refused_and_waking(&mut e, &id);
    stopping(&mut e, &id, &token);
    bound_back(&mut e, &id, &token);
    let HookReply::StopWait(w) = claude_hook(
        &mut e,
        UUID,
        "Stop",
        json!({"last_assistant_message": "ready"}),
    ) else {
        panic!("expected a wait")
    };
    // An hour later Claude Code retires the idle session: the hook's process goes away.
    if let Some(w) = e.sessions.get_mut(LSID).unwrap().waiter.as_mut() {
        w.since -= std::time::Duration::from_secs(61 * 60);
    }
    e.stop_wait_ended(LSID, w.waiter, true);
    assert!(!e.launches[&id].wake_fruitless && !e.launches[&id].wake_unproven);
    e.take_launch_actions();
    // Its hooks waited: the next instruction is queued and wakes it.
    let r = lab_send(&mut e, LSID, "next");
    assert!(r.ok, "{r:?}");
    assert_eq!(
        r.message.as_deref(),
        Some("queued; resuming the Claude session to deliver it if it is idle")
    );
    wake_of(&mut e, &id);
}
