//! Side chats of a Claude Code session: asked in the daemon's process, and on a fork when
//! none answers.

use super::*;
use denrei_proto::SideState;
use std::os::unix::fs::PermissionsExt;

const SIDE: &str = "5f0c1a3e-0000-4000-8000-000000000001";

impl Rig {
    fn ask(&self, side: &str, text: &str) -> CommandResult {
        self.command(CommandOp::SideAsk {
            s: SID.into(),
            side: side.into(),
            text: text.into(),
        })
    }

    /// The states, answers and reasons of the side chats' events so far.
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

    /// A `claude` whose forks answer "from a fork", with their arguments and then what comes
    /// to their input in `asked`.
    fn forks_answer(&self) -> std::path::PathBuf {
        let bin = self._dir.path().join("bin/claude");
        let asked = self._dir.path().join("asked");
        std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
        std::fs::write(
            &bin,
            format!(
                "#!/bin/sh\nread -r q\n\
                 {{ for a in \"$@\"; do printf '%s\\n' \"$a\"; done; printf '%s\\n' \"$q\"; }} > '{}'\n\
                 echo '{{\"type\":\"result\",\"is_error\":false,\"result\":\"from a fork\"}}'\n",
                asked.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        asked
    }
}

/// What a fork was given: its arguments, a line each, and the question.
fn given(asked: &std::path::Path) -> (String, String) {
    let all = std::fs::read_to_string(asked).unwrap();
    let (args, input) = all.trim_end().rsplit_once('\n').unwrap();
    let m: Value = serde_json::from_str(input).unwrap();
    (format!("{args}\n"), user_text(&m).unwrap().to_owned())
}

fn answer(m: &Value, text: &str) -> Value {
    json!({"type": "control_response", "response": {"subtype": "success",
        "request_id": m["request_id"], "response": {"response": text, "synthetic": false}}})
}

fn unsupported(m: &Value) -> Value {
    json!({"type": "control_response", "response": {"subtype": "error",
        "request_id": m["request_id"], "error": "Unsupported control request subtype: side_question",
        "error_code": "unsupported_request"}})
}

#[tokio::test]
async fn a_side_question_is_answered_during_a_turn_and_a_second_knows_the_first() {
    let mut rig = Rig::new(Duration::from_secs(600));
    rig.launch("build it");
    let mut p = rig.proc().await;
    p.read().await.unwrap();
    p.write(init(&rig.repo)).await;
    let r = rig.ask(SIDE, " what runs? ");
    assert!(r.ok, "{r:?}");
    let m = p.read().await.unwrap();
    assert_eq!(
        m["request"],
        json!({"subtype": "side_question", "question": "what runs?"})
    );
    // One at a time in a side chat; two at once in a session.
    assert_eq!(rig.ask(SIDE, "more?").code.as_deref(), Some("busy"));
    assert!(rig.ask("another", "and?").ok);
    assert_eq!(rig.ask("a-third", "or?").code.as_deref(), Some("busy"));
    let other = p.read().await.unwrap();
    p.write(answer(&m, "make, with ghp_abcdefghijklmnopqrstuvwxyz0123"))
        .await;
    assert_eq!(
        rig.until_said(3).await,
        (SideState::Answered, Some("make, with [REDACTED]".into()))
    );
    p.write(answer(&other, "yes")).await;
    rig.until_said(4).await;
    assert_eq!(rig.turn(), TurnState::Running);
    assert!(rig.ask(SIDE, "why?").ok);
    let m = p.read().await.unwrap();
    assert_eq!(
        m["request"]["history"],
        json!([{"question": "what runs?", "response": "make, with [REDACTED]"}])
    );
    p.write(answer(&m, "to build")).await;
    rig.until_said(6).await;
    // The turn went on by itself, and the timeline has nothing of it.
    p.write(result("built")).await;
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    rig.driver.abort();
}

#[tokio::test]
async fn a_side_question_starts_the_process_and_keeps_it_until_it_is_answered() {
    let mut rig = Rig::new(Duration::from_millis(100));
    rig.launch("go");
    let mut p = rig.proc().await;
    p.read().await.unwrap();
    p.write(init(&rig.repo)).await;
    p.write(result("done")).await;
    // Idle: it is let go of.
    let m = p.read().await.unwrap();
    assert_eq!(m["request"]["subtype"], "initialize");
    p.write(
        json!({"type": "control_response", "response": {"subtype": "success",
        "request_id": m["request_id"], "response": {"work_in_flight":
            {"background_tasks": 0, "session_crons": 0, "busy": false}}}}),
    )
    .await;
    assert_eq!(p.read().await, None);
    p.exit(None);
    rig.until("it is let go of", |e| {
        e.session(SID).unwrap().launch.unwrap().held.as_deref() == Some("released")
    })
    .await;
    rig.write_transcript();
    assert!(rig.ask(SIDE, "what was done?").ok);
    // Asked once the process has said which Claude Code it is.
    let mut p = rig.proc().await;
    assert!(p.spec.resume);
    let m = p.read().await.unwrap();
    assert_eq!(m["request"]["subtype"], "side_question");
    // It isn't idle meanwhile.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(rig.held().as_deref(), Some("daemon"));
    p.write(answer(&m, "nothing")).await;
    assert_eq!(
        rig.until_said(2).await,
        (SideState::Answered, Some("nothing".into()))
    );
    // Then it is again.
    assert_eq!(p.read().await.unwrap()["request"]["subtype"], "initialize");
    rig.driver.abort();
}

#[tokio::test]
async fn a_question_given_up_is_taken_back() {
    let mut rig = Rig::new(Duration::from_secs(600));
    rig.launch("go");
    let mut p = rig.proc().await;
    p.read().await.unwrap();
    assert!(rig.ask(SIDE, "long?").ok);
    let m = p.read().await.unwrap();
    let evs = lock(&rig.engine).events_page(SID, 0);
    let asked = evs.into_iter().rev().find_map(|ev| match ev.body {
        EventBody::SideUpdated { command_id, .. } => Some(command_id),
        _ => None,
    });
    let cancel = |asked: &str| {
        rig.command(CommandOp::SideCancel {
            s: SID.into(),
            side: SIDE.into(),
            asked: asked.into(),
        })
    };
    // One of a question before it does nothing.
    let r = cancel("an-earlier-one");
    assert_eq!(r.text().unwrap().code(), Some("nothing_running"));
    assert_eq!(rig.said().len(), 1);
    assert!(cancel(&asked.unwrap()).ok);
    let cancel = p.read().await.unwrap();
    assert_eq!(
        cancel,
        json!({"type": "control_cancel_request", "request_id": m["request_id"]})
    );
    // An answer that crossed it is past.
    p.write(answer(&m, "too late")).await;
    assert!(rig.ask(SIDE, "short?").ok);
    let m = p.read().await.unwrap();
    assert!(m["request"].get("history").is_none());
    p.write(answer(&m, "yes")).await;
    rig.until_said(4).await;
    let states: Vec<_> = rig.said().iter().map(|(s, _)| *s).collect();
    assert_eq!(
        states,
        [
            SideState::Asking,
            SideState::Cancelled,
            SideState::Asking,
            SideState::Answered
        ]
    );
    // Cleared, the next question knows nothing of it.
    assert!(
        rig.command(CommandOp::SideClear {
            s: SID.into(),
            side: SIDE.into()
        })
        .ok
    );
    assert!(rig.ask(SIDE, "again?").ok);
    assert!(p.read().await.unwrap()["request"].get("history").is_none());
    rig.driver.abort();
}

#[tokio::test]
async fn without_an_answer_of_the_process_a_fork_answers() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let asked = rig.forks_answer();
    rig.launch("go");
    let mut p = rig.proc().await;
    p.read().await.unwrap();
    // It doesn't know the request.
    assert!(rig.ask(SIDE, "why?").ok);
    let m = p.read().await.unwrap();
    p.write(unsupported(&m)).await;
    assert_eq!(
        rig.until_said(2).await,
        (SideState::Answered, Some("from a fork".into()))
    );
    let (args, question) = given(&asked);
    assert!(
        args.contains("--fork-session\n") && args.contains("--tools=\n"),
        "{args}"
    );
    assert!(question.ends_with("\n\nwhy?"), "{question}");
    // It goes before it answers; the fork is told of the first question.
    assert!(rig.ask(SIDE, "and now?").ok);
    p.read().await.unwrap();
    p.exit(Some(Text::plain("crashed")));
    drop(p);
    rig.until_said(4).await;
    // Any process of the Mac can read another's arguments: the questions are in none.
    let (args, question) = given(&asked);
    assert!(
        question.ends_with("Q: why?\nA: from a fork\n\nThe question now:\n\nand now?"),
        "{question}"
    );
    assert!(!args.contains("why?") && !args.contains("now?"), "{args}");
    rig.driver.abort();
}

#[tokio::test]
async fn btw_is_asked_the_same_way_and_answered_in_the_timeline() {
    let mut rig = Rig::new(Duration::from_secs(600));
    rig.launch("go");
    let mut p = rig.proc().await;
    p.read().await.unwrap();
    let r = rig.command(CommandOp::SessionCommand {
        s: SID.into(),
        name: "btw".into(),
        args: Some("which file?".into()),
    });
    assert!(r.ok, "{r:?}");
    let m = p.read().await.unwrap();
    assert_eq!(m["request"]["question"], "which file?");
    p.write(answer(&m, "`config.rs`")).await;
    let end = Instant::now() + WAIT;
    let out = loop {
        let evs = lock(&rig.engine).events_page(SID, 0);
        let out = evs.into_iter().find_map(|ev| match ev.body {
            EventBody::CommandOutput {
                name, args, text, ..
            } => Some((name, args, text)),
            _ => None,
        });
        if let Some(out) = out {
            break out;
        }
        assert!(Instant::now() < end, "no answer");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert_eq!(
        out,
        (
            "btw".into(),
            Some("which file?".into()),
            "`config.rs`".into()
        )
    );
    assert!(rig.said().is_empty());
    rig.driver.abort();
}

#[tokio::test]
async fn an_ended_session_answers_nothing() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let asked = rig.forks_answer();
    rig.launch("go");
    let mut p = rig.proc().await;
    p.read().await.unwrap();
    assert!(rig.ask(SIDE, "why?").ok);
    let question = p.read().await.unwrap();
    assert!(
        rig.command(CommandOp::SessionEnd {
            s: Some(SID.into()),
            launch: None
        })
        .ok
    );
    // Its turn is interrupted, the question taken back, and its input closed: it doesn't stay
    // for either.
    let mut sent = p.read().await.unwrap();
    assert_eq!(sent["request"]["subtype"], "interrupt");
    while sent["request"]["subtype"] == "interrupt" {
        sent = p.read().await.unwrap();
    }
    assert_eq!(
        sent,
        json!({"type": "control_cancel_request", "request_id": question["request_id"]})
    );
    assert_eq!(p.read().await, None);
    p.exit(None);
    rig.until("the session is off", |e| !e.session(SID).unwrap().rc)
        .await;
    let (state, why) = rig.until_said(2).await;
    assert_eq!(state, SideState::Failed);
    assert!(why.is_some());
    assert_eq!(rig.ask(SIDE, "still?").code.as_deref(), Some("rc_off"));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(rig.said().len(), 2);
    assert!(!asked.exists(), "a fork was asked for an ended session");
    rig.driver.abort();
}

#[tokio::test]
async fn a_side_question_beside_the_desktop_app_is_the_processs_unless_it_missed_something() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let mut p = after_a_turn(&mut rig).await;
    let asked = rig.forks_answer();
    // The app shows the conversation, idle: the process answers.
    at_mac(&rig, "claude-desktop", "idle");
    assert!(rig.ask(SIDE, "what did you do?").ok);
    let m = p.read().await.unwrap();
    assert_eq!(m["request"]["subtype"], "side_question");
    p.write(answer(&m, "went")).await;
    assert_eq!(
        rig.until_said(2).await,
        (SideState::Answered, Some("went".into()))
    );
    assert!(!asked.exists());
    // The app answered since: a fork knows of it, and the process makes way for one that does.
    rig.append_transcript(&[
        record("claude-desktop", "u2", "a1", "user", "from the app"),
        record("claude-desktop", "a2", "u2", "assistant", "to the app"),
    ]);
    assert!(rig.ask(SIDE, "and in the app?").ok);
    assert_eq!(p.read().await, None);
    p.exit(None);
    assert_eq!(
        rig.until_said(4).await,
        (SideState::Answered, Some("from a fork".into()))
    );
    let mut p = rig.proc().await;
    assert!(p.spec.resume);
    // That one is asked the next.
    assert!(rig.ask(SIDE, "and now?").ok);
    let m = p.read().await.unwrap();
    assert_eq!(m["request"]["question"], "and now?");
    rig.driver.abort();
}

#[tokio::test]
async fn a_fork_runs_in_no_other_directory_put_at_the_conversations_path() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let asked = rig.forks_answer();
    rig.launch("go");
    let mut p = rig.proc().await;
    p.read().await.unwrap();
    rig.until("its directory is known", |e| e.runs_in(SID).is_some())
        .await;
    rig.replace_repo();
    assert!(rig.ask(SIDE, "why?").ok);
    let m = p.read().await.unwrap();
    p.write(unsupported(&m)).await;
    let (state, _) = rig.until_said(2).await;
    assert_eq!(state, SideState::Failed);
    assert!(!asked.exists());
    rig.driver.abort();
}
