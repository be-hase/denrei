//! The conversations devices started or resumed, as the Mac lists them, and handing one to
//! a terminal there (`denrei resume`).

use super::launching::*;
use super::*;
use crate::owned::OwnedAction;
use crate::owned::mac::MacHold;

// What `control` does: what the Mac's requests need is read off the lock first.
fn list(e: &mut Engine) -> Result<Vec<crate::engine::MacConversation>, String> {
    let seen = e.mac_scan().read();
    let titles = e
        .mac_untitled()
        .read(Instant::now() + Duration::from_secs(60));
    e.mac_conversations(&seen, titles)
}

fn release(
    e: &mut Engine,
    key: &str,
    interrupt: Option<i64>,
    holder: Option<(u32, String)>,
) -> Result<crate::engine::MacRelease, String> {
    release_with(e, key, interrupt, &["b1"], holder)
}

fn release_with(
    e: &mut Engine,
    key: &str,
    interrupt: Option<i64>,
    background: &[&str],
    holder: Option<(u32, String)>,
) -> Result<crate::engine::MacRelease, String> {
    let seen = e.mac_scan().read();
    let interrupt = interrupt.map(|turn| crate::engine::Interrupt {
        turn,
        background: background.iter().map(|t| t.to_string()).collect(),
    });
    e.mac_release(key, interrupt, holder, &seen)
}

fn poll(e: &mut Engine, sid: &str) -> Result<crate::engine::MacRelease, String> {
    let seen = e.mac_scan().read();
    e.mac_handoff_poll(sid, &seen)
}

fn listed(e: &mut Engine, sid: &str) -> crate::engine::MacConversation {
    list(e)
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
fn a_conversation_without_a_title_is_listed_with_its_transcripts() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    bound_claude(&lab, &mut e, "");
    // Launched without an instruction: no title, and no transcript to read one in.
    assert_eq!(e.session(LSID).unwrap().title, None);
    assert_eq!(listed(&mut e, LSID).title, None);
    // One an earlier version of denrei named after its directory counts as none: what its
    // transcript has is shown, masked.
    e.sessions.get_mut(LSID).unwrap().rec.title = Some("repo".into());
    assert_eq!(listed(&mut e, LSID).title, None);
    let path = lab.root.join(format!("claude/projects/p0/{UUID}.jsonl"));
    let key = "sk-abcdefghijklmnopqrstuvwxyz012345";
    std::fs::write(
        &path,
        format!(
            "{}\n{}\n",
            json!({"type": "custom-title", "customTitle": "repo"}),
            json!({"type": "user", "cwd": lab.repo, "message": {"content": format!("Use {key}")}})
        ),
    )
    .unwrap();
    e.sessions.get_mut(LSID).unwrap().rec.transcript_path =
        Some(path.to_string_lossy().into_owned());
    let title = listed(&mut e, LSID).title.unwrap();
    assert!(title.starts_with("Use [REDACTED"), "{title}");
    // Out of time for the titles: listed without, and nothing else is lost.
    let titles = e.mac_untitled().read(Instant::now());
    let seen = e.mac_scan().read();
    let untitled = e.mac_conversations(&seen, titles).unwrap();
    assert_eq!((untitled.len(), &untitled[0].title), (1, &None));
    // Claude Code reporting that name again changes no title.
    e.sessions.get_mut(LSID).unwrap().rec.title = Some("Fix it".into());
    e.owned_title(LSID, "repo");
    assert_eq!(listed(&mut e, LSID).title.as_deref(), Some("Fix it"));
}

