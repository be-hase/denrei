//! What devices are told of, whom, and for how long it holds
//! (docs/spec/03-session-lifecycle.md#notifications).

use denrei_proto::notify::Reason;
use p256::elliptic_curve::Generate;

use super::*;
use crate::notify::tests::Phone;
use crate::relay::tests::Device;

struct Told {
    e: Engine,
    rx: mpsc::UnboundedReceiver<Notice>,
    host: Vec<u8>,
}

impl Told {
    fn new() -> Self {
        Self::of(engine())
    }

    fn of(mut e: Engine) -> Self {
        let key = p256::SecretKey::generate_from_rng(&mut denrei_proto::rng::OsRng);
        let host = denrei_proto::sealed::box_public(&key).to_vec();
        let (tx, rx) = mpsc::unbounded_channel();
        e.set_notices(tx, &host).unwrap();
        Self { e, rx, host }
    }

    /// A paired device that wants `on`.
    fn phone(&mut self, name: &str, on: &[&str]) -> Phone {
        let p = Phone::new(Device::new(name));
        self.e.add_device(p.d.rec.clone()).unwrap();
        self.says(&p, on);
        p
    }

    fn says(&mut self, p: &Phone, on: &[&str]) {
        let s = p.wants(&self.host, on);
        let r = self.e.notify_set(&p.d.rec.id, "c1", Some(s));
        assert!(r.ok, "{r:?}");
    }

    /// The reasons told since the last look.
    fn reasons(&mut self) -> Vec<Reason> {
        self.notices().iter().map(Notice::reason).collect()
    }

    fn notices(&mut self) -> Vec<Notice> {
        let mut out = Vec::new();
        while let Ok(n) = self.rx.try_recv() {
            out.push(n);
        }
        out
    }

    fn only(&mut self) -> Notice {
        let mut n = self.notices();
        assert_eq!(n.len(), 1, "{n:?}");
        n.remove(0)
    }

    /// The devices to tell of `n`.
    fn devices(&self, n: &Notice) -> Vec<String> {
        devices(&self.e, n)
    }

    fn target(&self, n: &Notice, p: &Phone) -> Option<Target> {
        self.e.notice_target(n, &to(p))
    }

    fn send_from(&mut self, p: &Phone, text: &str) -> CommandResult {
        let op = CommandOp::PromptSend {
            s: SID.into(),
            text: text.into(),
            attachments: vec![],
            epoch: None,
            after_seq: None,
            command: None,
        };
        self.e.device_command(&p.d.rec.name, &p.d.rec.id, &cmd(op))
    }
}

fn devices(e: &Engine, n: &Notice) -> Vec<String> {
    e.notice_devices(n).into_iter().map(|t| t.device).collect()
}

/// A device as it is paired.
fn to(p: &Phone) -> To {
    To {
        device: p.d.rec.id.clone(),
        enrollment: p.d.rec.added_at,
    }
}

fn stop(e: &mut Engine, extra: Value) {
    let mut input = json!({"last_assistant_message": "ok"});
    for (k, v) in extra.as_object().unwrap() {
        input[k] = v.clone();
    }
    hook(e, "Stop", input);
}

fn decide(e: &mut Engine, n: i64) {
    let r = e.command(
        "dev",
        &cmd(CommandOp::ApprovalDecide {
            s: SID.into(),
            n,
            decision: Decision::Allow,
            reason: None,
            digest: None,
        }),
    );
    assert!(r.ok, "{r:?}");
}

fn stop_turn(e: &mut Engine) {
    let r = e.command(
        "dev",
        &cmd(CommandOp::TurnStop {
            s: SID.into(),
            generation: None,
        }),
    );
    assert!(r.ok, "{r:?}");
}

#[test]
fn an_approval_is_told_while_it_is_open() {
    let mut t = Told::new();
    let all = t.phone("all", &["answer", "done"]);
    let answers = t.phone("answers", &["answer"]);
    t.phone("done only", &["done"]);
    let mut w = launched(&mut t.e);
    deliver(&mut t.e, &mut w, "go");
    let _p1 = permission(&mut t.e, "t1", "a");
    let first = t.only();
    assert_eq!(first.reason(), Reason::Approval);
    let mut devices = t.devices(&first);
    devices.sort();
    let mut both = vec![all.d.rec.id.clone(), answers.d.rec.id.clone()];
    both.sort();
    assert_eq!(devices, both);
    assert!(t.target(&first, &all).is_some());

    // A second one waits behind it: told once it is the one shown.
    let _p2 = permission(&mut t.e, "t2", "b");
    assert!(t.reasons().is_empty());
    decide(&mut t.e, 1);
    assert!(t.devices(&first).is_empty());
    assert!(t.target(&first, &all).is_none());
    let second = t.only();
    assert_ne!(first.event, second.event);
    assert_eq!(t.devices(&second).len(), 2);
}

