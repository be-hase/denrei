//! The conversations devices started or resumed, as the Mac lists them, and letting one go
//! for a terminal there (`denrei resume`).

use super::launching::*;
use super::*;
use crate::owned::OwnedAction;

fn listed(e: &mut Engine, sid: &str) -> crate::engine::MacConversation {
    e.mac_conversations()
        .into_iter()
        .find(|c| c.session == sid)
        .expect("listed")
}

#[test]
fn a_claude_conversation_is_listed_and_let_go_for_the_mac() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    bound_claude(&lab, &mut e, "go");
    let run = e.launches.values().next().unwrap().run;
    e.take_owned_actions();
    let c = listed(&mut e, LSID);
    assert_eq!(c.id, UUID);
    assert_eq!(c.cwd, lab.repo);
    assert_eq!((c.held, c.busy), ("daemon", true));
    assert_eq!(c.title.as_deref(), Some("go"));

    // During a turn, nothing changes without an interrupt.
    let r = e.mac_release(UUID, false).unwrap();
    assert_eq!(r.state, "busy");
    assert!(r.command.is_none());
    assert!(e.take_owned_actions().is_empty());
    assert!(!e.launches.values().next().unwrap().release_after_turn);

    // With one, the turn stops and the process goes; free only once it is gone.
    let r = e.mac_release(LSID, true).unwrap();
    assert_eq!(r.state, "releasing");
    assert!(r.command.is_none() && r.program.is_none());
    assert!(matches!(
        e.take_owned_actions().as_slice(),
        [OwnedAction::Interrupt { .. }, OwnedAction::Close { .. }]
    ));
    assert_eq!(listed(&mut e, LSID).held, "releasing");
    e.owned_exited(LSID, run, None);
    let r = e.mac_release(LSID, false).unwrap();
    assert_eq!(r.state, "free");
    assert_eq!(r.cwd, lab.repo);
    assert_eq!(r.args, ["--resume", UUID]);
    assert_eq!(r.command, Some(format!("claude --resume {UUID}")));
    let c = listed(&mut e, LSID);
    assert_eq!((c.held, c.busy), ("released", false));
}

#[test]
fn a_conversation_opened_at_the_mac_is_listed_so_and_not_given() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    bound_claude(&lab, &mut e, "go");
    let run = e.launches.values().next().unwrap().run;
    assert!(e.mac_release(LSID, true).is_ok());
    e.owned_exited(LSID, run, None);
    assert_eq!(listed(&mut e, LSID).held, "released");
    // Opened in a terminal since: the list reads Claude Code's records again.
    let dir = lab.locations().claude.join("sessions");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("{}.json", std::process::id())),
        json!({"pid": std::process::id(), "sessionId": UUID}).to_string(),
    )
    .unwrap();
    assert_eq!(listed(&mut e, LSID).held, "mac");
    assert_eq!(e.session(LSID).unwrap().launch.unwrap().attach_hint, None);
    let r = e.mac_release(LSID, false).unwrap();
    assert_eq!(r.state, "mac");
    assert!(r.command.is_none());
}

#[test]
fn a_codex_thread_opens_at_any_time() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let rollout = lab_rollout(&lab);
    resident_codex(&lab, &mut e, &rollout);
    e.take_owned_actions();
    let c = listed(&mut e, CSID);
    assert_eq!((c.held, c.id.as_str()), ("shared", THREAD));
    let r = e.mac_release(THREAD, false).unwrap();
    assert_eq!(r.state, "free");
    assert_eq!(r.command, Some(format!("codex resume {THREAD}")));
    // Nothing is let go of.
    assert!(e.take_owned_actions().is_empty());
}

#[test]
fn only_conversations_the_daemon_runs_are_given() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    assert!(e.mac_conversations().is_empty());
    assert!(e.mac_release(UUID, false).is_err());
}
