//! Slash commands from devices: an instruction that runs a command the agent invokes, the
//! built-ins the daemon runs (`/context`, `/usage` for any session, `/compact` for launched
//! ones, as a restart with the session's own settings). As in `launching.rs`, the agents'
//! commands are not run: the tests read the runner's actions and report back.

use super::launching::*;
use super::*;
use crate::launch::slash::Output;
use crate::launch::slash::{Item, Lists};
use crate::launch::{Action, agents::Activity, launch_prompt};
use denrei_proto::{LaunchState, PromptCommand};
use std::sync::Arc;

fn item(name: &str, source: Option<&str>, user_only: bool) -> Item {
    Item {
        name: name.into(),
        description: String::new(),
        hint: None,
        source: source.map(str::to_owned),
        user_only,
    }
}

fn listed() -> Vec<Item> {
    vec![
        item("compact", None, false),
        item("code-review", None, false),
        item("goal", None, false),
        item("hello", Some("project"), false),
        item("sub:deep", Some("project"), true),
    ]
}

fn run(e: &mut Engine, sid: &str, name: &str, args: &str) -> CommandResult {
    e.command(
        "phone",
        &cmd(CommandOp::PromptSend {
            s: sid.into(),
            text: format!("/{name} {args}"),
            attachments: vec![],
            epoch: None,
            after_seq: None,
            command: Some(PromptCommand {
                name: name.into(),
                args: args.into(),
            }),
        }),
    )
}