#[test]
fn a_conversation_nothing_was_said_in_isnt_handed_to_a_terminal() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    start_claude(&lab, &mut e, "");
    let run = opened(&mut e).run;
    let HookReply::StopWait(w) = started(&mut e, LSID, run) else {
        panic!("expected a wait")
    };
    let c = listed(&mut e, LSID);
    assert!(c.empty && !c.busy);
    let r = release(&mut e, LSID, None, None).unwrap();
    assert_eq!((r.state, r.command), ("empty", None));
    assert!(r.message.unwrap().contains("first prompt"));
    // Nothing was let go of, and it takes its first prompt as before.
    assert_eq!(listed(&mut e, LSID).held, "daemon");
    assert!(e.take_owned_actions().is_empty());
    assert!(lab_send(&mut e, LSID, "go").ok);
    let StopPoll::Deliver(d) = e.stop_poll(LSID, w.waiter) else {
        panic!("expected the instruction")
    };
    assert!(e.confirm_delivery(&d));
    // Given, and not begun: an interrupt of that turn finds nothing to open either.
    let r = release(&mut e, LSID, None, None).unwrap();
    assert_eq!(r.state, "busy");
    assert_eq!(release(&mut e, LSID, r.turn, None).unwrap().state, "empty");
    assert_eq!(turn_of(&e, LSID), TurnState::Running);
    e.owned_init(LSID, run, None, Some("default"));
    assert!(!listed(&mut e, LSID).empty);
    let r = release(&mut e, LSID, r.turn, None).unwrap();
    assert_eq!(r.state, "releasing");
    // Let go of when idle and still empty: the same.
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    start_claude(&lab, &mut e, "");
    let run = opened(&mut e).run;
    started(&mut e, LSID, run);
    assert!(e.owned_idle(LSID, run));
    e.owned_exited(LSID, run, None);
    assert_eq!(listed(&mut e, LSID).held, "released");
    assert_eq!(release(&mut e, LSID, None, None).unwrap().state, "empty");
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
    let r = release(&mut e, UUID, None, None).unwrap();
    assert_eq!(r.state, "busy");
    let turn = r.turn.unwrap();
    assert!(r.command.is_none());
    assert_eq!(
        release(&mut e, UUID, Some(turn + 1), None).unwrap().state,
        "busy"
    );
    assert!(e.take_owned_actions().is_empty());
    assert!(!e.launches.values().next().unwrap().release_after_turn);

    // Interrupted: the turn stops and the process goes; free only once it is gone.
    let r = release(&mut e, LSID, Some(turn), None).unwrap();
    assert_eq!(r.state, "releasing");
    assert!(r.command.is_none() && r.program.is_none());
    assert!(matches!(
        e.take_owned_actions().as_slice(),
        [OwnedAction::Interrupt { .. }, OwnedAction::Close { .. }]
    ));
    assert_eq!(poll(&mut e, LSID).unwrap().state, "releasing");
    // Kept for the terminal: an instruction meanwhile waits, and a second hand-off is
    // refused.
    let sent = lab_send(&mut e, LSID, "from the phone");
    assert!(sent.ok, "{sent:?}");
    assert!(release(&mut e, LSID, None, None).is_err());
    e.owned_exited(LSID, run, None);
    assert_eq!(opens(&e.take_owned_actions()), 0);
    let r = poll(&mut e, LSID).unwrap();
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
    e.owned_mac(LSID, Some(MacHold::TERMINAL));
    let c = listed(&mut e, LSID);
    assert_eq!((c.held, c.handoff), ("mac", false));
    assert_eq!(e.session(LSID).unwrap().queue, 1);
    assert_eq!(opens(&e.take_owned_actions()), 0);
    e.owned_mac(LSID, None);
    assert_eq!(opens(&e.take_owned_actions()), 1);
    assert_eq!(e.session(LSID).unwrap().queue, 1);
}

#[test]
fn a_hand_off_no_terminal_takes_up_expires() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let run = running(&lab, &mut e);
    let turn = release(&mut e, LSID, None, None).unwrap().turn;
    assert!(release(&mut e, LSID, turn, None).is_ok());
    e.owned_exited(LSID, run, None);
    assert_eq!(poll(&mut e, LSID).unwrap().state, "free");
    // No terminal takes it up: once the hand-off expires, the instruction that waited
    // starts the process.
    assert!(lab_send(&mut e, LSID, "still there?").ok);
    assert_eq!(opens(&e.take_owned_actions()), 0);
    e.mac_handoffs.get_mut(LSID).unwrap().until = std::time::Instant::now();
    e.mac_handoffs_expire();
    assert_eq!(opens(&e.take_owned_actions()), 1);
    // Taken up again by the device: a poll of the old hand-off says so.
    assert_eq!(poll(&mut e, LSID).unwrap().state, "superseded");
}

