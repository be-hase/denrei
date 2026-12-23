//! Side chats: what is asked of whom, what is kept, and what a restart leaves. The answers
//! are tested with the agents' fakes (`owned/tests/side.rs`, `owned/codex/tests/side.rs`).

use super::launching::*;
use super::*;
use crate::side::{Action, Ask, Exchange};
use denrei_proto::SideState;

const SIDE: &str = "5f0c1a3e-0000-4000-8000-000000000001";

fn ask(e: &mut Engine, sid: &str, side: &str, text: &str) -> CommandResult {
    e.command(
        "phone",
        &cmd(CommandOp::SideAsk {
            s: sid.into(),
            side: side.into(),
            text: text.into(),
        }),
    )
}

/// The last question the runner was given.
fn asked(e: &mut Engine) -> Ask {
    let last = e.take_side_actions().pop();
    let Some(Action::Ask(ask)) = last else {
        panic!("not asked: {last:?}")
    };
    ask
}

fn states(e: &Engine, sid: &str) -> Vec<(SideState, Option<String>)> {
    e.events_page(sid, 0)
        .into_iter()
        .filter_map(|ev| match ev.body {
            EventBody::SideUpdated { state, reason, .. } => Some((state, reason)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_question_needs_a_session_that_is_open_a_side_chat_and_a_text() {
    let mut e = engine();
    let code = |r: CommandResult| r.code.unwrap_or_default();
    assert_eq!(code(ask(&mut e, SID, SIDE, "why?")), "no_session");
    let _w = on_and_wait(&mut e);
    assert_eq!(code(ask(&mut e, SID, "", "why?")), "bad_request");
    assert_eq!(code(ask(&mut e, SID, "a side", "why?")), "bad_request");
    assert_eq!(code(ask(&mut e, SID, SIDE, " ")), "bad_request");
    let long = "a".repeat(8001);
    assert_eq!(code(ask(&mut e, SID, SIDE, &long)), "bad_request");
    assert!(states(&e, SID).is_empty());
    assert!(ask(&mut e, SID, SIDE, &long[1..]).ok);
    // The same command again is the same question.
    assert_eq!(states(&e, SID), [(SideState::Asking, None)]);
    assert_eq!(e.take_side_actions().len(), 1);
}

#[test]
fn a_conversation_at_the_mac_is_read_by_a_fork() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    bound_claude(&lab, &mut e, "go");
    let _ = claude_hook(
        &mut e,
        UUID,
        "Stop",
        json!({"last_assistant_message": "done"}),
    );
    e.take_owned_actions();
    // The daemon's process has it: that one is asked.
    assert!(ask(&mut e, LSID, SIDE, "one?").ok);
    let one = asked(&mut e);
    assert!(one.run.is_some());
    e.side_done(&one.command_id, Ok("yes".into()));
    // While it is asked, it isn't let go of for being idle; after that it is.
    assert!(ask(&mut e, LSID, SIDE, "two?").ok);
    let two = asked(&mut e);
    assert!(!e.owned_idle(LSID, two.run.unwrap()));
    e.side_done(&two.command_id, Ok("yes".into()));
    e.owned_mac(LSID, Some(crate::owned::mac::MacHold::TERMINAL));
    e.owned_exited(LSID, two.run.unwrap(), None);
    e.take_owned_actions();
    assert!(ask(&mut e, LSID, SIDE, "three?").ok);
    let three = asked(&mut e);
    assert_eq!((three.run, three.history.len()), (None, 2));
    assert!(e.take_owned_actions().is_empty(), "a process was started");
}

#[test]
fn a_restart_keeps_the_side_chats_and_ends_what_was_asked() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("d.db");
    let open = || Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    {
        let mut e = open();
        let _w = on_and_wait(&mut e);
        assert!(ask(&mut e, SID, SIDE, "where?").ok);
        let id = asked(&mut e).command_id;
        e.side_done(&id, Ok("in ghp_abcdefghijklmnopqrstuvwxyz0123".into()));
        assert!(ask(&mut e, SID, "cleared", "gone?").ok);
        let id = asked(&mut e).command_id;
        e.side_done(&id, Ok("gone".into()));
        let clear = cmd(CommandOp::SideClear {
            s: SID.into(),
            side: "cleared".into(),
        });
        assert!(e.command("phone", &clear).ok);
        assert!(ask(&mut e, SID, SIDE, "why?").ok);
    }
    let mut e = open();
    assert_eq!(
        states(&e, SID).last().unwrap(),
        &(
            SideState::Failed,
            Some(Text::daemon_restarted().english().to_owned())
        )
    );
    e.side_ask("next", SID, Some(SIDE), "and?");
    assert_eq!(
        asked(&mut e).history,
        [Exchange {
            question: "where?".into(),
            answer: "in [REDACTED]".into()
        }]
    );
    e.side_ask("other", SID, Some("cleared"), "and?");
    assert!(asked(&mut e).history.is_empty());
}

/// However a session ends, its side chats do with it, once.
#[test]
fn a_session_that_ends_in_any_way_ends_its_side_chats() {
    for how in ["rc off", "session end", "device"] {
        let mut e = engine();
        let _w = on_and_wait(&mut e);
        assert!(ask(&mut e, SID, SIDE, "why?").ok);
        let first = asked(&mut e).command_id;
        e.side_done(&first, Ok("so".into()));
        assert!(ask(&mut e, SID, SIDE, "and?").ok);
        e.take_side_actions();
        match how {
            "rc off" => {
                e.command("phone", &cmd(CommandOp::SessionRcOff { s: SID.into() }));
            }
            "session end" => {
                let _ = hook(&mut e, "SessionEnd", json!({}));
            }
            _ => {
                e.cli_end(Some(SID));
            }
        }
        assert_eq!(
            states(&e, SID).last().unwrap().0,
            SideState::Failed,
            "{how}"
        );
        let actions = e.take_side_actions();
        assert!(
            matches!(&actions[..], [Action::Cancel { .. }, Action::Over { .. }]),
            "{how}: {actions:?}"
        );
        // Nothing is left to end.
        e.maintenance();
        assert!(e.take_side_actions().is_empty(), "{how}");
    }
}

/// What a device without cursors gets of a session is so many events of its conversation: what
/// was said beside it comes on top.
#[test]
fn side_chats_dont_take_the_place_of_the_conversation_in_a_replay() {
    let mut e = engine();
    let _w = on_and_wait(&mut e);
    for i in 0..40 {
        e.owned_text(SID, &format!("text {i}"));
        assert!(ask(&mut e, SID, SIDE, "why?").ok);
        let id = asked(&mut e).command_id;
        e.side_done(&id, Ok("so".into()));
    }
    let hello: denrei_proto::Hello = serde_json::from_value(
        json!({"app": {"version": "t"}, "clock": 0, "want": {"history": 10}}),
    )
    .unwrap();
    let (_, replay, _) = e.welcome(&hello);
    let after = replay.iter().find(|(s, _)| s == SID).unwrap().1;
    let page = e.events_page(SID, after);
    let main = page
        .iter()
        .filter(|ev| !matches!(ev.body, EventBody::SideUpdated { .. }))
        .count();
    assert_eq!(main, 10);
    assert!(page.len() > 10);
}

/// A device that starts anew also gets the last questions asked before what it is sent of the
/// conversation, each with its answer, and none of a side chat that was cleared.
#[test]
fn a_replay_has_the_last_side_questions_from_before_it() {
    let mut e = engine();
    let _w = on_and_wait(&mut e);
    let one = |e: &mut Engine, side: &str, text: &str| {
        assert!(ask(e, SID, side, text).ok);
        let id = asked(e).command_id;
        e.side_done(&id, Ok(format!("{text} yes")));
    };
    one(&mut e, "cleared", "gone?");
    for i in 0..25 {
        one(&mut e, SIDE, &format!("q{i}"));
    }
    let clear = cmd(CommandOp::SideClear {
        s: SID.into(),
        side: "cleared".into(),
    });
    assert!(e.command("phone", &clear).ok);
    // Asked before what is replayed, and answered in it.
    assert!(ask(&mut e, SID, SIDE, "open?").ok);
    let open = asked(&mut e).command_id;
    for i in 0..15 {
        e.owned_text(SID, &format!("text {i}"));
    }
    e.side_done(&open, Ok("yes".into()));
    let hello = |v: Value| -> denrei_proto::Hello { serde_json::from_value(v).unwrap() };
    let new = hello(json!({"app": {"version": "t"}, "clock": 0, "want": {"history": 10}}));
    let (_, replay, _) = e.welcome(&new);
    let after = replay.iter().find(|(s, _)| s == SID).unwrap().1;
    let before = e.side_history(&new, &replay);
    assert!(before.iter().all(|ev| ev.seq <= after));
    assert!(before.windows(2).all(|w| w[0].seq < w[1].seq));
    let said: Vec<String> = before
        .into_iter()
        .filter_map(|ev| match ev.body {
            EventBody::SideUpdated {
                question, answer, ..
            } => question.or(answer),
            _ => None,
        })
        .collect();
    let mut want: Vec<String> = (6..25)
        .flat_map(|i| [format!("q{i}"), format!("q{i} yes")])
        .collect();
    want.push("open?".into());
    assert_eq!(said, want);
    let later = e.events_page(SID, after);
    assert!(later.iter().any(|ev| matches!(&ev.body,
        EventBody::SideUpdated { command_id, .. } if *command_id == open)));
    // One that goes on from where it was gets none of it, nor one that asks for no history.
    let known = hello(
        json!({"app": {"version": "t"}, "clock": 0, "want": {"history": 10},
        "resume": {"sessions": {SID: after}}}),
    );
    let (_, replay, _) = e.welcome(&known);
    assert!(e.side_history(&known, &replay).is_empty());
    let none = hello(json!({"app": {"version": "t"}, "clock": 0}));
    let (_, replay, _) = e.welcome(&none);
    assert!(e.side_history(&none, &replay).is_empty());
}
