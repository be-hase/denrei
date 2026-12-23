//! Side chats of a Codex session: an ephemeral fork of its thread, on a connection of its own.

use super::*;
use denrei_proto::{SidePartial, SideState};

const SIDE: &str = "5f0c1a3e-0000-4000-8000-000000000001";
/// The ephemeral fork of the thread, and a subagent a turn of it starts.
pub(super) const FORK: &str = "019b2c4d-0000-7000-8000-0000000000ff";
pub(super) const KID: &str = "019b2c4d-0000-7000-8000-0000000000fe";

impl Rig {
    fn ask(&self, text: &str) {
        let r = self.command(CommandOp::SideAsk {
            s: SID.into(),
            side: SIDE.into(),
            text: text.into(),
        });
        assert!(r.ok, "{r:?}");
    }

    fn said(&self) -> Vec<(SideState, Option<String>)> {
        lock(&self.engine)
            .events_page(SID, 0)
            .into_iter()
            .filter_map(|ev| match ev.body {
                EventBody::SideUpdated {
                    state,
                    question,
                    answer,
                    reason,
                    ..
                } => Some((state, question.or(answer).or(reason))),
                _ => None,
            })
            .collect()
    }

    /// What the launch keeps of what its thread's turns started.
    fn work_kept(&self) -> Vec<crate::store::CodexWork> {
        lock(&self.engine).launch_work(SID)
    }

    async fn until_said(&self, n: usize) -> (SideState, Option<String>) {
        let end = Instant::now() + WAIT;
        while self.said().len() < n {
            assert!(Instant::now() < end, "never said: {:?}", self.said());
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        self.said()[n - 1].clone()
    }
}

impl Server {
    fn on_fork(&self, method: &str, mut p: Value) {
        p["threadId"] = json!(FORK);
        self.note(method, p);
    }

    /// `turn/start` on the fork, answered: the text it was given.
    async fn asked_in(&mut self, turn: &str) -> String {
        let (id, p) = self.call("turn/start").await;
        assert_eq!(p["threadId"], FORK);
        assert_eq!(p["approvalPolicy"], "never");
        assert_eq!(
            p["sandboxPolicy"],
            json!({"type": "readOnly", "networkAccess": false})
        );
        self.reply(&id, json!({"turn": {"id": turn, "status": "inProgress"}}));
        self.on_fork("turn/started", json!({"turn": {"id": turn}}));
        p["input"][0]["text"].as_str().unwrap().to_owned()
    }

    fn says(&self, turn: &str, text: &str) {
        self.on_fork(
            "item/completed",
            json!({"turnId": turn, "item": {"type": "agentMessage", "id": "m", "text": text}}),
        );
        self.on_fork(
            "turn/completed",
            json!({"turn": {"id": turn, "status": "completed"}}),
        );
    }

    async fn forked(&mut self) {
        let (id, p) = self.call("thread/fork").await;
        assert_eq!(
            p,
            json!({"threadId": THREAD, "ephemeral": true, "excludeTurns": true,
                "experimentalPredictionMode": true, "config": {"thread_unload_delay_secs": 1}})
        );
        self.reply(&id, json!({"thread": {"id": FORK, "ephemeral": true}}));
    }

    /// The look at what commands `thread` has running, answered with `n` of them.
    async fn commands_of(&mut self, thread: &str, n: usize) {
        let (id, p) = self.call("thread/backgroundTerminals/list").await;
        assert_eq!(p["threadId"], thread);
        let data: Vec<Value> = (0..n).map(|i| json!({"itemId": i.to_string()})).collect();
        self.reply(&id, json!({"data": data, "nextCursor": null}));
    }

    /// `turn/interrupt` of `turn` in `thread`, answered, and the turn over.
    async fn interrupted(&mut self, thread: &str, turn: &str) {
        let (id, p) = self.call("turn/interrupt").await;
        assert_eq!(p, json!({"threadId": thread, "turnId": turn}));
        self.reply(&id, json!({}));
        self.note(
            "turn/completed",
            json!({"threadId": thread, "turn": {"id": turn, "status": "interrupted"}}),
        );
    }