#[test]
fn a_hand_off_is_kept_while_the_process_that_asked_for_it_lives() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let run = running(&lab, &mut e);
    let turn = release(&mut e, LSID, None, None).unwrap().turn;
    // The asking process (`denrei resume`, then the agent in its place).
    let holder = (std::process::id(), "1.000001".to_owned());
    assert!(release(&mut e, LSID, turn, Some(holder.clone())).is_ok());
    e.owned_exited(LSID, run, None);
    assert_eq!(poll(&mut e, LSID).unwrap().state, "free");
    assert!(lab_send(&mut e, LSID, "still there?").ok);
    // However slow the agent is to say it has the conversation open, its time doesn't
    // run out while that process lives.
    e.mac_handoffs.get_mut(LSID).unwrap().until = std::time::Instant::now();
    e.mac_handoffs_expire();
    assert_eq!(opens(&e.take_owned_actions()), 0);
    assert!(listed(&mut e, LSID).handoff);
    assert_eq!(
        e.mac_handoff_holders(),
        [(LSID.to_owned(), holder.0, holder.1.clone())]
    );
    // Another process's end changes nothing; once it is gone, what waited goes on.
    e.mac_handoff_gone(LSID, holder.0 + 1);
    assert_eq!(opens(&e.take_owned_actions()), 0);
    e.mac_handoff_gone(LSID, holder.0);
    assert_eq!(opens(&e.take_owned_actions()), 1);
    assert!(e.mac_handoff_holders().is_empty());
}

#[test]
fn a_hand_off_kept_for_a_process_outlasts_a_terminal_seen_open() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let run = running(&lab, &mut e);
    let turn = release(&mut e, LSID, None, None).unwrap().turn;
    let holder = (std::process::id(), "1.000001".to_owned());
    assert!(release(&mut e, LSID, turn, Some(holder.clone())).is_ok());
    e.owned_exited(LSID, run, None);
    assert!(lab_send(&mut e, LSID, "after the terminal").ok);
    // Seen open at the Mac, and closed again: the process seen may not have been the
    // agent the conversation was handed to, which may still write it.
    e.owned_mac(LSID, Some(MacHold::TERMINAL));
    assert!(listed(&mut e, LSID).handoff);
    e.owned_mac(LSID, None);
    assert_eq!(opens(&e.take_owned_actions()), 0);
    // Gone: what waited goes on.
    e.mac_handoff_gone(LSID, holder.0);
    assert_eq!(opens(&e.take_owned_actions()), 1);
}

#[test]
fn a_hand_off_is_over_once_its_process_has_the_conversation_open() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let run = running(&lab, &mut e);
    let turn = release(&mut e, LSID, None, None).unwrap().turn;
    // A wrapper: it stays when Claude Code, its child, has the conversation open.
    let holder = (std::process::id(), "1.000001".to_owned());
    assert!(release(&mut e, LSID, turn, Some(holder.clone())).is_ok());
    e.owned_exited(LSID, run, None);
    assert!(lab_send(&mut e, LSID, "after the terminal").ok);
    e.owned_mac(LSID, Some(MacHold::TERMINAL));
    // Another process's record changes nothing; the holder's (or its child's) ends it.
    e.mac_handoff_taken(LSID, holder.0 + 1);
    assert!(listed(&mut e, LSID).handoff);
    e.mac_handoff_taken(LSID, holder.0);
    assert!(!listed(&mut e, LSID).handoff);
    assert!(e.mac_handoff_holders().is_empty());
    // The Mac's now: what waited goes on once it is closed there, the wrapper alive or not.
    assert_eq!(opens(&e.take_owned_actions()), 0);
    e.owned_mac(LSID, None);
    assert_eq!(opens(&e.take_owned_actions()), 1);
}

