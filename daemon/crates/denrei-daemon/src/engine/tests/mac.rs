//! The conversations devices started or resumed, as the Mac lists them, and handing one to
//! a terminal there (`denrei resume`).

use super::launching::*;
use super::*;
use crate::owned::OwnedAction;

fn listed(e: &mut Engine, sid: &str) -> crate::engine::MacConversation {
    e.mac_conversations()
        .unwrap()
        .into_iter()
        .find(|c| c.session == sid)
        .expect("listed")
}

fn opens(actions: &[OwnedAction]) -> usize {
    actions
        .iter()
        .filter(|a| matches!(a, OwnedAction::Open(_)))
        .count()
}

/// A bound Claude launch whose first turn runs; returns its run.
fn running(lab: &Lab, e: &mut Engine) -> u64 {
    bound_claude(lab, e, "go");
    let run = e.launches.values().next().unwrap().run;
    e.take_owned_actions();
    run
}

#[test]
fn a_claude_conversation_is_listed_and_handed_to_a_terminal() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let run = running(&lab, &mut e);
    let c = listed(&mut e, LSID);
    assert_eq!(c.id, UUID);
    assert_eq!(c.cwd, lab.repo);
    assert_eq!((c.held, c.busy, c.handoff), ("daemon", true, false));
    assert_eq!(c.title.as_deref(), Some("go"));

    // During a turn, nothing changes without an interrupt of that turn.
    let r = e.mac_release(UUID, None).unwrap();
    assert_eq!(r.state, "busy");
    let turn = r.turn.unwrap();
    assert!(r.command.is_none());
    assert_eq!(e.mac_release(UUID, Some(turn + 1)).unwrap().state, "busy");
    assert!(e.take_owned_actions().is_empty());
    assert!(!e.launches.values().next().unwrap().release_after_turn);

    // Interrupted: the turn stops and the process goes; free only once it is gone.
    let r = e.mac_release(LSID, Some(turn)).unwrap();
    assert_eq!(r.state, "releasing");
    assert!(r.command.is_none() && r.program.is_none());
    assert!(matches!(
        e.take_owned_actions().as_slice(),
        [OwnedAction::Interrupt { .. }, OwnedAction::Close { .. }]
    ));
    assert_eq!(e.mac_handoff_poll(LSID).unwrap().state, "releasing");
    // Kept for the terminal: an instruction meanwhile waits, and a second hand-off is
    // refused.
    let sent = lab_send(&mut e, LSID, "from the phone");
    assert!(sent.ok, "{sent:?}");
    assert!(e.mac_release(LSID, None).is_err());
    e.owned_exited(LSID, run, None);
    assert_eq!(opens(&e.take_owned_actions()), 0);
    let r = e.mac_handoff_poll(LSID).unwrap();
    assert_eq!(r.state, "free");
    assert_eq!(r.cwd, lab.repo);
    assert_eq!(r.args, ["--resume", UUID]);
    assert_eq!(r.command, Some(format!("claude --resume {UUID}")));
    // The daemon's own Claude directory, named only when it isn't the default.
    let loc = lab.locations();
    let default = loc.claude == loc.home.join(".claude");
    assert_eq!(r.env["CLAUDE_CONFIG_DIR"].is_none(), default, "{:?}", r.env);
    let c = listed(&mut e, LSID);
    assert_eq!((c.held, c.busy, c.handoff), ("released", false, true));

    // The terminal's process shows up: the conversation is the Mac's, and what waited
    // waits until it is closed there.
    e.owned_mac(LSID, true);
    let c = listed(&mut e, LSID);
    assert_eq!((c.held, c.handoff), ("mac", false));
    assert_eq!(e.session(LSID).unwrap().queue, 1);
    assert_eq!(opens(&e.take_owned_actions()), 0);
    e.owned_mac(LSID, false);
    assert_eq!(opens(&e.take_owned_actions()), 1);
    assert_eq!(e.session(LSID).unwrap().queue, 1);
}

#[test]
fn a_hand_off_no_terminal_takes_up_expires() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let run = running(&lab, &mut e);
    let turn = e.mac_release(LSID, None).unwrap().turn;
    assert!(e.mac_release(LSID, turn).is_ok());
    e.owned_exited(LSID, run, None);
    assert_eq!(e.mac_handoff_poll(LSID).unwrap().state, "free");
    // No terminal takes it up: once the hand-off expires, the instruction that waited
    // starts the process.
    assert!(lab_send(&mut e, LSID, "still there?").ok);
    assert_eq!(opens(&e.take_owned_actions()), 0);
    e.mac_handoffs.get_mut(LSID).unwrap().until = std::time::Instant::now();
    e.mac_handoffs_expire();
    assert_eq!(opens(&e.take_owned_actions()), 1);
    // Taken up again by the device: a poll of the old hand-off says so.
    assert_eq!(e.mac_handoff_poll(LSID).unwrap().state, "superseded");
}

#[test]
fn a_conversation_opened_at_the_mac_is_listed_so_and_not_given() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let run = running(&lab, &mut e);
    let turn = e.mac_release(LSID, None).unwrap().turn;
    assert!(e.mac_release(LSID, turn).is_ok());
    e.owned_exited(LSID, run, None);
    e.mac_handoff_cancel(LSID);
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
    let r = e.mac_release(LSID, None).unwrap();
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
    let r = e.mac_release(THREAD, None).unwrap();
    assert_eq!(r.state, "free");
    assert_eq!(r.command, Some(format!("codex resume {THREAD}")));
    assert!(r.env.contains_key("CODEX_HOME"));
    // Nothing is let go of, and nothing is kept for the terminal.
    assert!(e.take_owned_actions().is_empty());
    assert_eq!(e.mac_release(THREAD, None).unwrap().state, "free");
}

#[test]
fn only_conversations_the_daemon_runs_are_given() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    assert!(e.mac_conversations().unwrap().is_empty());
    assert!(e.mac_release(UUID, None).is_err());
}