    async fn let_go(&mut self) {
        let (id, p) = self.call("thread/unsubscribe").await;
        assert_eq!(p["threadId"], FORK);
        self.reply(&id, json!({"status": "unsubscribed"}));
    }
}

#[tokio::test]
async fn a_side_question_is_answered_on_a_fork_as_it_is_written() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (main, _) = rig.running("build it", "t1").await;
    let mut partials = lock(&rig.engine).subscribe_side();
    rig.ask("what runs?");
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    // A fork that is let go of at once isn't known to it, nor one that keeps the cache.
    for keys in [5, 4] {
        let (id, p) = c.call("thread/fork").await;
        assert_eq!(p["experimentalPredictionMode"], true);
        assert_eq!(p.as_object().unwrap().len(), keys);
        c.fail(&id, "unknown field");
    }
    let (id, p) = c.call("thread/fork").await;
    assert_eq!(
        p,
        json!({"threadId": THREAD, "ephemeral": true, "excludeTurns": true})
    );
    c.reply(&id, json!({"thread": {"id": FORK, "ephemeral": true}}));
    let text = c.asked_in("s1").await;
    assert!(text.starts_with("This is a side chat"), "{text}");
    assert!(text.ends_with("\n\nwhat runs?"), "{text}");
    let delta = |item: &str, text: &str| {
        c.on_fork(
            "item/agentMessage/delta",
            json!({"turnId": "s1", "itemId": item, "delta": text}),
        );
    };
    // What it says on the way isn't the answer, and its last word waits.
    delta("m0", "Let me look.\n");
    delta("m1", "It builds, with ghp_abcdefghijklmnopq");
    let shown: SidePartial = tokio::time::timeout(WAIT, partials.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (shown.side.as_str(), shown.text.as_str()),
        (SIDE, "It builds, with ")
    );
    // Nothing of a side chat asks anyone, and no other turn runs in it.
    c.ask(
        9,
        "item/commandExecution/requestApproval",
        json!({"threadId": FORK, "turnId": "s1"}),
    );
    c.error(9).await;
    c.on_fork("turn/started", json!({"turn": {"id": "goal"}}));
    c.interrupted(FORK, "goal").await;
    c.says("s1", "It builds, with ghp_abcdefghijklmnopqrstuvwxyz0123");
    assert_eq!(
        rig.until_said(2).await,
        (
            SideState::Answered,
            Some("It builds, with [REDACTED]".into())
        )
    );
    assert_eq!(
        lock(&rig.engine).session_approvals(SID),
        0,
        "an approval was shown"
    );
    c.commands_of(FORK, 0).await;
    // The next one goes to the same fork.
    rig.ask("why?");
    assert_eq!(c.asked_in("s2").await, "why?");
    c.says("s2", "To test it.");
    rig.until_said(4).await;
    c.commands_of(FORK, 0).await;
    // Once the conversation has gone on, to a new one, which is told of both.
    main.reply_text("t1", "Built.");
    main.completed("t1");
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    rig.ask("and?");
    c.let_go().await;
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    c.forked().await;
    let text = c.asked_in("s3").await;
    assert!(
        text.contains("Q: why?\nA: To test it.\n\nThe question now:\n\nand?"),
        "{text}"
    );
    c.says("s3", "Done.");
    rig.until_said(6).await;
    rig.driver.abort();
}

#[tokio::test]
async fn a_question_given_up_leaves_nothing_running() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let _main = rig.running("build it", "t1").await;
    rig.ask("a long story?");
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    c.forked().await;
    c.asked_in("s1").await;
    // Its turn starts a subagent, which runs a turn and a command; another client's thread
    // starts one too.
    c.on_fork(
        "item/completed",
        json!({"turnId": "s1", "item": {"type": "collabAgentToolCall", "id": "i",
            "tool": "spawnAgent", "status": "completed", "receiverThreadIds": [KID]}}),
    );
    for (thread, turn, root) in [(KID, "k1", "s1"), ("another", "x1", "x0")] {
        c.note(
            "turn/started",
            json!({"threadId": thread, "turn": {"id": turn, "rootTurnId": root}}),
        );
    }
    assert!(
        rig.command(CommandOp::SideCancel {
            s: SID.into(),
            side: SIDE.into()
        })
        .ok
    );
    assert_eq!(rig.said().last().unwrap().0, SideState::Cancelled);
    let mut ended = Vec::new();
    for _ in 0..2 {
        let (id, p) = c.call("turn/interrupt").await;
        c.reply(&id, json!({}));
        c.note(
            "turn/completed",
            json!({"threadId": p["threadId"], "turn": {"id": p["turnId"], "status": "interrupted"}}),
        );
        ended.push(p["turnId"].as_str().unwrap().to_owned());
    }
    ended.sort();
    assert_eq!(ended, ["k1", "s1"]);
    c.commands_of(KID, 1).await;
    let (id, p) = c.call("thread/backgroundTerminals/clean").await;
    assert_eq!(p["threadId"], KID);
    c.reply(&id, json!({}));
    c.commands_of(FORK, 0).await;
    // Looked at again until nothing is left.
    c.commands_of(KID, 0).await;
    c.commands_of(FORK, 0).await;
    assert_eq!(rig.turn(), TurnState::Running);
    // The fork answers the next one.
    rig.ask("a short one?");
    assert_eq!(c.asked_in("s2").await, "a short one?");
    c.says("s2", "Yes.");
    rig.until_said(4).await;
    rig.driver.abort();
}