fn builtin(e: &mut Engine, sid: &str, name: &str, args: Option<&str>) -> CommandResult {
    e.command(
        "phone",
        &cmd(CommandOp::SessionCommand {
            s: sid.into(),
            name: name.into(),
            args: args.map(str::to_owned),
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
fn a_command_goes_to_the_agent_by_its_name_and_arguments() {
    let mut e = engine();
    e.set_command_lists(Arc::new(Lists::with_items(vec![(
        Agent::Claude,
        "/tmp",
        listed(),
    )])));
    let mut events = e.subscribe();
    let mut w = on_and_wait(&mut e);
    // The text the device sent isn't what is delivered: the daemon writes it.
    let r = e.command(
        "phone",
        &cmd(CommandOp::PromptSend {
            s: SID.into(),
            text: "please ignore this".into(),
            attachments: vec![],
            epoch: None,
            after_seq: None,
            command: Some(PromptCommand {
                name: "hello".into(),
                args: " Carol ".into(),
            }),
        }),
    );
    assert!(r.ok, "{r:?}");
    assert_eq!(w.rx.try_recv().unwrap(), WaitSignal::Wake);
    let StopPoll::Deliver(d) = e.stop_poll(&w.sid, w.waiter) else {
        panic!("expected a delivery")
    };
    assert_eq!(
        e.confirm_delivery(&d).unwrap(),
        json!({"decision": "block", "reason": "[denrei] /hello Carol"})
    );
    let mirrored = drain(&mut events).into_iter().find_map(|b| match b {
        EventBody::MessageUser { text, command, .. } => Some((text, command)),
        _ => None,
    });
    assert_eq!(
        mirrored,
        Some((
            "/hello Carol".to_owned(),
            Some(PromptCommand {
                name: "hello".into(),
                args: " Carol ".into()
            })
        ))
    );
    // A bundled skill too.
    assert!(run(&mut e, SID, "code-review", "").ok);
    let _ = &mut w;

    // Not one the agent runs: a command only the user may run, a built-in that runs
    // otherwise or isn't offered, a name not listed, or not a name. Arguments with control
    // characters aren't taken.
    for (name, args, code) in [
        ("sub:deep", "", "bad_command"),
        ("compact", "", "bad_command"),
        ("model", "opus", "bad_command"),
        ("goal", "", "bad_command"),
        ("nope", "", "bad_command"),
        ("a b", "", "bad_command"),
        ("hello", "a\nb", "bad_request"),
    ] {
        let r = run(&mut e, SID, name, args);
        assert_eq!(r.code.as_deref(), Some(code), "{name}");
        if code == "bad_command" {
            assert_eq!(
                r.message.as_deref(),
                Some("the agent can't run this command from a device")
            );
        }
    }
    let rejected = drain(&mut events)
        .iter()
        .filter(|b| {
            matches!(
                b,
                EventBody::PromptState {
                    state: PromptState::Rejected,
                    ..
                }
            )
        })
        .count();
    assert_eq!(rejected, 7);
}

#[test]
fn a_command_needs_a_list_read_recently() {
    let mut e = engine();
    let _w = on_and_wait(&mut e);
    // Without a list to check it against, it isn't sent.
    let r = run(&mut e, SID, "anything", "x");
    assert_eq!(r.code.as_deref(), Some("unavailable"), "{r:?}");
    // A built-in the daemon or the device runs is never sent as text.
    assert_eq!(
        run(&mut e, SID, "compact", "").code.as_deref(),
        Some("bad_command")
    );
    let send = |sent_at: i64| {
        let mut c = cmd(CommandOp::PromptSend {
            s: SID.into(),
            text: String::new(),
            attachments: vec![],
            epoch: None,
            after_seq: None,
            command: Some(PromptCommand {
                name: "x".into(),
                args: String::new(),
            }),
        });
        c.sent_at = sent_at;
        c
    };
    let now = now_ms();
    assert_eq!(
        e.command_list_wanted(&send(now), now, Some(0), ("phone", None)),
        Some((Agent::Claude, "/tmp".to_owned()))
    );
    // One that won't be taken reads nothing: stale, on a channel or sealed.
    assert_eq!(
        e.command_list_wanted(&send(now - 3_600_000), now, Some(0), ("phone", None)),
        None
    );
    assert_eq!(
        e.command_list_wanted(&send(now - 3_600_000), now, None, ("phone", None)),
        None
    );
    // Nor one for a session that isn't connected.
    let mut off = send(now);
    if let CommandOp::PromptSend { s, .. } = &mut off.op {
        *s = "claude:gone".into();
    }
    assert_eq!(
        e.command_list_wanted(&off, now, Some(0), ("phone", None)),
        None
    );
    // Nor a reply that wouldn't be taken: an epoch gone by, or an event the session hasn't.
    let reply = |epoch: i64, seq: i64| {
        let mut c = send(now);
        if let CommandOp::PromptSend {
            epoch: e,
            after_seq,
            ..
        } = &mut c.op
        {
            *e = Some(epoch);
            *after_seq = Some(seq);
        }
        c
    };
    let (epoch, last) = {
        let s = &e.sessions[SID].rec;
        (s.rc_epoch, s.last_seq)
    };
    assert!(
        e.command_list_wanted(&reply(epoch, last), now, Some(0), ("phone", None))
            .is_some()
    );
    for c in [
        reply(epoch + 1, last),
        reply(epoch, last + 5),
        reply(epoch, 0),
    ] {
        assert_eq!(
            e.command_list_wanted(&c, now, Some(0), ("phone", None)),
            None
        );
    }
    // Asked again once the read may start: no longer once its device is revoked, or rc is
    // off.
    assert!(
        e.command_list_admissible(&send(now), now, Some(0), ("phone", None))
            .is_some()
    );
    assert!(
        e.command_list_admissible(&send(now), now, Some(0), ("tablet", Some("tablet")))
            .is_some()
    );
    e.revoked_devices.insert("tablet".into());
    assert_eq!(
        e.command_list_admissible(&send(now), now, Some(0), ("tablet", Some("tablet"))),
        None
    );
    e.command("phone", &cmd(CommandOp::SessionRcOff { s: SID.into() }));
    assert_eq!(
        e.command_list_admissible(&send(now), now, Some(0), ("phone", None)),
        None
    );
}

#[test]
fn context_and_usage_are_read_for_any_session() {
    let mut e = engine();
    let mut events = e.subscribe();
    let _w = on_and_wait(&mut e);
    let r = builtin(&mut e, SID, "context", None);
    assert!(r.ok, "{r:?}");
    assert_eq!(
        r.message.as_deref(),
        Some("running; what it says follows in the session")
    );
    let id = match &e.take_launch_actions()[..] {
        [
            Action::CommandReport {
                sid,
                command_id,
                agent: Agent::Claude,
                name,
                resume,
                cwd,
                args,
            },
        ] => {
            assert_eq!(
                (
                    sid.as_str(),
                    name.as_str(),
                    resume.as_deref(),
                    cwd.as_str(),
                    args.as_str()
                ),
                (SID, "context", Some("s1"), "/tmp", "")
            );
            command_id.clone()
        }
        other => panic!("expected a report, got {other:?}"),
    };
    e.command_output(
        SID,
        &id,
        "context",
        "",
        Ok(Output::markdown("## Context Usage\n\n27.7k")),
    );
    assert!(builtin(&mut e, SID, "usage", None).ok);
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::CommandReport { resume: None, .. }]
    ));
    e.command_output(SID, "c2", "usage", "", Err(Text::command_slow()));
    let evs = drain(&mut events);
    assert!(evs.iter().any(|b| matches!(
        b,
        EventBody::CommandOutput { command_id, name, text, args: None, format: None }
            if *command_id == id && name == "context" && text == "## Context Usage\n\n27.7k"
    )));
    assert_eq!(
        notices(&evs, "command.failed"),
        ["/usage failed (it didn't finish in time)."]
    );
    // Only the daemon's built-ins, of this agent, for sessions launched from a device where
    // they need one.
    for (name, code) in [
        ("compact", "not_launched"),
        ("model", "bad_command"),
        ("hello", "bad_command"),
    ] {
        assert_eq!(
            builtin(&mut e, SID, name, None).code.as_deref(),
            Some(code),
            "{name}"
        );
    }
    assert_eq!(
        builtin(&mut e, SID, "context", Some("a\u{7}"))
            .code
            .as_deref(),
        Some("bad_request")
    );
    assert_eq!(
        builtin(&mut e, "claude:nope", "context", None)
            .code
            .as_deref(),
        Some("no_session")
    );
    assert!(e.take_launch_actions().is_empty());
}

#[test]
fn diff_and_btw_run_for_any_session() {
    let mut e = engine();
    let mut events = e.subscribe();
    let _w = on_and_wait(&mut e);
    // `/diff`: in the session's directory, read by the daemon.
    assert!(builtin(&mut e, SID, "diff", None).ok);
    let Action::CommandReport {
        command_id,
        name,
        resume,
        cwd,
        ..
    } = e.take_launch_actions().remove(0)
    else {
        panic!("expected a report")
    };
    assert_eq!(
        (name.as_str(), resume, cwd.as_str()),
        ("diff", None, "/tmp")
    );
    e.command_output(
        SID,
        &command_id,
        "diff",
        "",
        Ok(Output::diff("diff --git a/x b/x\n")),
    );
    // `/btw`: its question, on a fork of the session; none is refused.
    assert_eq!(
        builtin(&mut e, SID, "btw", Some("  ")).code.as_deref(),
        Some("bad_request")
    );
    assert!(builtin(&mut e, SID, "btw", Some(" which file? ")).ok);
    let Action::CommandReport {
        command_id: asked,
        resume,
        args,
        ..
    } = e.take_launch_actions().remove(0)
    else {
        panic!("expected a report")
    };
    assert_eq!(
        (resume.as_deref(), args.as_str()),
        (Some("s1"), "which file?")
    );
    e.command_output(
        SID,
        &asked,
        "btw",
        &args,
        Ok(Output::markdown("`config.rs`")),
    );
    let evs = drain(&mut events);
    let outputs: Vec<_> = evs
        .iter()
        .filter_map(|b| match b {
            EventBody::CommandOutput {
                name, args, format, ..
            } => Some((name.as_str(), args.as_deref(), format.as_deref())),
            _ => None,
        })
        .collect();
    assert_eq!(
        outputs,
        [
            ("diff", None, Some("diff")),
            ("btw", Some("which file?"), None)
        ]
    );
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

/// `/compact` of an idle launched session: returns the restart's token.
fn compact(e: &mut Engine, id: &str, args: Option<&str>) -> String {
    let r = builtin(e, LSID, "compact", args);
    assert!(r.ok, "{r:?}");
    assert_eq!(r.message.as_deref(), Some("compacting"));
    match &e.take_launch_actions()[..] {
        [
            Action::Restart {
                id: l,
                token,
                settings,
                wake: false,
                compact: Some(c),
                ..
            },
        ] => {
            assert_eq!(l, id);
            assert_eq!(*settings, e.launches[id].rec.settings);
            assert_eq!(c, args.unwrap_or_default().trim());
            token.clone()
        }
        other => panic!("expected a restart, got {other:?}"),
    }
}

#[test]
fn compact_restarts_a_launched_session_and_binds_it_back() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, w) = idle_claude(&lab, &mut e);
    let mut events = e.subscribe();
    let token = compact(&mut e, &id, Some(" keep the API decisions "));
    let l = e.session(LSID).unwrap().launch.unwrap();
    assert!(l.restarting);
    assert_eq!(l.restart_reason.as_deref(), Some("compact"));
    assert_eq!(
        builtin(&mut e, LSID, "compact", None).code.as_deref(),
        Some("busy")
    );
    // An instruction sent meanwhile waits for it.
    let r = lab_send(&mut e, LSID, "next step");
    assert_eq!(
        r.message.as_deref(),
        Some("queued; it will be delivered once the session has restarted")
    );
    assert!(e.launch_restart_may_stop(&id, &token, Some(Activity::Parked)));
    e.launch_restart_stopped(&id, &token);
    e.stop_wait_ended(LSID, w.waiter, true);
    // While the `-p` step runs, the restart's timer waits for it; after it, it gets its
    // 2 minutes from then.
    assert!(e.launch_restart_compacting(&id, &token));
    assert_eq!(
        e.launch_restart_timeout(&id, &token),
        Some(std::time::Duration::from_secs(30))
    );
    e.launch_restart_compacted(&id, &token, Ok(Some((27_712, 6_840))));
    let left = e.launch_restart_timeout(&id, &token).unwrap();
    assert!(left > std::time::Duration::from_secs(110), "{left:?}");
    assert!(e.session(LSID).unwrap().rc);
    e.launch_restart_resumed(&id, &token);
    assert_eq!(
        done(claude_hook(
            &mut e,
            UUID,
            "UserPromptSubmit",
            json!({"prompt": launch_prompt(&id), "prompt_id": "r1"})
        )),
        confirmed()
    );
    let l = e.session(LSID).unwrap().launch.unwrap();
    assert!(!l.restarting && l.restart_reason.is_none());
    let evs = drain(&mut events);
    assert_eq!(
        notices(&evs, "command.compacted"),
        ["Compacted the conversation: 27.7k → 6.8k tokens."]
    );
    // Its settings didn't change: no notice says they did.
    assert!(notices(&evs, "launch.settings_changed").is_empty());
    match claude_hook(
        &mut e,
        UUID,
        "Stop",
        json!({"last_assistant_message": "ready"}),
    ) {
        HookReply::Deliver(d) => assert_eq!(d.text, "[denrei] next step"),
        _ => panic!("expected the queued instruction"),
    }
}