#[test]
fn a_turns_end_says_whether_it_is_done_asks_or_failed() {
    let mut t = Told::new();
    let all = t.phone("all", &["answer", "done"]);
    let answers = t.phone("answers", &["answer"]);
    let done_only = t.phone("done only", &["done"]);
    let of = |t: &Told, n: &Notice| {
        [&all, &answers, &done_only].map(|p| t.devices(n).contains(&p.d.rec.id))
    };
    let mut w = launched(&mut t.e);

    deliver(&mut t.e, &mut w, "go");
    let mut w = turn_ends(&mut t.e);
    let done = t.only();
    assert_eq!(done.reason(), Reason::Done);
    assert_eq!(of(&t, &done), [true, false, true]);

    deliver(&mut t.e, &mut w, "again");
    assert_eq!(of(&t, &done), [false; 3], "a newer turn began");
    t.e.owned_asked(SID);
    let mut w = turn_ends(&mut t.e);
    let question = t.only();
    assert_eq!(question.reason(), Reason::Question);
    assert_eq!(of(&t, &question), [true, true, false]);

    // The question was the earlier turn's.
    deliver(&mut t.e, &mut w, "the second one");
    let mut w = turn_ends(&mut t.e);
    assert_eq!(t.reasons(), [Reason::Done]);

    deliver(&mut t.e, &mut w, "go on");
    let mut events = t.e.subscribe();
    let r = hook(
        &mut t.e,
        "Stop",
        json!({"last_assistant_message": "limit", "denrei_end": "failed"}),
    );
    // Told, but not as the turn's reply.
    let said: Vec<_> = drain(&mut events)
        .into_iter()
        .filter_map(|b| match b {
            EventBody::MessageAssistant {
                is_final, markdown, ..
            } => Some((is_final, markdown)),
            _ => None,
        })
        .collect();
    assert_eq!(said, [(false, "limit".to_owned())]);
    let HookReply::StopWait(mut w) = r else {
        panic!("expected a wait")
    };
    let failed = t.only();
    assert_eq!(failed.reason(), Reason::Failed);
    assert_eq!(of(&t, &failed), [true, true, false]);

    deliver(&mut t.e, &mut w, "go on");
    stop(&mut t.e, json!({"denrei_end": "unknown"}));
    assert!(t.reasons().is_empty());
}

#[test]
fn a_turn_that_goes_on_with_the_next_instruction_isnt_done() {
    let mut t = Told::new();
    let p = t.phone("phone", &["answer", "done"]);
    let mut w = launched(&mut t.e);
    deliver(&mut t.e, &mut w, "go");
    assert!(t.send_from(&p, "and then").ok);
    let r = hook(&mut t.e, "Stop", json!({"last_assistant_message": "ok"}));
    let HookReply::Deliver(d) = r else {
        panic!("expected a delivery")
    };
    for n in t.notices() {
        assert!(t.devices(&n).is_empty(), "the queue goes on");
    }
    assert!(t.e.confirm_delivery(&d));
    turn_ends(&mut t.e);
    assert_eq!(t.reasons(), [Reason::Done]);
}

#[test]
fn what_the_user_did_tells_nothing() {
    let mut t = Told::new();
    let p = t.phone("phone", &["answer", "done"]);
    let mut w = launched(&mut t.e);
    deliver(&mut t.e, &mut w, "go");
    stop_turn(&mut t.e);
    turn_ends(&mut t.e);
    assert!(t.reasons().is_empty(), "stopped");

    let mut t = Told::new();
    let q = t.phone("other", &["answer", "done"]);
    let mut w = launched(&mut t.e);
    deliver(&mut t.e, &mut w, "go");
    let queued = cmd(CommandOp::PromptSend {
        s: SID.into(),
        text: "later".into(),
        attachments: vec![],
        epoch: None,
        after_seq: None,
        command: None,
    });
    assert!(t.e.device_command(&q.d.rec.name, &q.d.rec.id, &queued).ok);
    let cancel = CommandOp::PromptCancel {
        s: SID.into(),
        prompt: queued.command_id.clone(),
    };
    assert!(
        t.e.device_command(&q.d.rec.name, &q.d.rec.id, &cmd(cancel))
            .ok
    );
    assert!(t.reasons().is_empty(), "cancelled");

    assert!(t.send_from(&q, "once more").ok);
    t.e.revoke_device("other").unwrap();
    assert_eq!(t.e.session(SID).unwrap().queue, 0);
    assert!(t.reasons().is_empty(), "revoked");

    assert!(t.send_from(&p, "and this").ok);
    let off = cmd(CommandOp::SessionRcOff { s: SID.into() });
    assert!(t.e.command("dev", &off).ok);
    assert_eq!(t.e.session(SID).unwrap().queue, 0);
    assert!(t.reasons().is_empty(), "turned off");
}

