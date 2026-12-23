//! Side chats of a Codex session: an ephemeral fork of its thread, on a connection of its own.

use super::*;
use denrei_proto::{SidePartial, SideState};

const SIDE: &str = "5f0c1a3e-0000-4000-8000-000000000001";
const FORK: &str = "019b2c4d-0000-7000-8000-0000000000ff";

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

    async fn forked(&mut self, predict: bool) {
        let (id, p) = self.call("thread/fork").await;
        assert_eq!(p["threadId"], THREAD);
        assert_eq!(
            (&p["ephemeral"], &p["excludeTurns"]),
            (&json!(true), &json!(true))
        );
        assert_eq!(p.get("experimentalPredictionMode").is_some(), predict);
        self.reply(&id, json!({"thread": {"id": FORK, "ephemeral": true}}));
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
    // A fork that keeps the cache isn't known to it: one without.
    let (id, p) = c.call("thread/fork").await;
    assert_eq!(p["experimentalPredictionMode"], true);
    c.fail(&id, "unknown field");
    c.forked(false).await;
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
    // The next one goes to the same fork.
    rig.ask("why?");
    assert_eq!(c.asked_in("s2").await, "why?");
    c.says("s2", "To test it.");
    rig.until_said(4).await;
    // Once the conversation has gone on, to a new one, which is told of both.
    main.reply_text("t1", "Built.");
    main.completed("t1");
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    rig.ask("and?");
    let (id, p) = c.call("thread/unsubscribe").await;
    assert_eq!(p["threadId"], FORK);
    c.reply(&id, json!({"status": "unsubscribed"}));
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    c.forked(true).await;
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
async fn a_question_given_up_interrupts_its_turn() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let _main = rig.running("build it", "t1").await;
    rig.ask("a long story?");
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    c.forked(true).await;
    c.asked_in("s1").await;
    assert!(
        rig.command(CommandOp::SideCancel {
            s: SID.into(),
            side: SIDE.into()
        })
        .ok
    );
    // The fake answers it by itself, and ends nothing: the fork goes.
    let (_, p) = c.call("thread/unsubscribe").await;
    assert_eq!(p["threadId"], FORK);
    assert_eq!(rig.said().last().unwrap().0, SideState::Cancelled);
    assert_eq!(rig.turn(), TurnState::Running);
    rig.driver.abort();
}

#[tokio::test]
async fn a_failed_turn_and_a_lost_connection_say_why() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let _main = rig.running("build it", "t1").await;
    rig.ask("one?");
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    c.forked(true).await;
    c.asked_in("s1").await;
    c.on_fork(
        "turn/completed",
        json!({"turn": {"id": "s1", "status": "failed", "error": {"message": "usage limit"}}}),
    );
    assert_eq!(
        rig.until_said(2).await,
        (SideState::Failed, Some("usage limit".into()))
    );
    rig.ask("two?");
    c.asked_in("s2").await;
    drop(c);
    let (state, why) = rig.until_said(4).await;
    assert_eq!(state, SideState::Failed);
    assert_eq!(
        why,
        Some(Text::codex_connection_lost().english().to_owned())
    );
    // The next question connects again.
    rig.ask("three?");
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    c.forked(true).await;
    c.asked_in("s3").await;
    c.says("s3", "Yes.");
    rig.until_said(6).await;
    rig.driver.abort();
}

#[tokio::test]
async fn a_conversation_with_nothing_said_yet_is_no_error() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let _main = rig.running("build it", "t1").await;
    rig.ask("hello?");
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    for _ in 0..2 {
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