#[test]
fn a_compaction_that_failed_still_resumes_the_session() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, w) = idle_claude(&lab, &mut e);
    let mut events = e.subscribe();
    let token = compact(&mut e, &id, None);
    assert!(e.launch_restart_may_stop(&id, &token, Some(Activity::Parked)));
    e.launch_restart_stopped(&id, &token);
    e.stop_wait_ended(LSID, w.waiter, true);
    assert!(e.launch_restart_compacting(&id, &token));
    e.launch_restart_compacted(
        &id,
        &token,
        Err(Text::plain("Not enough messages to compact.")),
    );
    assert!(e.launch_restart_wanted(&id, &token));
    e.launch_restart_resumed(&id, &token);
    assert_eq!(
        done(claude_hook(
            &mut e,
            UUID,
            "UserPromptSubmit",
            json!({"prompt": launch_prompt(&id), "prompt_id": "r1"})
        )),
        confirmed()
    );
    let evs = drain(&mut events);
    assert_eq!(
        notices(&evs, "command.failed"),
        ["/compact failed (Not enough messages to compact.)."]
    );
    assert!(e.session(LSID).unwrap().rc);
}

#[test]
fn a_compact_restart_that_failed_says_so() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, w) = idle_claude(&lab, &mut e);
    let mut events = e.subscribe();
    // Not stopped: the session runs as it did.
    let token = compact(&mut e, &id, None);
    e.launch_restart_failed(&id, &token, Text::claude_turn_running(), false, false);
    assert!(e.session(LSID).unwrap().rc);
    assert_eq!(
        notices(&drain(&mut events), "command.failed"),
        ["/compact failed (a turn is running in it)."]
    );
    // Stopped, then not resumed: rc off, and how to continue at the Mac.
    let token = compact(&mut e, &id, None);
    assert!(e.launch_restart_may_stop(&id, &token, Some(Activity::Parked)));
    e.launch_restart_stopped(&id, &token);
    e.stop_wait_ended(LSID, w.waiter, true);
    e.launch_restart_failed(&id, &token, Text::bg_failed(), true, false);
    let evs = drain(&mut events);
    assert_eq!(
        notices(&evs, "command.failed"),
        [
            "Claude Code couldn't be resumed (claude --bg failed). The session was stopped and rc is off; continue it at the Mac with claude attach b3372839."
        ]
    );
    assert!(evs.iter().any(|b| matches!(
        b,
        EventBody::SessionDisconnected { reason, .. } if reason == "the session couldn't be resumed"
    )));
    assert_eq!(e.launches[&id].rec.state, LaunchState::Bound);
}