#[test]
fn a_turn_the_agent_began_by_itself_tells_only_what_waits() {
    let mut t = Told::new();
    t.phone("phone", &["answer", "done"]);
    let mut w = launched(&mut t.e);
    deliver(&mut t.e, &mut w, "watch the build");
    turn_ends(&mut t.e);
    assert_eq!(t.reasons(), [Reason::Done]);

    t.e.background_turn(SID);
    t.e.commit();
    let _p = permission(&mut t.e, "t1", "a");
    assert_eq!(t.reasons(), [Reason::Approval]);
    decide(&mut t.e, 1);
    turn_ends(&mut t.e);
    assert!(t.reasons().is_empty(), "it was told as done before");

    t.e.background_turn(SID);
    stop(&mut t.e, json!({"denrei_end": "failed"}));
    assert_eq!(t.reasons(), [Reason::Failed]);
}

#[test]
fn a_turn_of_the_macs_tells_nothing() {
    let mut t = Told::new();
    t.phone("phone", &["answer", "done"]);
    launched(&mut t.e);
    t.e.set_turn(SID, TurnState::Running, Some(Origin::Pc));
    let _p = permission(&mut t.e, "t1", "a");
    turn_ends(&mut t.e);
    assert!(t.reasons().is_empty());
}

#[test]
fn a_discarded_instruction_is_told_to_who_sent_it() {
    let mut t = Told::new();
    let p = t.phone("phone", &["answer"]);
    let q = t.phone("other", &["answer"]);
    let mut w = launched(&mut t.e);
    deliver(&mut t.e, &mut w, "go");
    for (who, text) in [(&p, "one"), (&q, "two"), (&p, "three")] {
        assert!(t.send_from(who, text).ok);
    }
    // The process says that it runs in a mode the daemon doesn't allow.
    hook(
        &mut t.e,
        "PreToolUse",
        json!({"permission_mode": "bypassPermissions", "tool_name": "Bash",
            "tool_input": {"command": "ls"}, "tool_use_id": "t1"}),
    );
    assert!(!t.e.session(SID).unwrap().rc);
    let told: Vec<Notice> = t
        .notices()
        .into_iter()
        .filter(|n| n.reason() == Reason::Undelivered)
        .collect();
    assert_eq!(told.len(), 2, "each device once");
    let to: Vec<Vec<String>> = told.iter().map(|n| t.devices(n)).collect();
    // Also with the session off.
    assert_eq!(to, [[p.d.rec.id.clone()], [q.d.rec.id.clone()]]);
}

#[test]
fn what_a_restart_discarded_is_told_after_it() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let open = || Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    let host;
    let (p, before) = {
        let mut t = Told::of(open());
        host = t.host.clone();
        let p = t.phone("phone", &["answer", "done"]);
        let mut w = launched(&mut t.e);
        deliver(&mut t.e, &mut w, "go");
        assert!(t.send_from(&p, "and then").ok);
        assert!(t.reasons().is_empty());
        let _a = permission(&mut t.e, "t1", "a");
        let n = t.only();
        let before = t.target(&n, &p).unwrap();
        (p, before)
    };
    let mut e = open();
    let (tx, mut rx) = mpsc::unbounded_channel();
    e.set_notices(tx, &host).unwrap();
    let n = rx.try_recv().unwrap();
    assert_eq!(n.reason(), Reason::Undelivered);
    assert_eq!(
        devices(&e, &n),
        std::slice::from_ref(&p.d.rec.id),
        "what it said is kept"
    );
    assert_eq!(
        e.notice_target(&n, &to(&p)).unwrap().settings,
        before.settings
    );
    // The turn it waited behind was cut.
    assert_eq!(rx.try_recv().unwrap().reason(), Reason::Failed);
    assert!(rx.try_recv().is_err());
}