#[test]
fn a_hand_off_kept_for_a_time_ends_when_a_terminal_is_seen_open() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let run = running(&lab, &mut e);
    let turn = release(&mut e, LSID, None, None).unwrap().turn;
    assert!(release(&mut e, LSID, turn, None).is_ok());
    e.owned_exited(LSID, run, None);
    e.owned_mac(LSID, Some(MacHold::TERMINAL));
    assert!(!listed(&mut e, LSID).handoff);
}

#[test]
fn a_start_is_checked_again_right_before_it_happens() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let run = running(&lab, &mut e);
    assert!(e.owned_start_due(LSID, run));
    assert!(!e.owned_start_due(LSID, run + 1));
    let turn = release(&mut e, LSID, None, None).unwrap().turn;
    assert!(release(&mut e, LSID, turn, Some((std::process::id(), "1.0".into()))).is_ok());
    // Let go of, and kept for a terminal: nothing of the daemon's starts.
    assert!(!e.owned_start_due(LSID, run));
    e.owned_exited(LSID, run, None);
    assert!(lab_send(&mut e, LSID, "wait").ok);
    assert!(!e.owned_start_due(LSID, run));
    // Over: the instruction's run starts, and is due until something takes it back.
    e.mac_handoff_gone(LSID, std::process::id());
    let next = e.launches.values().next().unwrap().run;
    assert!(next > run && e.owned_start_due(LSID, next));
    e.owned_mac(LSID, Some(MacHold::TERMINAL));
    assert!(
        !e.owned_start_due(LSID, next),
        "the conversation was opened at the Mac meanwhile"
    );
}

#[test]
fn a_conversation_opened_at_the_mac_is_listed_so_and_not_given() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let run = running(&lab, &mut e);
    let turn = release(&mut e, LSID, None, None).unwrap().turn;
    assert!(release(&mut e, LSID, turn, None).is_ok());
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
    let r = release(&mut e, LSID, None, None).unwrap();
    assert_eq!(r.state, "mac");
    assert!(r.command.is_none());
}

#[test]
fn what_the_macs_requests_read_is_read_before_they_are_handled() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let run = running(&lab, &mut e);
    let turn = release(&mut e, LSID, None, None).unwrap().turn;
    assert!(release(&mut e, LSID, turn, None).is_ok());
    e.owned_exited(LSID, run, None);
    e.mac_handoff_cancel(LSID);
    // The records as read off the lock say a terminal has it open (no file says so now):
    // that is what the request goes by.
    let seen = crate::engine::MacSeen {
        records: Some(vec![crate::owned::mac::Live {
            pid: std::process::id(),
            conversation: Some(UUID.into()),
            ..Default::default()
        }]),
        claude: Some("/opt/claude".into()),
        codex: None,
    };
    let list = e.mac_conversations(&seen, Default::default()).unwrap();
    assert_eq!(list[0].held, "mac");
    assert_eq!(list[0].program.as_deref(), Some("/opt/claude"));
    // Records that couldn't be read: not shown free.
    e.owned_mac(LSID, None);
    let unread = crate::engine::MacSeen::default();
    assert_eq!(
        e.mac_conversations(&unread, Default::default()).unwrap()[0].held,
        "releasing"
    );
    assert_eq!(
        e.mac_release(LSID, None, None, &unread).unwrap().state,
        "releasing"
    );
}

#[test]
fn a_codex_thread_opens_at_any_time() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let rollout = lab_rollout(&lab);
    resident_codex(&lab, &mut e, &rollout);
    e.take_owned_actions();
    // But for one no turn ran in: Codex has nothing of it to open.
    assert!(listed(&mut e, CSID).empty);
    let r = release(&mut e, THREAD, None, None).unwrap();
    assert_eq!((r.state, r.command), ("empty", None));
    e.codex_ran(CSID);
    let c = listed(&mut e, CSID);
    assert_eq!((c.held, c.id.as_str()), ("shared", THREAD));
    assert!(!c.empty);
    let r = release(&mut e, THREAD, None, None).unwrap();
    assert_eq!(r.state, "free");
    assert_eq!(r.command, Some(format!("codex resume {THREAD}")));
    assert!(r.env.contains_key("CODEX_HOME"));
    // Nothing is let go of, and nothing is kept for the terminal.
    assert!(e.take_owned_actions().is_empty());
    assert_eq!(release(&mut e, THREAD, None, None).unwrap().state, "free");
}