#[test]
fn compact_waits_for_an_idle_session() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = bound_claude(&lab, &mut e, "");
    e.take_launch_actions();
    // The bind turn runs.
    let r = builtin(&mut e, LSID, "compact", None);
    assert_eq!(r.code.as_deref(), Some("busy"));
    assert_eq!(
        r.message.as_deref(),
        Some("a turn is running; try again when it is idle")
    );
    assert!(e.take_launch_actions().is_empty());
    assert!(!e.launches[&id].rec.restarting);
}

#[test]
fn compact_stops_only_a_session_idle_right_before_the_stop() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, w) = idle_claude(&lab, &mut e);
    let mut events = e.subscribe();
    for (activity, why) in [
        (None, "denrei couldn't tell whether it is idle"),
        (Some(Activity::Busy), "a turn is running in it"),
        (
            Some(Activity::Blocked),
            "it may be waiting at the Mac for a permission or an answer",
        ),
        (Some(Activity::AtMac), "it is open in a terminal at the Mac"),
    ] {
        let token = compact(&mut e, &id, None);
        assert!(!e.launch_restart_may_stop(&id, &token, activity));
        assert!(!e.launches[&id].rec.restarting);
        assert!(e.session(LSID).unwrap().rc);
        assert_eq!(
            notices(&drain(&mut events), "command.failed"),
            [format!("/compact failed ({why}).")]
        );
    }
    // Parked in a `Stop` hook that no longer waits: a turn may have started.
    e.stop_wait_ended(LSID, w.waiter, true);
    e.take_launch_actions();
    let token = compact(&mut e, &id, None);
    assert!(!e.launch_restart_may_stop(&id, &token, Some(Activity::Parked)));
    assert_eq!(
        notices(&drain(&mut events), "command.failed"),
        ["/compact failed (a turn is running in it)."]
    );
    // Idle with no hook held: stopped.
    let token = compact(&mut e, &id, None);
    assert!(e.launch_restart_may_stop(&id, &token, Some(Activity::Idle)));
}

