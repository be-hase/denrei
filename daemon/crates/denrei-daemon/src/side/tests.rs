//! What passes a side question on, and shows its answer. The questions themselves are tested
//! with the agents' fakes (`owned/tests/side.rs`, `owned/codex/tests/side.rs`).

use super::*;

fn x(question: &str, answer: &str) -> Exchange {
    Exchange {
        question: question.into(),
        answer: answer.into(),
    }
}

fn ask(
    q: &mut Questions,
    history: Vec<Exchange>,
) -> oneshot::Receiver<Option<Result<String, Text>>> {
    let (answer, rx) = oneshot::channel();
    let (_, given_up) = oneshot::channel();
    q.take(ToProcess {
        run: 1,
        question: "why?".into(),
        history,
        answer,
        given_up,
    });
    rx
}

#[test]
fn the_newest_questions_are_kept_within_the_limits() {
    let mut h: Vec<Exchange> = (0..30).map(|i| x(&i.to_string(), "a")).collect();
    trim(&mut h);
    assert_eq!((h.len(), h[0].question.as_str()), (HISTORY, "10"));
    let big = "a".repeat(HISTORY_BYTES / 2);
    let mut h = vec![x("1", &big), x("2", &big), x("3", "a")];
    trim(&mut h);
    assert_eq!(
        h.iter().map(|x| &x.question).collect::<Vec<_>>(),
        ["2", "3"]
    );
}

#[tokio::test]
async fn a_process_is_asked_with_the_earlier_questions_and_its_answer_is_passed_on() {
    let mut q = Questions::default();
    let rx = ask(&mut q, vec![x("where?", "here")]);
    let (asked, request) = q.due().remove(0);
    assert_eq!(
        request,
        json!({"subtype": "side_question", "question": "why?",
            "history": [{"question": "where?", "response": "here"}]})
    );
    q.sent("r1".into(), asked);
    assert!(!q.answered("r2", &json!({})));
    assert!(q.answered(
        "r1",
        &json!({"subtype": "success", "response": {"response": "because", "synthetic": false}})
    ));
    assert_eq!(rx.await.unwrap(), Some(Ok("because".to_owned())));
    assert!(q.is_empty());
}

#[test]
fn an_answer_that_is_none_says_why() {
    let ok = |v: Value| answer_of(&json!({"subtype": "success", "response": v}));
    assert_eq!(
        ok(json!({"response": null})),
        Some(Err(Text::nothing_said()))
    );
    assert_eq!(
        ok(json!({"response": "(No answer available)", "synthetic": true})),
        Some(Err(Text::plain("(No answer available)")))
    );
    let err = |error: &str, code: Option<&str>| {
        answer_of(&json!({"subtype": "error", "error": error, "error_code": code}))
    };
    assert_eq!(
        err("overloaded", None),
        Some(Err(Text::plain("overloaded")))
    );
    // One that doesn't know the request: another way is tried.
    assert_eq!(
        err("Unsupported control request subtype: side_question", None),
        None
    );
    assert_eq!(err("no", Some("unsupported_request")), None);
}

/// Runs `script` as `codex` for a side chat: its connection, and where it says its pid.
async fn served(dir: &std::path::Path, script: &str) -> crate::owned::codex::Conn {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("codex");
    let script = format!("#!/bin/sh\ncd '{}'\n{script}", dir.display());
    std::fs::write(&bin, script).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let server = Server {
        bins: Bins {
            claude: None,
            codex: Some(bin),
            home: dir.into(),
            claude_config: dir.into(),
        },
    };
    server.connect(dir.to_str().unwrap().into()).await.unwrap()
}

/// The app-server of a side chat gets its limits as arguments, and ends with the connection,
/// also one that doesn't exit as its input closes.
#[tokio::test]
async fn a_side_chats_app_server_ends_with_its_connection() {
    for stays in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let after = if stays {
            "while :; do sleep 1; done"
        } else {
            ""
        };
        let script = format!(
            "for a in \"$@\"; do echo \"$a\" >> args; done\necho $$ > pid\nread l\necho \"$l\"\n\
             while read l; do :; done\n{after}\n"
        );
        let mut c = served(dir.path(), &script).await;
        c.tx.send("hello".into()).unwrap();
        assert_eq!(c.rx.recv().await.as_deref(), Some("hello"));
        let args = std::fs::read_to_string(dir.path().join("args")).unwrap();
        for arg in [
            "app-server",
            "web_search=\"disabled\"",
            "notify=[]",
            "agents.enabled=false",
        ] {
            assert!(args.lines().any(|l| l == arg), "{arg}: {args}");
        }
        assert!(args.contains("--disable\nhooks\n"), "{args}");
        let pid = std::fs::read_to_string(dir.path().join("pid")).unwrap();
        let pid: libc::pid_t = pid.trim().parse().unwrap();
        let runs = || unsafe { libc::kill(pid, 0) } == 0;
        assert!(runs());
        drop(c);
        let end = Instant::now() + Duration::from_secs(5);
        while runs() {
            assert!(Instant::now() < end, "it goes on ({stays})");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}
