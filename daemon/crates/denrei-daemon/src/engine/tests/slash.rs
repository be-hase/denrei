//! Slash commands from devices: an instruction that runs a command the agent invokes, the
//! built-ins the daemon runs (`/context`, `/usage` for any session, `/compact` for launched
//! ones, as a restart with the session's own settings). As in `launching.rs`, the agents'
//! commands are not run: the tests read the runner's actions and report back.

use super::launching::*;
use super::*;
use crate::launch::Action;
use crate::launch::slash::Output;
use crate::launch::slash::{Item, Lists};
use denrei_proto::PromptCommand;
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
                dir: None,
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
    // It names its command: two devices may have run the same one.
    assert!(evs.iter().any(|b| matches!(
        b,
        EventBody::Notice { code, command_id: Some(c), .. } if code == "command.failed" && c == "c2"
    )));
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
    } = e.take_launch_actions().remove(0);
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
    let crate::side::Action::Ask(ask) = e.take_side_actions().remove(0) else {
        panic!("not asked");
    };
    assert_eq!(
        (ask.conversation.as_str(), ask.question.as_str(), ask.run),
        ("s1", "which file?", None)
    );
    e.side_done(&ask.command_id, Ok("`config.rs`".into()));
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
fn codex_compacts_through_its_thread_in_turn() {
    let lab = Lab::new();
    let rollout = lab_rollout(&lab);
    let mut e = lab.engine(Config::default());
    codex_launch(&lab, &mut e, &rollout, "first");
    let HookReply::StopWait(w) = codex_hook(
        &mut e,
        &rollout,
        "Stop",
        json!({"stop_hook_active": false, "last_assistant_message": "done"}),
    ) else {
        panic!("expected a wait")
    };
    let mut events = e.subscribe();
    let r = builtin(&mut e, CSID, "compact", None);
    assert!(r.ok, "{r:?}");
    assert_eq!(r.message.as_deref(), Some("compacting"));
    // What comes after it waits for it, in the queue.
    assert!(lab_send(&mut e, CSID, "go on").ok);
    let StopPoll::Deliver(d) = e.stop_poll(CSID, w.waiter) else {
        panic!("expected a delivery")
    };
    assert!(d.compact && d.text == "$compact", "{d:?}");
    assert!(e.confirm_delivery(&d).is_some());
    e.owned_written(CSID, &d.command_id);
    e.owned_compacted(CSID, None, None);
    let reply = codex_hook(&mut e, &rollout, "Stop", json!({"stop_hook_active": false}));
    let HookReply::Deliver(next) = reply else {
        panic!("expected the next instruction")
    };
    assert!(!next.compact && next.text == "go on");
    assert!(e.take_launch_actions().is_empty());
    assert_eq!(
        notices(&drain(&mut events), "command.compacted"),
        ["Compacted the conversation."]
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
    assert_eq!(
        builtin(&mut e, CSID, "context", None).code.as_deref(),
        Some("bad_command")
    );
}