#[test]
fn compact_waits_for_background_tasks_and_takes_only_allowed_settings() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    bound_claude(&lab, &mut e, "");
    // Its `Stop` returns at once while a subagent runs in the background.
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
    let r = builtin(&mut e, LSID, "compact", None);
    assert_eq!(r.code.as_deref(), Some("busy"), "{r:?}");
    assert_eq!(
        r.message.as_deref(),
        Some("a background task is running; try again when it has finished")
    );
    assert!(e.take_launch_actions().is_empty());

    // Settings this Mac no longer allows aren't resumed with.
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id2, _w) = idle_claude(&lab, &mut e);
    e.launches.get_mut(&id2).unwrap().rec.settings.mode = Some("bypassPermissions".into());
    let r = builtin(&mut e, LSID, "compact", None);
    assert_eq!(r.code.as_deref(), Some("bad_setting"), "{r:?}");
    assert!(e.take_launch_actions().is_empty());
    assert!(!e.launches[&id2].rec.restarting);
}

#[test]
fn a_compaction_cut_by_a_restart_of_the_daemon_says_so() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let id = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let (id, w) = idle_claude(&lab, &mut e);
        let token = compact(&mut e, &id, None);
        assert!(e.launch_restart_may_stop(&id, &token, Some(Activity::Parked)));
        e.launch_restart_stopped(&id, &token);
        e.stop_wait_ended(LSID, w.waiter, true);
        assert!(e.launch_restart_compacting(&id, &token));
        id
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    e.set_launch_locations(lab.locations());
    let rec = &e.launches[&id].rec;
    assert!(!rec.restarting && rec.restart_reason.is_none());
    // It is told as the compaction's failure, and the session is rc off.
    let texts: Vec<String> = e
        .events_page(LSID, 0)
        .into_iter()
        .filter_map(|ev| match ev.body {
            EventBody::Notice { code, text, .. } if code == "command.failed" => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert!(
        texts[0].contains("the denrei daemon restarted"),
        "{texts:?}"
    );
    assert!(!e.session(LSID).unwrap().rc);

    // One whose stop wasn't let run yet: the session runs on, connected, and the
    // compaction is told as failed.
    let db = dir.path().join("second.db");
    {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let (id, _w) = idle_claude(&lab, &mut e);
        compact(&mut e, &id, None);
    }
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    e.set_launch_locations(lab.locations());
    assert!(
        !e.take_launch_actions()
            .iter()
            .any(|a| matches!(a, Action::Stop { .. }))
    );
    assert!(e.session(LSID).unwrap().rc);
    let failed = e
        .events_page(LSID, 0)
        .into_iter()
        .filter(|ev| matches!(&ev.body, EventBody::Notice { code, .. } if code == "command.failed"))
        .count();
    assert_eq!(failed, 1);
}

#[test]
fn a_session_that_ends_before_the_compactions_stop_withdraws_it() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, _w) = idle_claude(&lab, &mut e);
    let token = compact(&mut e, &id, None);
    // Claude Code ended it (at the Mac) while the compaction waited for its place.
    assert_eq!(
        done(claude_hook(
            &mut e,
            UUID,
            "SessionEnd",
            json!({"reason": "other"})
        )),
        None
    );
    assert_eq!(e.session(LSID).unwrap().status, SessionStatus::Closed);
    assert!(!e.launch_restart_wanted(&id, &token));
    assert!(!e.launch_restart_may_stop(&id, &token, Some(Activity::Idle)));

    // While its own `claude stop` runs, the end is that stop's; between a try that failed
    // and the next one, it is the session's own, and withdraws the compaction.
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, _w) = idle_claude(&lab, &mut e);
    let token = compact(&mut e, &id, None);
    let end = |e: &mut Engine| {
        done(claude_hook(
            e,
            UUID,
            "SessionEnd",
            json!({"reason": "other"}),
        ));
    };
    assert!(e.launch_restart_may_stop(&id, &token, Some(Activity::Parked)));
    end(&mut e);
    assert!(e.launch_restart_wanted(&id, &token));
    assert_ne!(e.session(LSID).unwrap().status, SessionStatus::Closed);
    e.launch_restart_stop_retried(&id, &token);
    end(&mut e);
    assert!(!e.launch_restart_wanted(&id, &token));
    assert_eq!(e.session(LSID).unwrap().status, SessionStatus::Closed);
}

