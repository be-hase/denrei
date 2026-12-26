//! Going on from a device with a conversation a terminal at the Mac has open: `session.take_over`,
//! and `launch.start` with `take_over`. The driver isn't run: the tests read what it is asked to
//! close, and report back as it would (`owned::mac::close_terminal` has its own tests).

use super::launching::*;
use super::owned::{held, idle_owned, notices, write_transcript};
use super::*;
use crate::owned::OwnedAction;
use crate::owned::mac::{Closing, Doing, MacHold};
use crate::relay::tests::Device;
use denrei_proto::{AtMac, TakeOver};

/// A session whose conversation a terminal at the Mac has (`hold`), with `queue` waiting.
fn at_mac(lab: &Lab, e: &mut Engine, hold: &MacHold, queue: &[&str]) {
    let (_, _w) = idle_owned(lab, e);
    write_transcript(e);
    let run = e.launches.values().next().unwrap().run;
    e.owned_mac(LSID, Some(hold.clone()));
    e.owned_exited(LSID, run, None);
    for text in queue {
        assert!(lab_send(e, LSID, text).ok);
    }
    e.take_owned_actions();
    assert_eq!(held(e).as_deref(), Some("mac"));
}

fn take(e: &mut Engine, hold: &MacHold, interrupt: bool, when_idle: Option<bool>) -> CommandResult {
    e.command(
        "phone",
        &cmd(CommandOp::SessionTakeOver {
            s: LSID.into(),
            hold: hold.name().unwrap_or_default(),
            interrupt,
            when_idle,
        }),
    )
}

fn code(r: &CommandResult) -> (bool, Option<&str>, Option<String>) {
    let text = r.text().and_then(|t| t.code().map(str::to_owned));
    (r.ok, r.code.as_deref(), text)
}

fn refused(code: &'static str, text: &str) -> (bool, Option<&'static str>, Option<String>) {
    (false, Some(code), Some(text.to_owned()))
}

fn took(text: &str) -> (bool, Option<&'static str>, Option<String>) {
    (true, None, Some(text.to_owned()))
}

/// What the driver is asked to close: whose name, and whether what runs there is stopped.
fn closes(e: &mut Engine) -> Vec<(String, bool)> {
    let actions = e.take_owned_actions();
    actions
        .into_iter()
        .map(|a| match a {
            OwnedAction::CloseAtMac {
                launch: _,
                sid,
                conversation,
                hold,
                interrupt,
            } => {
                assert_eq!((sid.as_str(), conversation.as_str()), (LSID, UUID));
                (hold, interrupt)
            }
            other => panic!("not a close: {other:?}"),
        })
        .collect()
}

/// The driver says how closing it went.
fn closed(e: &mut Engine, name: &str, how: Closing) {
    let launch = e.session(LSID).unwrap().launch.unwrap().id;
    e.owned_closed_at_mac(&launch, name, how);
}

fn mac(e: &Engine) -> AtMac {
    *e.session(LSID).unwrap().launch.unwrap().mac.unwrap()
}

#[test]
fn an_idle_terminal_is_closed_and_what_waited_goes() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let idle = MacHold::closable(77, Doing::Idle);
    let name = idle.name().unwrap();
    at_mac(&lab, &mut e, &idle, &["one"]);
    let shown = mac(&e);
    assert_eq!(
        (shown.place.as_str(), shown.state.as_str()),
        ("terminal", "idle")
    );
    assert!(shown.take_over && !shown.closing && !shown.when_idle);
    assert_eq!(shown.hold.as_ref(), Some(&name));
    assert_eq!(code(&take(&mut e, &idle, false, None)), took("taking_over"));
    assert_eq!(closes(&mut e), [(name.clone(), false)]);
    assert!(mac(&e).closing);
    // Asked again meanwhile: once is enough.
    assert_eq!(code(&take(&mut e, &idle, false, None)), took("taking_over"));
    assert!(closes(&mut e).is_empty());
    closed(&mut e, &name, Closing::Closed);
    let spawn = opened(&mut e);
    assert!(spawn.resume);
    assert_eq!(held(&e).as_deref(), Some("daemon"));
    let HookReply::Deliver(d) = started(&mut e, LSID, spawn.run) else {
        panic!("expected the instruction")
    };
    assert_eq!(d.text, "one");
    // The Mac says so there.
    let continued = e.continued();
    assert_eq!(continued.len(), 1);
    assert_eq!(continued[0].device, "phone");
    // The watcher, which had read the records before it was closed: nothing changes.
    e.owned_mac(LSID, Some(idle));
    assert_eq!(held(&e).as_deref(), Some("daemon"));
    assert!(e.take_owned_actions().is_empty());
}