#[test]
fn a_turn_that_a_restart_cut_is_told_unless_it_was_being_stopped() {
    for stopping in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("denrei.db");
        let open = || Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        let (p, host) = {
            let mut t = Told::of(open());
            let p = t.phone("phone", &["answer"]);
            let mut w = launched(&mut t.e);
            deliver(&mut t.e, &mut w, "go");
            if stopping {
                stop_turn(&mut t.e);
            }
            (p, t.host.clone())
        };
        let start = |told: bool| {
            let mut e = open();
            let (tx, mut rx) = mpsc::unbounded_channel();
            e.set_notices(tx, &host).unwrap();
            if told {
                let n = rx.try_recv().unwrap();
                assert_eq!(n.reason(), Reason::Failed);
                assert_eq!(devices(&e, &n), std::slice::from_ref(&p.d.rec.id));
            }
            assert!(rx.try_recv().is_err());
        };
        start(!stopping);
        // Once: the next start finds the session idle.
        start(false);
    }
}

/// What a background subagent asks for between turns is shown as a turn, but none is cut.
#[test]
fn a_restart_while_only_a_background_subagent_asks_tells_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let open = || Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    let host = {
        let mut t = Told::of(open());
        t.phone("phone", &["answer", "done"]);
        let mut w = launched(&mut t.e);
        deliver(&mut t.e, &mut w, "go");
        let agent =
            json!({"id": "a1", "type": "subagent", "status": "running", "description": "Look"});
        stop(&mut t.e, json!({"background_tasks": [agent]}));
        assert_eq!(t.reasons(), [Reason::Done]);
        let asks = json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "agent_id": "a1"});
        let _wait = hook(&mut t.e, "PermissionRequest", asks);
        let s = t.e.session(SID).unwrap();
        assert!(s.aside && s.turn == TurnState::AwaitingApproval);
        assert_eq!(t.reasons(), [Reason::Approval]);
        t.host.clone()
    };
    let mut e = open();
    let (tx, mut rx) = mpsc::unbounded_channel();
    e.set_notices(tx, &host).unwrap();
    let s = e.session(SID).unwrap();
    assert!(!s.aside && s.turn == TurnState::Idle);
    assert!(rx.try_recv().is_err());
    // The conversation doesn't say so either.
    assert!(
        !e.events_page(SID, 0)
            .iter()
            .any(|ev| matches!(&ev.body, EventBody::Notice { code, .. } if code == "turn.stopped"))
    );
}

#[test]
fn a_mac_that_cant_send_keeps_nothing() {
    let mut e = engine();
    e.no_notices();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "go");
    turn_ends(&mut e);
    assert!(!e.notices.takes());
    let d = Device::new("phone");
    e.add_device(d.rec.clone()).unwrap();
    let r = e.notify_set(&d.rec.id, "c1", None);
    assert_eq!(r.code.as_deref(), Some("unavailable"));
}

#[test]
fn an_address_is_for_one_mac_one_device_and_one_pairing() {
    let mut t = Told::new();
    let p = t.phone("phone", &["done"]);
    let id = p.d.rec.id.clone();
    let set = |t: &mut Told, device: &str, s: crate::notify::Settings| {
        t.e.notify_set(device, "c1", Some(s)).ok
    };
    let good = p.wants(&t.host, &["done"]);
    let other = t.phone("other", &["done"]);
    assert!(
        !set(&mut t, &other.d.rec.id, good.clone()),
        "another device"
    );
    assert!(!set(&mut t, "nobody", good.clone()));
    let mut elsewhere = good.clone();
    elsewhere.address_for.host = "another".into();
    assert!(!set(&mut t, &id, elsewhere), "another Mac");
    let mut earlier = good.clone();
    earlier.address_for.enrollment -= 1;
    assert!(!set(&mut t, &id, earlier), "another pairing");

    let mut w = launched(&mut t.e);
    deliver(&mut t.e, &mut w, "go");
    turn_ends(&mut t.e);
    let n = t.only();
    assert!(t.devices(&n).contains(&id));

    // About an address that a newer one replaced, "gone" drops nothing.
    let newer = p.wants(&t.host, &["done"]);
    assert_ne!(newer.address, good.address);
    assert!(set(&mut t, &id, newer.clone()));
    t.e.notify_gone(&id, &good.address);
    assert!(t.target(&n, &p).is_some());
    t.e.notify_gone(&id, &newer.address);
    assert!(t.target(&n, &p).is_none());

    // Turned off.
    assert!(set(&mut t, &id, newer.clone()));
    assert!(t.target(&n, &p).is_some());
    assert!(t.e.notify_set(&id, "c2", None).ok);
    assert!(t.target(&n, &p).is_none());

    // Revoked, and paired again: it has to say so anew.
    assert!(set(&mut t, &id, newer.clone()));
    t.e.revoke_device("phone").unwrap();
    assert!(t.target(&n, &p).is_none());
    assert!(
        t.e.store
            .notify_settings()
            .unwrap()
            .iter()
            .all(|s| s.0 != id)
    );
}