/// End while an answer is on its way: the side chat ends with the session, and End neither
/// waits for it nor finds it among what the session left.
#[tokio::test]
async fn end_ends_the_side_chat_too() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut main, p) = rig.running("build it", "t1").await;
    rig.runs("t1", p["clientUserMessageId"].clone());
    let mut events = lock(&rig.engine).subscribe();
    rig.ask("what runs?");
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    c.forked().await;
    c.asked_in("s1").await;
    // A command of the side chat's isn't the session's: it isn't in what the launch keeps.
    c.on_fork(
        "item/started",
        json!({"turnId": "s1", "item": {"type": "commandExecution", "id": "side-command",
            "command": "cat x", "source": "unifiedExecStartup", "status": "inProgress"}}),
    );
    end(&rig);
    assert_eq!(
        rig.said().last().unwrap(),
        &(
            SideState::Failed,
            Some(Text::session_ending().english().to_owned())
        )
    );
    c.interrupted(FORK, "s1").await;
    c.commands_of(FORK, 0).await;
    c.let_go().await;
    rig.until_ended().await;
    assert_eq!(rig.work().ended, ["t1"]);
    assert!(rig.work_kept().is_empty());
    main.call("thread/unsubscribe").await;
    let evs = drain(&mut events);
    for code in [
        "launch.stop_failed",
        "session.left_at_mac",
        "turn.stop_failed",
    ] {
        assert!(notices(&evs, code).is_empty(), "{evs:?}");
    }
    rig.driver.abort();
}

/// A side chat has a thread of its own: the session's is let go of when idle all the same.
#[tokio::test]
async fn a_side_question_doesnt_keep_the_thread() {
    let mut rig = Rig::new(Duration::from_millis(200));
    let (mut main, _) = rig.running("build it", "t1").await;
    main.completed("t1");
    rig.ask("slow?");
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    c.forked().await;
    c.asked_in("s1").await;
    main.call("thread/unsubscribe").await;
    c.says("s1", "Yes.");
    rig.until_said(2).await;
    rig.driver.abort();
}

#[tokio::test]
async fn a_failed_turn_and_a_lost_connection_say_why() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let _main = rig.running("build it", "t1").await;
    rig.ask("one?");
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    c.forked().await;
    c.asked_in("s1").await;
    c.on_fork(
        "turn/completed",
        json!({"turn": {"id": "s1", "status": "failed", "error": {"message": "usage limit"}}}),
    );
    assert_eq!(
        rig.until_said(2).await,
        (SideState::Failed, Some("usage limit".into()))
    );
    c.commands_of(FORK, 0).await;
    rig.ask("two?");
    c.asked_in("s2").await;
    drop(c);
    let (state, why) = rig.until_said(4).await;
    assert_eq!(state, SideState::Failed);
    assert_eq!(
        why,
        Some(Text::codex_connection_lost().english().to_owned())
    );
    // What may go on is ended over a new connection.
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    let (id, p) = c.call("turn/interrupt").await;
    assert_eq!(p, json!({"threadId": FORK, "turnId": "s2"}));
    c.fail(&id, "no active turn to interrupt");
    c.commands_of(FORK, 0).await;
    // The next question gets a fork of its own.
    rig.ask("three?");
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    c.forked().await;
    c.asked_in("s3").await;
    c.says("s3", "Yes.");
    rig.until_said(6).await;
    c.commands_of(FORK, 0).await;
    // Lost with nothing running: nothing is asked for it.
    drop(c);
    assert!(
        tokio::time::timeout(Duration::from_millis(300), rig.conns.recv())
            .await
            .is_err()
    );
    rig.driver.abort();
}

#[tokio::test]
async fn a_conversation_with_nothing_said_yet_is_no_error() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let _main = rig.running("build it", "t1").await;
    rig.ask("hello?");
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    for _ in 0..3 {
        let (id, _) = c.call("thread/fork").await;
        c.fail(&id, "no rollout found for thread id x");
    }
    let (id, p) = c.call("thread/start").await;
    assert_eq!(
        (&p["ephemeral"], &p["sandbox"]),
        (&json!(true), &json!("read-only"))
    );
    c.reply(&id, json!({"thread": {"id": FORK, "ephemeral": true}}));
    c.asked_in("s1").await;
    c.says("s1", "Hello.");
    assert_eq!(
        rig.until_said(2).await,
        (SideState::Answered, Some("Hello.".into()))
    );
    rig.driver.abort();
}