#[test]
fn one_that_works_is_stopped_only_when_asked_or_waited_for() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let busy = MacHold::closable(77, Doing::Busy);
    let name = busy.name().unwrap();
    at_mac(&lab, &mut e, &busy, &[]);
    let r = take(&mut e, &busy, false, None);
    assert_eq!(code(&r), refused("busy", "mac_working"));
    assert_eq!(r.data.unwrap()["mac"]["state"], "busy");
    assert!(closes(&mut e).is_empty());
    // Once it is done.
    let armed = took("take_over_when_idle");
    assert_eq!(code(&take(&mut e, &busy, false, Some(true))), armed);
    assert!(mac(&e).when_idle && closes(&mut e).is_empty());
    for doing in [Doing::Waiting, Doing::Suspended, Doing::Background] {
        e.owned_mac(LSID, Some(MacHold::closable(77, doing)));
        assert!(mac(&e).when_idle && closes(&mut e).is_empty(), "{doing:?}");
    }
    // Taken back.
    assert_eq!(
        code(&take(&mut e, &busy, false, Some(false))),
        took("cancelled")
    );
    e.owned_mac(LSID, Some(MacHold::closable(77, Doing::Idle)));
    assert!(!mac(&e).when_idle && closes(&mut e).is_empty());
    e.owned_mac(LSID, Some(busy.clone()));
    assert_eq!(code(&take(&mut e, &busy, false, Some(true))), armed);
    e.owned_mac(LSID, Some(MacHold::closable(77, Doing::Idle)));
    assert_eq!(closes(&mut e), [(name.clone(), false)]);
    assert!(mac(&e).closing && !mac(&e).when_idle);
    // It went on working right then: nothing was closed, and devices are told.
    let mut events = e.subscribe();
    closed(&mut e, &name, Closing::Kept(busy.clone()));
    let told = notices(&drain(&mut events), "session.take_over_failed");
    assert_eq!(told, [Text::mac_working().english()]);
    assert_eq!((held(&e).as_deref(), mac(&e).closing), (Some("mac"), false));
    // Taken back only while it still waits.
    assert_eq!(code(&take(&mut e, &busy, false, Some(true))), armed);
    e.owned_mac(LSID, Some(MacHold::closable(77, Doing::Idle)));
    assert_eq!(closes(&mut e).len(), 1);
    let too_late = refused("busy", "take_over_too_late");
    assert_eq!(code(&take(&mut e, &busy, false, Some(false))), too_late);
    assert!(mac(&e).closing);
    closed(&mut e, &name, Closing::Kept(busy.clone()));
    assert_eq!(
        code(&take(&mut e, &busy, false, Some(false))),
        took("cancelled")
    );
    // Now, whatever runs there.
    assert_eq!(code(&take(&mut e, &busy, true, None)), took("taking_over"));
    assert_eq!(closes(&mut e), [(name.clone(), true)]);
    // With nothing waiting, closing it starts nothing.
    closed(&mut e, &name, Closing::Closed);
    assert_eq!(held(&e).as_deref(), Some("released"));
    assert!(e.take_owned_actions().is_empty());
    assert_eq!(code(&take(&mut e, &busy, false, Some(false))), too_late);
}