#[test]
fn a_notification_replaces_the_sessions_earlier_one_but_not_what_was_discarded() {
    let mut t = Told::new();
    let p = t.phone("phone", &["answer", "done"]);
    let q = t.phone("other", &["answer", "done"]);
    let replaces = |t: &Told, n: &Notice, d: &Phone| t.target(n, d).unwrap().replaces;
    let mut w = launched(&mut t.e);
    deliver(&mut t.e, &mut w, "go");
    let _p = permission(&mut t.e, "t1", "a");
    let n = t.only();
    let approval = replaces(&t, &n, &p);
    assert_ne!(approval, replaces(&t, &n, &q), "each device its own");
    decide(&mut t.e, 1);
    turn_ends(&mut t.e);
    let n = t.only();
    assert_eq!(replaces(&t, &n, &p), approval);
    t.e.note_undelivered_of(SID, &p.d.rec.id);
    t.e.commit();
    let n = t.only();
    assert_ne!(replaces(&t, &n, &p), approval);
}

#[test]
fn it_says_the_sessions_name_without_secrets() {
    let mut t = Told::new();
    let p = t.phone("phone", &["done"]);
    let mut w = launched(&mut t.e);
    deliver(&mut t.e, &mut w, "go");
    turn_ends(&mut t.e);
    let n = t.only();
    let title = |t: &Told| t.target(&n, &p).unwrap().title;
    let set = |t: &mut Told, text: &str| {
        t.e.sessions.get_mut(SID).unwrap().rec.label = Some(text.into());
    };
    set(&mut t, "Fix the login tests");
    assert_eq!(title(&t).as_deref(), Some("Fix the login tests"));
    set(&mut t, "use ghp_0123456789abcdefghijklmnopqrstuvwxyz");
    let masked = title(&t).unwrap();
    assert!(!masked.contains("ghp_0123456789"), "{masked}");
    set(&mut t, &"あ".repeat(400));
    assert!(title(&t).unwrap().len() <= denrei_proto::notify::MAX_TITLE);
    set(&mut t, "  ");
    assert_eq!(title(&t), None);
}

#[test]
fn a_device_paired_again_isnt_told_of_what_came_before() {
    let mut t = Told::new();
    let mut p = t.phone("phone", &["done"]);
    let mut w = launched(&mut t.e);
    deliver(&mut t.e, &mut w, "go");
    turn_ends(&mut t.e);
    let n = t.only();
    let before = to(&p);
    assert_eq!(t.e.notice_devices(&n), std::slice::from_ref(&before));
    t.e.revoke_device("phone").unwrap();
    p.d.rec.added_at += 1;
    t.e.enroll_device(&mut p.d.rec).unwrap();
    t.e.confirm_enrollment(&p.d.rec);
    assert_ne!(to(&p), before);
    t.says(&p, &["done"]);
    assert!(
        t.e.notice_target(&n, &before).is_none(),
        "a try that waited"
    );
    let mut n = n;
    n.at = p.d.rec.added_at - 1;
    assert!(t.devices(&n).is_empty(), "one not yet tried");
    n.at += 1;
    assert_eq!(t.devices(&n).len(), 1);
}

#[test]
fn a_mac_whose_database_failed_tells_nothing_more() {
    let mut t = Told::new();
    let p = t.phone("phone", &["done"]);
    let mut w = launched(&mut t.e);
    deliver(&mut t.e, &mut w, "go");
    turn_ends(&mut t.e);
    let n = t.only();
    assert!(t.target(&n, &p).is_some());
    t.e.store_failed = true;
    assert!(t.devices(&n).is_empty());
    assert!(t.target(&n, &p).is_none());
}

#[test]
fn who_sent_an_instruction_is_known_without_its_commands_record() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let open = || Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    let (host, p) = {
        let mut t = Told::of(open());
        let p = t.phone("phone", &["answer"]);
        let mut w = launched(&mut t.e);
        deliver(&mut t.e, &mut w, "go");
        assert!(t.send_from(&p, "and then").ok);
        (t.host.clone(), p)
    };
    // It waited for longer than commands are remembered.
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute("DELETE FROM commands_seen", [])
        .unwrap();
    let mut e = open();
    let (tx, mut rx) = mpsc::unbounded_channel();
    e.set_notices(tx, &host).unwrap();
    let n = rx.try_recv().unwrap();
    assert_eq!(devices(&e, &n), [p.d.rec.id]);
}