#[test]
fn only_conversations_the_daemon_runs_are_given() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    assert!(list(&mut e).unwrap().is_empty());
    assert!(release(&mut e, UUID, None, None).is_err());
}

/// What a driver lists of a process: a command in the background, and a schedule.
fn background() -> Value {
    json!({"background_tasks": [
        {"id": "b1", "type": "shell", "status": "running", "description": "npm run dev"},
        {"id": "c1", "type": "schedule", "status": "running", "description": "check the CI"},
    ]})
}

#[test]
fn what_runs_in_the_background_is_asked_about_before_a_hand_off() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    super::owned::idle_owned(&lab, &mut e);
    let run = e.launches.values().next().unwrap().run;
    e.owned_background(LSID, run, &background());
    e.take_owned_actions();
    let c = listed(&mut e, LSID);
    assert_eq!((c.busy, c.scheduled), (false, true));
    assert_eq!(c.background, ["npm run dev"]);
    let r = release(&mut e, LSID, None, None).unwrap();
    assert_eq!((r.state, r.turn_runs), ("busy", false));
    assert_eq!(r.background, ["npm run dev"]);
    // Begun since the user was asked: asked about again.
    let again = release_with(&mut e, LSID, r.turn, &["b0"], None).unwrap();
    assert_eq!(again.state, "busy");
    assert!(e.take_owned_actions().is_empty());
    let r = release(&mut e, LSID, r.turn, None).unwrap();
    assert_eq!(r.state, "releasing");
    // A schedule alone goes on in the terminal: nothing to ask.
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    super::owned::idle_owned(&lab, &mut e);
    let run = e.launches.values().next().unwrap().run;
    let mut list = background();
    list["background_tasks"].as_array_mut().unwrap().remove(0);
    e.owned_background(LSID, run, &list);
    let r = release(&mut e, LSID, None, None).unwrap();
    assert_eq!(r.state, "releasing");
}

#[test]
fn what_waits_goes_on_waiting_through_a_hand_off() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let run = running(&lab, &mut e);
    assert!(lab_send(&mut e, LSID, "then this").ok);
    let mut events = e.subscribe();
    let turn = release(&mut e, LSID, None, None).unwrap().turn;
    let r = release(&mut e, LSID, turn, Some((std::process::id(), "1.0".into()))).unwrap();
    assert_eq!(r.state, "releasing");
    let waits: Vec<_> = drain(&mut events)
        .into_iter()
        .filter_map(|b| match b {
            EventBody::PromptState { state, detail, .. } => {
                Some((state, detail.unwrap()["code"].clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(waits, [(PromptState::Queued, json!("queued_at_mac"))]);
    e.owned_exited(LSID, run, None);
    assert_eq!(poll(&mut e, LSID).unwrap().state, "free");
    e.owned_mac(LSID, Some(MacHold::TERMINAL));
    e.mac_handoff_taken(LSID, std::process::id());
    assert_eq!(e.session(LSID).unwrap().queue, 1);
    e.owned_mac(LSID, None);
    assert_eq!(opens(&e.take_owned_actions()), 1);
}

#[test]
fn a_terminal_opened_by_hand_that_stops_the_background_is_told_of() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    super::owned::idle_owned(&lab, &mut e);
    let run = e.launches.values().next().unwrap().run;
    e.owned_background(LSID, run, &background());
    let mut events = e.subscribe();
    e.owned_mac(LSID, Some(MacHold::TERMINAL));
    let told = super::owned::notices(&drain(&mut events), "background.stopped");
    assert_eq!(told.len(), 1);
    assert!(told[0].ends_with(": npm run dev"), "{told:?}");
}

#[test]
fn a_terminal_opened_during_a_devices_turn_is_told_of_at_the_mac() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    running(&lab, &mut e);
    e.owned_mac(LSID, Some(MacHold::TERMINAL));
    let told = e.continued();
    assert_eq!(told.len(), 1);
    assert!(told[0].opened && told[0].title.as_deref() == Some("go"));
}