#[test]
fn only_the_terminal_the_device_saw_is_closed() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let saw = MacHold::closable(77, Doing::Busy);
    at_mac(&lab, &mut e, &saw, &[]);
    // To be closed once idle: the user closed it, and opened another.
    assert!(take(&mut e, &saw, false, Some(true)).ok);
    let other = MacHold::closable(78, Doing::Idle);
    e.owned_mac(LSID, Some(other.clone()));
    assert!(!mac(&e).when_idle && closes(&mut e).is_empty());
    let changed = refused("busy", "mac_changed");
    let r = take(&mut e, &saw, true, None);
    assert_eq!(code(&r), changed);
    assert_eq!(r.data.unwrap()["mac"]["hold"], json!(other.name()));
    // None that can't be told, or isn't a terminal's.
    let not_closable = refused("not_allowed", "mac_not_closable");
    for hold in [MacHold::TERMINAL, MacHold::APP] {
        e.owned_mac(LSID, Some(hold));
        assert!(!mac(&e).take_over);
        assert_eq!(code(&take(&mut e, &saw, true, None)), not_closable);
    }
    let suspended = MacHold {
        process: None,
        ..MacHold::closable(77, Doing::Suspended)
    };
    e.owned_mac(LSID, Some(suspended));
    let r = take(&mut e, &saw, true, None);
    assert_eq!(code(&r), refused("busy", "mac_suspended"));
    assert!(closes(&mut e).is_empty());
    // Closed there by its user.
    e.owned_mac(LSID, None);
    assert_eq!(code(&take(&mut e, &saw, true, None)), took("taken_over"));
    assert!(closes(&mut e).is_empty());
}

#[test]
fn one_that_doesnt_close_or_comes_back_is_told() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let idle = MacHold::closable(77, Doing::Idle);
    let name = idle.name().unwrap();
    at_mac(&lab, &mut e, &idle, &["one"]);
    let mut events = e.subscribe();
    let mut failed = |e: &mut Engine, how: Closing| {
        assert!(take(e, &idle, false, None).ok);
        assert_eq!(closes(e).len(), 1);
        drain(&mut events);
        closed(e, &name, how);
        assert_eq!(held(e).as_deref(), Some("mac"));
        assert!(e.take_owned_actions().is_empty() && e.continued().is_empty());
        notices(&drain(&mut events), "session.take_over_failed")
    };
    let not_ended = failed(&mut e, Closing::NotEnded);
    assert_eq!(not_ended, [Text::mac_not_ended().english()]);
    let unread = failed(&mut e, Closing::Unreadable);
    assert_eq!(unread, [Text::records_unreadable().english()]);
    // Another terminal was opened as it closed: it was closed, and is open again.
    let next = MacHold::closable(78, Doing::Idle);
    assert!(take(&mut e, &idle, false, None).ok);
    e.take_owned_actions();
    closed(&mut e, &name, Closing::Reopened(next.clone()));
    let told = notices(&drain(&mut events), "session.reopened_at_mac");
    assert_eq!(told, [Text::mac_reopened().english()]);
    assert_eq!(mac(&e).hold, next.name());
    assert_eq!((held(&e).as_deref(), e.continued().len()), (Some("mac"), 1));
    // A wrapper that starts it again a moment later: told once, and not closed again.
    assert!(take(&mut e, &next, false, None).ok);
    e.take_owned_actions();
    closed(&mut e, &next.name().unwrap(), Closing::Closed);
    let spawn = opened(&mut e);
    drain(&mut events);
    let third = MacHold::closable(79, Doing::Idle);
    e.owned_open_elsewhere(LSID, spawn.run, third.clone());
    let told = notices(&drain(&mut events), "session.reopened_at_mac");
    assert_eq!(told, [Text::mac_reopened().english()]);
    assert_eq!(e.session(LSID).unwrap().queue, 1);
    e.owned_mac(LSID, Some(third));
    assert!(notices(&drain(&mut events), "session.reopened_at_mac").is_empty());
    assert!(e.take_owned_actions().is_empty());
}

/// `launch.start` that resumes the conversation, which `hold` has at the Mac.
fn resume(
    lab: &Lab,
    e: &mut Engine,
    hold: &MacHold,
    prompt: Option<&str>,
    take_over: Option<TakeOver>,
) -> CommandResult {
    resume_seen(lab, e, 77, hold, prompt, take_over)
}

/// ...and `claude agents` lists process `pid` with it.
fn resume_seen(
    lab: &Lab,
    e: &mut Engine,
    pid: u32,
    hold: &MacHold,
    prompt: Option<&str>,
    take_over: Option<TakeOver>,
) -> CommandResult {
    start(lab, e, pid, hold, prompt, take_over, false)
}

