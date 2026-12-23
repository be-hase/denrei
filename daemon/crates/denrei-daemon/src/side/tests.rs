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

#[test]
fn what_may_be_part_of_a_secret_isnt_shown_yet() {
    assert_eq!(settled("the key is sk-abcdef"), "the key is ");
    assert_eq!(settled("the key is sk-abcdef "), "the key is sk-abcdef ");
    // Text without spaces shows as it comes.
    assert_eq!(settled("設定は config.rs にあ"), "設定は config.rs にあ");
    assert_eq!(settled("設定は config.r"), "設定は ");
    let key = "a\n-----BEGIN RSA PRIVATE KEY-----\nabc\n";
    assert_eq!(settled(key), "a\n");
    let whole = format!("{key}-----END RSA PRIVATE KEY-----\n");
    assert_eq!(settled(&whole), whole);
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