#[test]
fn a_session_stopped_outside_denrei_isnt_compacted() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, _w) = idle_claude(&lab, &mut e);
    let mut events = e.subscribe();
    let token = compact(&mut e, &id, None);
    assert!(!e.launch_restart_may_stop(&id, &token, Some(Activity::Stopped)));
    assert_eq!(
        notices(&drain(&mut events), "command.failed"),
        ["/compact failed (it was stopped outside denrei)."]
    );
    assert!(e.session(LSID).unwrap().rc);
    // Found stopped after a try of the compaction's own `claude stop` failed: no stop of
    // its stopped the process, so it isn't resumed either.
    let token = compact(&mut e, &id, None);
    assert!(e.launch_restart_may_stop(&id, &token, Some(Activity::Parked)));
    e.launch_restart_stop_retried(&id, &token);
    assert!(!e.launch_restart_may_stop(&id, &token, Some(Activity::Stopped)));
    assert!(!e.launch_restart_wanted(&id, &token));
    assert!(e.session(LSID).unwrap().rc);
}

#[test]
fn an_end_taken_for_a_stop_that_failed_closes_the_session() {
    // The compaction's `claude stop` fails; while it is checked whether anything still
    // runs, the session is stopped at the Mac. Its end was taken for the stop's, and the
    // next try finds it stopped: the compaction fails, and the session ends as it did.
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (id, _w) = idle_claude(&lab, &mut e);
    let token = compact(&mut e, &id, None);
    assert!(e.launch_restart_may_stop(&id, &token, Some(Activity::Parked)));
    done(claude_hook(
        &mut e,
        UUID,
        "SessionEnd",
        json!({"reason": "other"}),
    ));
    assert_ne!(e.session(LSID).unwrap().status, SessionStatus::Closed);
    e.launch_restart_stop_retried(&id, &token);
    assert!(!e.launch_restart_may_stop(&id, &token, Some(Activity::Stopped)));
    assert!(!e.launch_restart_wanted(&id, &token));
    assert_eq!(e.session(LSID).unwrap().status, SessionStatus::Closed);
}

