//! The transcript of a turn that runs, read between its hooks (`tails_wanted`,
//! `apply_tail`), as the daemon's reader of transcripts does it
//! (docs/spec/02-agent-adapters.md, "Transcript tail").

use super::*;
use std::io::Write;

/// Reads every transcript the engine wants read between hooks, as the reader does, at `now`.
pub(super) fn follow(e: &mut Engine, now: Instant) {
    for (sid, want) in e.tails_wanted() {
        let tail = want.read();
        e.apply_tail(&sid, tail, now);
    }
}

pub(super) fn texts(evs: &[EventBody]) -> Vec<(bool, String)> {
    evs.iter()
        .filter_map(|b| match b {
            EventBody::MessageAssistant { is_final, markdown } => {
                Some((*is_final, markdown.clone()))
            }
            _ => None,
        })
        .collect()
}

fn said(t: &str) -> Value {
    json!({"type": "assistant", "message": {"content": [{"type": "text", "text": t}]}})
}

fn tool_use() -> Value {
    json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "t1", "name": "Bash", "input": {}}]}})
}

fn thought(t: &str) -> Value {
    json!({"type": "assistant", "message": {"content": [{"type": "thinking", "thinking": t, "signature": "x"}]}})
}

/// A Claude session rc on with a transcript, its Stop waiting for the device.
struct Lab {
    _dir: tempfile::TempDir,
    path: std::path::PathBuf,
    file: std::fs::File,
}

impl Lab {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        let mut file = std::fs::File::create(&path).unwrap();
        writeln!(file, "{}", said("from before rc on")).unwrap();
        Lab {
            _dir: dir,
            path,
            file,
        }
    }

    fn at(&self) -> String {
        self.path.to_str().unwrap().to_owned()
    }

    fn line(&mut self, v: Value) {
        writeln!(self.file, "{v}").unwrap();
    }

    fn on_and_wait(&self, e: &mut Engine) -> StopWait {
        let at = self.at();
        hook(
            e,
            "UserPromptExpansion",
            json!({"command_name": "denrei:on", "prompt": "/denrei:on", "transcript_path": at}),
        );
        hook(
            e,
            "UserPromptSubmit",
            json!({"prompt": "/denrei:on", "transcript_path": at}),
        );
        match hook(
            e,
            "Stop",
            json!({"last_assistant_message": "Remote control is on.", "transcript_path": at}),
        ) {
            HookReply::StopWait(w) => w,
            _ => panic!("expected a wait"),
        }
    }

    /// rc on, and an instruction from the device starts a turn.
    fn running(&self, e: &mut Engine) -> StopWait {
        let mut w = self.on_and_wait(e);
        deliver(e, &mut w, "fix the tests");
        assert_eq!(turn(e), TurnState::Running);
        w
    }
}