/// ...to be read (`read`), or gone on with.
fn start(
    lab: &Lab,
    e: &mut Engine,
    pid: u32,
    hold: &MacHold,
    prompt: Option<&str>,
    take_over: Option<TakeOver>,
    read: bool,
) -> CommandResult {
    let c = cmd(CommandOp::LaunchStart {
        agent: Agent::Claude,
        path: lab.repo.clone(),
        worktree: false,
        prompt: prompt.map(str::to_owned),
        attachments: vec![],
        model: None,
        effort: None,
        mode: None,
        resume: Some(UUID.into()),
        take_over,
        copy: false,
        read,
    });
    let agents =
        format!(r#"[{{"pid":{pid},"kind":"interactive","sessionId":"{UUID}","status":"idle"}}]"#);
    let roster = crate::launch::agents::Roster::new(agents.as_bytes(), false).unwrap();
    let mut reads = crate::launch::read(Agent::Claude, Some(&lab.repo), &lab.locations())
        .with_history(
            Some(UUID),
            None,
            &lab.locations(),
            Instant::now() + Duration::from_secs(60),
        );
    reads.agents = Some(Some(roster.held(UUID, hold.clone())));
    e.set_launch_reads(Some(reads));
    e.command("phone", &c)
}

fn asks(hold: &MacHold, interrupt: bool, when_idle: bool) -> Option<TakeOver> {
    Some(TakeOver {
        hold: hold.name().unwrap(),
        interrupt,
        when_idle,
    })
}

#[test]
fn a_past_conversation_open_in_a_terminal_is_resumed_by_closing_it_there() {
    let lab = Lab::new();
    super::resuming::transcript(&lab);
    let mut e = lab.engine(Config::default());
    let idle = MacHold::closable(77, Doing::Idle);
    let busy = MacHold::closable(77, Doing::Busy);
    let other = MacHold::closable(78, Doing::Idle);
    // Refused: not asked for; another one; working; one more process with it than that one.
    let r = resume(&lab, &mut e, &idle, Some("go"), None);
    assert_eq!(code(&r), refused("busy", "resume_running"));
    let r = resume(&lab, &mut e, &idle, Some("go"), asks(&other, true, false));
    assert_eq!(code(&r), refused("busy", "mac_changed"));
    assert_eq!(r.data.unwrap()["mac"]["hold"], json!(idle.name()));
    let r = resume(&lab, &mut e, &busy, Some("go"), asks(&busy, false, false));
    assert_eq!(code(&r), refused("busy", "mac_working"));
    let r = resume(&lab, &mut e, &other, Some("go"), asks(&other, true, false));
    assert_eq!(code(&r), refused("busy", "resume_running"));
    assert!(e.launches.is_empty() && e.take_owned_actions().is_empty());
    // Closed first; then the conversation opens, with the instruction.
    let r = resume(&lab, &mut e, &idle, Some("go"), asks(&idle, false, false));
    assert!(r.ok, "{r:?}");
    let name = idle.name().unwrap();
    assert_eq!(closes(&mut e), [(name.clone(), false)]);
    assert_eq!(held(&e).as_deref(), Some("mac"));
    assert!(mac(&e).closing);
    assert_eq!(e.session(LSID).unwrap().queue, 1);
    closed(&mut e, &name, Closing::Closed);
    let spawn = opened(&mut e);
    assert!(spawn.resume);
    let HookReply::Deliver(d) = started(&mut e, LSID, spawn.run) else {
        panic!("expected the instruction")
    };
    assert_eq!(d.text, "go");
}

/// Opened to be read: nothing at the Mac is touched, and what was said there shows, then what is
/// said next. It is closed there only when that is asked for.
#[test]
fn a_past_conversation_open_at_the_mac_is_opened_to_be_read() {
    let lab = Lab::new();
    super::resuming::transcript(&lab);
    let path = lab.root.join(format!("claude/projects/p0/{UUID}.jsonl"));
    let said = |role: &str, text: &str, stop: &str| {
        use std::io::Write;
        let v = json!({"type": role, "sessionId": UUID, "cwd": lab.repo, "message":
            {"role": role, "stop_reason": stop, "content": [{"type": "text", "text": text}]}});
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(f, "{v}").unwrap();
    };
    said("assistant", "Looking at it.", "tool_use");
    let mut e = lab.engine(Config::default());
    let mut events = e.subscribe();
    let busy = MacHold::closable(77, Doing::Busy);
    let r = start(&lab, &mut e, 77, &busy, None, None, true);
    assert!(r.ok, "{r:?}");
    // Not closed, and no process of the daemon's.
    assert!(e.take_owned_actions().is_empty());
    assert_eq!(held(&e).as_deref(), Some("mac"));
    let shown = mac(&e);
    assert!(shown.take_over && !shown.closing && !shown.when_idle);
    // What was said so far.
    let mut unread = e.at_mac_unread();
    assert_eq!(unread.len(), 1);
    let (sid, run, want) = unread.remove(0);
    let read = want.read();
    e.caught_up(&sid, run, want, Some(read));
    assert!(e.at_mac_unread().is_empty());
    let talk = |evs: Vec<EventBody>| -> Vec<(bool, String)> {
        evs.into_iter()
            .filter_map(|b| match b {
                EventBody::MessageUser { text, .. } => Some((false, text)),
                EventBody::MessageAssistant {
                    is_final, markdown, ..
                } => Some((is_final, markdown)),
                _ => None,
            })
            .collect()
    };
    // (it works on: its last words aren't its reply)
    assert_eq!(
        talk(drain(&mut events)),
        [
            (false, "Fix the login bug".to_owned()),
            (false, "Looking at it.".to_owned())
        ]
    );
    // What is said there from now on.
    said("assistant", "Fixed.", "end_turn");
    let (sid, want) = e.tails_wanted().remove(0);
    let tail = want.read();
    e.apply_tail(&sid, tail, Instant::now());
    assert_eq!(talk(drain(&mut events)), [(true, "Fixed.".to_owned())]);
    // Asked for: closed there, and it goes on here.
    let idle = MacHold::closable(77, Doing::Idle);
    e.owned_mac(LSID, Some(idle.clone()));
    assert!(e.take_owned_actions().is_empty());
    assert!(take(&mut e, &idle, false, None).ok);
    assert_eq!(closes(&mut e), [(idle.name().unwrap(), false)]);
}

/// What was said shows also when the first read finds nothing, or the Mac closes it before.
#[test]
fn one_opened_to_be_read_is_read_in_the_end() {
    let lab = Lab::new();
    super::resuming::transcript(&lab);
    let mut e = lab.engine(Config::default());
    let mut events = e.subscribe();
    let busy = MacHold::closable(77, Doing::Busy);
    assert!(start(&lab, &mut e, 77, &busy, None, None, true).ok);
    // Too slow, or not readable: tried again, and not followed from its end meanwhile.
    for read in [None, Some(crate::transcript::CaughtUp::Refused)] {
        let (sid, run, want) = e.at_mac_unread().remove(0);
        e.caught_up(&sid, run, want, read);
        assert!(e.tails_wanted().is_empty());
    }
    // Closed at the Mac while it is read.
    let (sid, run, want) = e.at_mac_unread().remove(0);
    e.owned_mac(LSID, None);
    let read = want.read();
    e.caught_up(&sid, run, want, Some(read));
    let said = drain(&mut events);
    assert!(
        said.iter().any(
            |b| matches!(b, EventBody::MessageUser { text, .. } if text == "Fix the login bug")
        ),
        "{said:?}"
    );
    assert!(e.at_mac_unread().is_empty() && e.take_owned_actions().is_empty());
}

/// What of the conversation is still to be read from its start, and is read now: the prompts shown.
fn reads(e: &mut Engine) -> Vec<String> {
    let mut events = e.subscribe();
    for (sid, run, want) in e.at_mac_unread() {
        let read = want.read();
        e.caught_up(&sid, run, want, Some(read));
    }
    drain(&mut events)
        .into_iter()
        .filter_map(|b| match b {
            EventBody::MessageUser { text, .. } => Some(text),
            _ => None,
        })
        .collect()
}

/// The daemon stopped before it had read what was said (an update, say): it is read after the
/// restart, and so is one that ended before it was, once it is opened again.
#[test]
fn one_never_read_is_read_after_a_restart() {
    let lab = Lab::new();
    super::resuming::transcript(&lab);
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let open = || {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        e
    };
    let busy = MacHold::closable(77, Doing::Busy);
    {
        let mut e = open();
        assert!(start(&lab, &mut e, 77, &busy, None, None, true).ok);
    }
    let mut e = open();
    assert_eq!(reads(&mut e), ["Fix the login bug"]);
    // Once is enough.
    drop(e);
    assert!(reads(&mut open()).is_empty());

    // Ended before it was read, and opened again.
    let mut e = open();
    e.sessions.get_mut(LSID).unwrap().rec.transcript_offset = crate::transcript::FROM_THE_END;
    let over = CommandOp::SessionEnd {
        s: Some(LSID.into()),
        launch: None,
    };
    assert!(e.command("phone", &cmd(over)).ok);
    assert!(start(&lab, &mut e, 77, &busy, None, None, true).ok);
    assert_eq!(reads(&mut e), ["Fix the login bug"]);
}

/// It is only opened: an instruction with it is refused, and so is one of Codex.
#[test]
fn nothing_is_sent_with_one_opened_to_be_read() {
    let lab = Lab::new();
    super::resuming::transcript(&lab);
    let mut e = lab.engine(Config::default());
    let busy = MacHold::closable(77, Doing::Busy);
    let r = start(&lab, &mut e, 77, &busy, Some("go"), None, true);
    assert_eq!(r.code.as_deref(), Some("bad_request"), "{r:?}");
    assert!(e.launches.is_empty());
}

/// Closed at the Mac by its user: nothing starts until something is sent.
#[test]
fn one_opened_to_be_read_starts_nothing_once_it_is_free() {
    let lab = Lab::new();
    super::resuming::transcript(&lab);
    let mut e = lab.engine(Config::default());
    let busy = MacHold::closable(77, Doing::Busy);
    assert!(start(&lab, &mut e, 77, &busy, None, None, true).ok);
    e.owned_mac(LSID, None);
    assert!(e.take_owned_actions().is_empty());
    assert_eq!(held(&e).as_deref(), Some("released"));
    assert!(lab_send(&mut e, LSID, "go on").ok);
    assert!(opened(&mut e).resume);
}

#[test]
fn a_past_conversation_that_works_at_the_mac_is_waited_for() {
    let lab = Lab::new();
    super::resuming::transcript(&lab);
    let mut e = lab.engine(Config::default());
    let busy = MacHold::closable(77, Doing::Busy);
    let r = resume(&lab, &mut e, &busy, None, asks(&busy, false, true));
    assert!(r.ok, "{r:?}");
    assert!(closes(&mut e).is_empty() && mac(&e).when_idle);
    e.owned_mac(LSID, Some(MacHold::closable(77, Doing::Idle)));
    let name = busy.name().unwrap();
    assert_eq!(closes(&mut e), [(name.clone(), false)]);
    // With no instruction it opens all the same, as any resumed conversation does.
    closed(&mut e, &name, Closing::Closed);
    assert!(opened(&mut e).resume);
    assert_eq!(held(&e).as_deref(), Some("daemon"));
}

#[test]
fn one_waited_for_that_its_user_closes_opens_too() {
    let lab = Lab::new();
    super::resuming::transcript(&lab);
    let mut e = lab.engine(Config::default());
    let busy = MacHold::closable(77, Doing::Busy);
    let r = resume(&lab, &mut e, &busy, None, asks(&busy, false, true));
    assert!(r.ok, "{r:?}");
    e.owned_mac(LSID, None);
    assert!(opened(&mut e).resume);
    assert!(e.continued().is_empty());
}

#[test]
fn a_close_that_ends_late_changes_nothing_of_a_later_launch() {
    let lab = Lab::new();
    super::resuming::transcript(&lab);
    let mut e = lab.engine(Config::default());
    let idle = MacHold::closable(77, Doing::Idle);
    let name = idle.name().unwrap();
    let r = resume(&lab, &mut e, &idle, None, asks(&idle, false, false));
    let first = launch_id(&r);
    e.take_owned_actions();
    // Ended while it is being closed, and resumed again.
    let end = CommandOp::SessionEnd {
        s: Some(LSID.into()),
        launch: None,
    };
    assert!(e.command("phone", &cmd(end)).ok);
    let next = MacHold::closable(78, Doing::Busy);
    let agents = asks(&next, false, true);
    let r = resume_seen(&lab, &mut e, 78, &next, None, agents);
    assert!(r.ok, "{r:?}");
    e.take_owned_actions();
    e.owned_closed_at_mac(&first, &name, Closing::Closed);
    assert_eq!(held(&e).as_deref(), Some("mac"));
    assert!(mac(&e).when_idle && e.take_owned_actions().is_empty());
    // Its records can't be read as it closed: the watcher takes it up later.
    e.owned_mac(LSID, Some(MacHold::closable(78, Doing::Idle)));
    e.take_owned_actions();
    closed(&mut e, &next.name().unwrap(), Closing::ClosedUnread);
    assert_eq!(held(&e).as_deref(), Some("mac"));
    e.owned_mac(LSID, None);
    assert!(opened(&mut e).resume);
}

/// The take-over as paired device `d` asks for it.
fn take_as(e: &mut Engine, d: &Device, hold: &MacHold, when_idle: Option<bool>) -> CommandResult {
    e.device_command(
        &d.rec.name,
        &d.rec.id,
        &cmd(CommandOp::SessionTakeOver {
            s: LSID.into(),
            hold: hold.name().unwrap(),
            interrupt: false,
            when_idle,
        }),
    )
}

#[test]
fn a_terminal_isnt_closed_for_a_device_revoked_since() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let (phone, pad) = (Device::new("phone"), Device::new("pad"));
    e.add_device(phone.rec.clone()).unwrap();
    e.add_device(pad.rec.clone()).unwrap();
    let busy = MacHold::closable(77, Doing::Busy);
    let idle = MacHold::closable(77, Doing::Idle);
    let name = idle.name().unwrap();
    at_mac(&lab, &mut e, &busy, &[]);
    assert!(take_as(&mut e, &phone, &busy, Some(true)).ok);
    // Another device's stands.
    e.revoke_device("pad").unwrap();
    assert!(mac(&e).when_idle);
    e.revoke_device("phone").unwrap();
    assert!(!mac(&e).when_idle);
    e.owned_mac(LSID, Some(idle.clone()));
    assert!(closes(&mut e).is_empty());
    // Paired again: what it asked for before stays gone. It unpairs itself with a close on its
    // way.
    e.add_device(phone.rec.clone()).unwrap();
    e.owned_mac(LSID, Some(busy));
    e.owned_mac(LSID, Some(idle.clone()));
    assert!(closes(&mut e).is_empty());
    assert!(take_as(&mut e, &phone, &idle, None).ok);
    assert_eq!(closes(&mut e), [(name.clone(), false)]);
    let launch = e.session(LSID).unwrap().launch.unwrap().id;
    assert!(e.take_over_stands(&launch));
    let enrollment = e.active_device(&phone.rec.id).unwrap().added_at;
    e.unpaired_by_device(&phone.rec.id, enrollment, false)
        .unwrap();
    assert!(!e.take_over_stands(&launch));
    let mut events = e.subscribe();
    closed(&mut e, &name, Closing::Withdrawn);
    assert!(notices(&drain(&mut events), "session.take_over_failed").is_empty());
    assert_eq!((held(&e).as_deref(), mac(&e).closing), (Some("mac"), false));
    assert!(e.continued().is_empty() && e.take_owned_actions().is_empty());
}

#[test]
fn a_conversation_resumed_from_a_terminal_doesnt_open_for_a_device_revoked_since() {
    let lab = Lab::new();
    super::resuming::transcript(&lab);
    let mut e = lab.engine(Config::default());
    let busy = MacHold::closable(77, Doing::Busy);
    let r = resume(&lab, &mut e, &busy, None, asks(&busy, false, true));
    assert!(r.ok, "{r:?}");
    let owner = e.launches[&launch_id(&r)].rec.device_id.clone();
    e.withdraw_take_overs_of(&owner);
    assert!(!mac(&e).when_idle);
    e.owned_mac(LSID, Some(MacHold::closable(77, Doing::Idle)));
    assert!(closes(&mut e).is_empty());
    // Closed there by its user: nothing opens it until somebody writes.
    e.owned_mac(LSID, None);
    assert_eq!(held(&e).as_deref(), Some("released"));
    assert!(e.take_owned_actions().is_empty());
}