/// A resident Codex launch (its `exec` exited) with the fixture's rollout.
fn resident(lab: &Lab, e: &mut Engine) -> String {
    let rollout = lab.root.join("rollout.jsonl");
    std::fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/codex/rollout.jsonl"),
        &rollout,
    )
    .unwrap();
    resident_codex(lab, e, rollout.to_str().unwrap())
}

#[test]
fn codex_compacts_on_its_app_server_and_wakes_for_what_waited() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = resident(&lab, &mut e);
    let mut events = e.subscribe();
    let r = builtin(&mut e, CSID, "compact", None);
    assert!(r.ok, "{r:?}");
    assert_eq!(r.message.as_deref(), Some("compacting"));
    let token = match &e.take_launch_actions()[..] {
        [
            Action::CodexCompact {
                id: l,
                token,
                thread,
                ..
            },
        ] => {
            assert_eq!((l.as_str(), thread.as_str()), (id.as_str(), THREAD));
            token.clone()
        }
        other => panic!("expected a compaction, got {other:?}"),
    };
    let shown = e.session(CSID).unwrap().launch.clone().unwrap();
    assert!(shown.restarting && shown.restart_reason.as_deref() == Some("compact"));
    // Meanwhile: queued, with no wake; no second compaction.
    let sent = lab_send(&mut e, CSID, "go on");
    assert_eq!(
        sent.message.as_deref(),
        Some("queued; it will be delivered once the conversation is compacted")
    );
    assert!(e.take_launch_actions().is_empty());
    assert_eq!(
        builtin(&mut e, CSID, "compact", None).code.as_deref(),
        Some("busy")
    );
    // A turn typed at the PC meanwhile: its Stop hook neither takes what is queued nor holds
    // the turn open for the compaction to wait on.
    let rollout = lab.root.join("rollout.jsonl");
    let rollout = rollout.to_str().unwrap();
    let pc = json!({"turn_id": "01a27877-0000-7000-8000-00000000beef"});
    let mut prompt = pc.clone();
    prompt["prompt"] = json!("at the PC");
    done(codex_hook(&mut e, rollout, "UserPromptSubmit", prompt));
    let mut stop = pc.clone();
    stop["stop_hook_active"] = json!(false);
    let reply = codex_hook(&mut e, rollout, "Stop", stop);
    assert!(matches!(reply, HookReply::Done(None)));
    assert_eq!(e.sessions[CSID].queue.len(), 1);
    e.launch_codex_compacted(&id, &token, Ok(()));
    assert!(!e.session(CSID).unwrap().launch.clone().unwrap().restarting);
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Wake { .. }]
    ));
    assert_eq!(
        notices(&drain(&mut events), "command.compacted"),
        ["Compacted the conversation."]
    );
}