#[test]
fn text_between_hooks_reaches_devices() {
    let mut lab = Lab::new();
    let mut e = engine();
    let mut events = e.subscribe();
    let mut changes = e.watch_tails();
    // Nothing to read while no turn runs.
    let mut w = lab.on_and_wait(&mut e);
    assert!(e.tails_wanted().is_empty());
    changes.borrow_and_update();
    deliver(&mut e, &mut w, "fix the tests");
    // The turn that starts wakes the reader.
    assert!(changes.has_changed().unwrap());
    drain(&mut events);
    let now = Instant::now();

    // Text the turn went on from is mirrored at once, never thinking.
    lab.line(thought("the tests import the old module"));
    lab.line(said("Looking at the tests."));
    lab.line(tool_use());
    follow(&mut e, now);
    assert_eq!(
        texts(&drain(&mut events)),
        vec![(false, "Looking at the tests.".to_owned())]
    );
    // Nothing new: nothing more.
    follow(&mut e, now);
    assert!(drain(&mut events).is_empty());

    // A line still being written waits for its newline.
    write!(
        lab.file,
        r#"{{"type":"assistant","message":{{"content":[{{"type":"text","text":"Half"#
    )
    .unwrap();
    follow(&mut e, now);
    assert!(texts(&drain(&mut events)).is_empty());
    writeln!(lab.file, r#" done."}}]}}}}"#).unwrap();
    lab.line(thought("next"));
    follow(&mut e, now);
    assert_eq!(
        texts(&drain(&mut events)),
        vec![(false, "Half done.".to_owned())]
    );

    // The next hook doesn't mirror any of it again.
    hook(
        &mut e,
        "PreToolUse",
        json!({"tool_name": "Bash", "tool_input": {"command": "ls"}}),
    );
    assert!(texts(&drain(&mut events)).is_empty());
}

#[test]
fn the_final_reply_is_shown_once() {
    let mut lab = Lab::new();
    let mut e = engine();
    let mut events = e.subscribe();
    let _w = lab.running(&mut e);
    drain(&mut events);
    let now = Instant::now();

    // The transcript ends in text: it may be the final reply, so it is held back.
    lab.line(said("Fixed: the import was stale."));
    follow(&mut e, now);
    follow(&mut e, now + Duration::from_secs(1));
    assert!(texts(&drain(&mut events)).is_empty());
    // Stop brings it as the final reply, once.
    let _stop = hook(
        &mut e,
        "Stop",
        json!({"last_assistant_message": "Fixed: the import was stale."}),
    );
    assert_eq!(
        texts(&drain(&mut events)),
        vec![(true, "Fixed: the import was stale.".to_owned())]
    );
    assert_eq!(turn(&e), TurnState::Idle);
    assert!(e.tails_wanted().is_empty());
}

#[test]
fn held_text_cut_from_the_file_isnt_shown() {
    let mut lab = Lab::new();
    let mut e = engine();
    let mut events = e.subscribe();
    let _w = lab.running(&mut e);
    drain(&mut events);
    let now = Instant::now();
    let offset = std::fs::metadata(&lab.path).unwrap().len();

    lab.line(said("Draft answer."));
    follow(&mut e, now);
    // The file is cut back to where reading stood: the held text is gone with it.
    lab.file.set_len(offset).unwrap();
    std::io::Seek::seek(&mut lab.file, std::io::SeekFrom::Start(offset)).unwrap();
    follow(&mut e, now + TAIL_GRACE);
    follow(&mut e, now + TAIL_GRACE * 2);
    assert!(texts(&drain(&mut events)).is_empty());
    // What is written there next is read.
    lab.line(said("Real answer."));
    lab.line(tool_use());
    follow(&mut e, now + TAIL_GRACE * 3);
    assert_eq!(
        texts(&drain(&mut events)),
        vec![(false, "Real answer.".to_owned())]
    );
}

#[test]
fn text_held_back_shows_once_the_turn_goes_on() {
    let mut lab = Lab::new();
    let mut e = engine();
    let mut events = e.subscribe();
    let _w = lab.running(&mut e);
    drain(&mut events);
    let now = Instant::now();

    lab.line(said("Running the whole suite now."));
    follow(&mut e, now);
    assert!(texts(&drain(&mut events)).is_empty());
    // Lines that aren't the agent's output don't show the turn went on.
    lab.line(json!({"type": "system", "subtype": "info"}));
    follow(&mut e, now + Duration::from_secs(2));
    assert!(texts(&drain(&mut events)).is_empty());
    // Still there after the grace, with no Stop: the turn goes on, so it shows.
    follow(&mut e, now + TAIL_GRACE);
    assert_eq!(
        texts(&drain(&mut events)),
        vec![(false, "Running the whole suite now.".to_owned())]
    );
    // And not again, from the reader or from a hook.
    follow(&mut e, now + TAIL_GRACE * 2);
    lab.line(tool_use());
    hook(
        &mut e,
        "PreToolUse",
        json!({"tool_name": "Bash", "tool_input": {"command": "cargo test"}}),
    );
    assert!(texts(&drain(&mut events)).is_empty());

    // Held text the next hook reads is mirrored by it.
    lab.line(said("Tests pass; cleaning up."));
    follow(&mut e, now + TAIL_GRACE * 3);
    lab.line(tool_use());
    hook(
        &mut e,
        "PreToolUse",
        json!({"tool_name": "Bash", "tool_input": {"command": "git status"}}),
    );
    assert_eq!(
        texts(&drain(&mut events)),
        vec![(false, "Tests pass; cleaning up.".to_owned())]
    );
}

#[test]
fn reads_and_hooks_never_mirror_twice() {
    let mut lab = Lab::new();
    let mut e = engine();
    let mut events = e.subscribe();
    let _w = lab.running(&mut e);
    drain(&mut events);
    let now = Instant::now();
    let input = super::input(json!({"tool_name": "Bash", "tool_input": {"command": "ls"}}));
    let tool_hook = |e: &mut Engine, reading| {
        e.hook(HookCall {
            agent: Agent::Claude,
            event: "PostToolUse".into(),
            input: input.clone(),
            diff: None,
            diff_token: None,
            sandbox: None,
            transcript: reading,
            turn_gen: None,
            base: None,
            arrival: None,
            owned: false,
        });
    };
    let hook_wants = |e: &Engine| {
        e.transcript_wanted(Agent::Claude, "PostToolUse", &input)
            .unwrap()
    };

    // A read between hooks taken before a hook's read, applied after it: dropped.
    lab.line(said("one"));
    lab.line(tool_use());
    let (sid, want) = e.tails_wanted().pop().unwrap();
    let stale = want.read();
    let fresh = hook_wants(&e).read();
    tool_hook(&mut e, Some(fresh));
    e.apply_tail(&sid, stale, now);
    assert_eq!(texts(&drain(&mut events)), vec![(false, "one".to_owned())]);

    // A hook's read that ends where the reader's ended, applied after it: nothing again.
    lab.line(said("two"));
    lab.line(tool_use());
    let early = hook_wants(&e).read();
    follow(&mut e, now);
    assert_eq!(texts(&drain(&mut events)), vec![(false, "two".to_owned())]);
    tool_hook(&mut e, Some(early));
    assert!(texts(&drain(&mut events)).is_empty());

    // A hook's read from before the reader's that goes past it: only what is past it.
    lab.line(said("three"));
    lab.line(tool_use());
    let want_hook = hook_wants(&e);
    let (sid, want) = e.tails_wanted().pop().unwrap();
    let tail = want.read();
    lab.line(said("four"));
    lab.line(tool_use());
    let late = want_hook.read();
    e.apply_tail(&sid, tail, now);
    tool_hook(&mut e, Some(late));
    assert_eq!(
        texts(&drain(&mut events)),
        vec![(false, "three".to_owned()), (false, "four".to_owned())]
    );
    follow(&mut e, now);
    assert!(texts(&drain(&mut events)).is_empty());
}

#[test]
fn reading_stops_with_the_turn() {
    // The turn ends.
    let lab = Lab::new();
    let mut e = engine();
    let _w = lab.running(&mut e);
    assert_eq!(e.tails_wanted().len(), 1);
    let _stop = hook(&mut e, "Stop", json!({"last_assistant_message": "done"}));
    assert_eq!(turn(&e), TurnState::Idle);
    assert!(e.tails_wanted().is_empty());

    // rc off.
    let lab = Lab::new();
    let mut e = engine();
    let _w = lab.running(&mut e);
    hook(
        &mut e,
        "UserPromptSubmit",
        json!({"prompt": "/denrei:off", "prompt_id": "p9"}),
    );
    assert!(!e.session(SID).unwrap().rc);
    assert!(e.tails_wanted().is_empty());

    // The session ends.
    let lab = Lab::new();
    let mut e = engine();
    let _w = lab.running(&mut e);
    hook(&mut e, "SessionEnd", json!({"reason": "exit"}));
    assert!(e.tails_wanted().is_empty());

    // The transcript goes away: not read again until a new turn.
    let mut lab = Lab::new();
    let mut e = engine();
    let _w = lab.running(&mut e);
    std::fs::remove_file(&lab.path).unwrap();
    follow(&mut e, Instant::now());
    assert_eq!(turn(&e), TurnState::Running);
    assert!(e.tails_wanted().is_empty());
    lab.file = std::fs::File::create(&lab.path).unwrap();
    let _stop = hook(&mut e, "Stop", json!({"last_assistant_message": "done"}));
    lab.line(said("hello"));
    hook(
        &mut e,
        "UserPromptSubmit",
        json!({"prompt": "next", "prompt_id": "p9"}),
    );
    assert_eq!(turn(&e), TurnState::Running);
    assert_eq!(e.tails_wanted().len(), 1);
}

#[test]
fn a_read_for_another_turn_is_dropped() {
    let mut lab = Lab::new();
    let mut e = engine();
    let mut events = e.subscribe();
    let mut w = lab.on_and_wait(&mut e);
    deliver(&mut e, &mut w, "first");
    lab.line(said("from the first turn"));
    lab.line(tool_use());
    let (sid, want) = e.tails_wanted().pop().unwrap();
    let stale = want.read();
    // The turn ends without its Stop reading the transcript, and the next one starts at
    // the same offset.
    let HookReply::StopWait(mut w) = e.hook(HookCall {
        agent: Agent::Claude,
        event: "Stop".into(),
        input: super::input(json!({"last_assistant_message": "done"})),
        diff: None,
        diff_token: None,
        sandbox: None,
        transcript: None,
        turn_gen: None,
        base: None,
        arrival: None,
        owned: false,
    }) else {
        panic!("expected a wait")
    };
    deliver(&mut e, &mut w, "second");
    drain(&mut events);
    e.apply_tail(&sid, stale, Instant::now());
    assert!(texts(&drain(&mut events)).is_empty());
}

#[test]
fn more_sessions_than_are_read_at_once_take_turns() {
    let mut e = engine();
    let dir = tempfile::tempdir().unwrap();
    let mut waits = Vec::new();
    for i in 0..(MAX_TAILS + 3) {
        let at = dir.path().join(format!("t{i}.jsonl"));
        std::fs::write(&at, "").unwrap();
        let at = at.to_str().unwrap().to_owned();
        let id = format!("s{i}");
        let on = |extra: Value| {
            let mut v = json!({"session_id": id, "transcript_path": at});
            for (k, x) in extra.as_object().unwrap() {
                v[k] = x.clone();
            }
            v
        };
        hook(
            &mut e,
            "UserPromptExpansion",
            on(json!({"command_name": "denrei:on", "prompt": "/denrei:on"})),
        );
        hook(
            &mut e,
            "UserPromptSubmit",
            on(json!({"prompt": "/denrei:on"})),
        );
        let HookReply::StopWait(mut w) =
            hook(&mut e, "Stop", on(json!({"last_assistant_message": "on"})))
        else {
            panic!("expected a wait")
        };
        assert!(
            e.command(
                "dev",
                &cmd(CommandOp::PromptSend {
                    s: format!("claude:{id}"),
                    text: "go".into(),
                    attachments: vec![],
                    epoch: None,
                    after_seq: None,
                    command: None,
                }),
            )
            .ok
        );
        assert_eq!(w.rx.try_recv().unwrap(), WaitSignal::Wake);
        let StopPoll::Deliver(d) = e.stop_poll(&w.sid, w.waiter) else {
            panic!("expected a delivery")
        };
        e.confirm_delivery(&d).unwrap();
        waits.push(w);
    }
    let mut seen = HashSet::new();
    for _ in 0..2 {
        let wanted = e.tails_wanted();
        assert_eq!(wanted.len(), MAX_TAILS);
        seen.extend(wanted.into_iter().map(|(sid, _)| sid));
    }
    assert_eq!(seen.len(), MAX_TAILS + 3, "every session gets its turn");
}

#[test]
fn a_turn_from_before_a_restart_isnt_read() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let lab = Lab::new();
    {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        let _w = lab.running(&mut e);
        assert_eq!(e.tails_wanted().len(), 1);
    }
    // It may have ended meanwhile: not read until a hook shows it runs.
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    assert!(e.tails_wanted().is_empty());
    hook(
        &mut e,
        "PreToolUse",
        json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "transcript_path": lab.at()}),
    );
    assert_eq!(e.tails_wanted().len(), 1);
}