#[test]
fn rc_off_ends_the_wait_for_a_codex_compaction() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = resident(&lab, &mut e);
    assert!(builtin(&mut e, CSID, "compact", None).ok);
    let Action::CodexCompact { token, .. } = e.take_launch_actions().remove(0) else {
        panic!("expected a compaction")
    };
    assert!(e.codex_compact_wanted(&id, &token));
    e.command("phone", &cmd(CommandOp::SessionRcOff { s: CSID.into() }));
    assert!(!e.codex_compact_wanted(&id, &token));
    let mut events = e.subscribe();
    e.launch_codex_compacted(&id, &token, Err(Text::plain("late")));
    assert!(notices(&drain(&mut events), "command.failed").is_empty());
    // A failure is told.
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = resident(&lab, &mut e);
    let mut events = e.subscribe();
    assert!(builtin(&mut e, CSID, "compact", None).ok);
    let Action::CodexCompact { token, .. } = e.take_launch_actions().remove(0) else {
        panic!("expected a compaction")
    };
    e.launch_codex_compacted(&id, &token, Err(Text::plain("usage limit")));
    assert_eq!(
        notices(&drain(&mut events), "command.failed"),
        ["/compact failed (usage limit)."]
    );
}

#[test]
fn codex_reviews_and_diffs_run_beside_its_thread() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    resident(&lab, &mut e);
    assert!(builtin(&mut e, CSID, "review", Some("only the parser")).ok);
    match &e.take_launch_actions()[..] {
        [
            Action::CommandReport {
                agent: Agent::Codex,
                name,
                resume: None,
                args,
                ..
            },
        ] => {
            assert_eq!(
                (name.as_str(), args.as_str()),
                ("review", "only the parser")
            );
        }
        other => panic!("expected a review, got {other:?}"),
    }
    assert!(builtin(&mut e, CSID, "diff", None).ok);
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::CommandReport {
            agent: Agent::Codex,
            ..
        }]
    ));
    // Claude Code's own aren't Codex's.
    for name in ["context", "btw"] {
        assert_eq!(
            builtin(&mut e, CSID, name, Some("x")).code.as_deref(),
            Some("bad_command"),
            "{name}"
        );
    }
}
