use super::*;

const T: &str = "019b2c4d-0000-7000-8000-000000000002";

fn sent(n: Next) -> Vec<Value> {
    match n {
        Next::Send(lines) => lines
            .iter()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect(),
        Next::Done(r) => panic!("done early: {r:?}"),
    }
}

fn note(method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "method": method, "params": params})
}

#[test]
fn a_thread_is_resumed_then_compacted() {
    let mut c = Compaction::new(T);
    let first: Value = serde_json::from_str(&c.start()).unwrap();
    assert_eq!(first["method"], "initialize");
    let next = sent(c.on(&json!({"id": 0, "result": {}})));
    assert_eq!(next[0]["method"], "initialized");
    assert_eq!(next[1]["method"], "thread/resume");
    assert_eq!(next[1]["params"]["threadId"], T);
    assert_eq!(next[1]["params"]["excludeTurns"], true);
    let next =
        sent(c.on(&json!({"id": 1, "result": {"thread": {"id": T, "status": {"type": "idle"}}}})));
    assert_eq!(next[0]["method"], "thread/compact/start");
    assert!(sent(c.on(&json!({"id": 2, "result": {}}))).is_empty());
    // Another thread's turn is none of this one's.
    let other = json!({"turn": {"id": "c1", "status": "failed"}, "threadId": "x"});
    assert!(sent(c.on(&note("turn/completed", other))).is_empty());
    assert!(
        sent(c.on(&note(
            "turn/started",
            json!({"threadId": T, "turn": {"id": "c1", "status": "inProgress"}})
        )))
        .is_empty()
    );
    // The turn the released Stop hook held completes late: none of the compaction's.
    let old = json!({"threadId": T, "turn": {"id": "t0", "status": "completed"}});
    assert!(sent(c.on(&note("turn/completed", old))).is_empty());
    assert!(
        sent(c.on(&note(
            "item/completed",
            json!({"threadId": T, "turnId": "c1", "item": {"type": "contextCompaction"}})
        )))
        .is_empty()
    );
    assert_eq!(
        c.on(&note(
            "turn/completed",
            json!({"threadId": T, "turn": {"id": "c1", "status": "completed"}})
        )),
        Next::Done(Ok(()))
    );
}

#[test]
fn a_turn_still_ending_is_waited_for() {
    let mut c = Compaction::new(T);
    sent(c.on(&json!({"id": 0, "result": {}})));
    let active =
        json!({"id": 1, "result": {"thread": {"status": {"type": "active", "activeFlags": []}}}});
    assert!(sent(c.on(&active)).is_empty());
    // The ending turn's own completion isn't the compaction's.
    assert!(
        sent(c.on(&note(
            "turn/completed",
            json!({"threadId": T, "turn": {"status": "completed"}})
        )))
        .is_empty()
    );
    let idle = note(
        "thread/status/changed",
        json!({"threadId": T, "status": {"type": "idle"}}),
    );
    assert_eq!(sent(c.on(&idle))[0]["method"], "thread/compact/start");
    // Idle may come before the ending turn's completion, which isn't the compaction's
    // either; the compaction's turn is told by its item.
    let late = json!({"threadId": T, "turn": {"id": "t0", "status": "completed"}});
    assert!(sent(c.on(&note("turn/completed", late))).is_empty());
    let item = json!({"threadId": T, "turnId": "c1", "item": {"type": "contextCompaction"}});
    assert!(sent(c.on(&note("item/started", item.clone()))).is_empty());
    assert!(sent(c.on(&note("item/completed", item))).is_empty());
    assert_eq!(
        c.on(&note(
            "turn/completed",
            json!({"threadId": T, "turn": {"id": "c1", "status": "completed"}})
        )),
        Next::Done(Ok(()))
    );
}

#[test]
fn what_fails_is_said() {
    let mut c = Compaction::new(T);
    sent(c.on(&json!({"id": 0, "result": {}})));
    assert_eq!(
        c.on(&json!({"id": 1, "error": {"code": 1, "message": "no rollout found"}})),
        Next::Done(Err(Text::plain("thread/resume: no rollout found")))
    );
    // A turn that ended without compacting, or failed.
    let mut c = Compaction::new(T);
    sent(c.on(&json!({"id": 0, "result": {}})));
    sent(c.on(&json!({"id": 1, "result": {}})));
    let started = json!({"threadId": T, "turn": {"id": "c1", "status": "inProgress"}});
    sent(c.on(&note("turn/started", started)));
    assert_eq!(
        c.on(&note(
            "turn/completed",
            json!({"threadId": T, "turn": {"id": "c1", "status": "completed"}})
        )),
        Next::Done(Err(Text::plain("it didn't compact")))
    );
    let mut c = Compaction::new(T);
    sent(c.on(&json!({"id": 0, "result": {}})));
    sent(c.on(&json!({"id": 1, "result": {}})));
    let started = json!({"threadId": T, "turn": {"id": "c1", "status": "inProgress"}});
    sent(c.on(&note("turn/started", started)));
    let failed = json!({"threadId": T,
        "turn": {"id": "c1", "status": "failed", "error": {"message": "usage limit"}}});
    assert_eq!(
        c.on(&note("turn/completed", failed)),
        Next::Done(Err(Text::plain("usage limit")))
    );
    // A request of the server's is answered no.
    let ask = json!({"jsonrpc": "2.0", "id": 7, "method": "item/commandExecution/requestApproval", "params": {}});
    let answer = sent(c.on(&ask));
    assert_eq!(
        (
            answer[0]["id"].as_u64(),
            answer[0]["error"]["code"].as_i64()
        ),
        (Some(7), Some(-32601))
    );
}

#[test]
fn a_review_is_of_the_changes_or_the_instructions_given() {
    assert_eq!(review_target("  "), json!({"type": "uncommittedChanges"}));
    assert_eq!(
        review_target(" only the parser "),
        json!({"type": "custom", "instructions": "only the parser"})
    );
}

/// A fake `codex app-server` that answers as Codex does: a thread, then a review.
#[tokio::test]
async fn a_review_runs_on_a_thread_of_its_own() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let log = dir.join("log");
    let bin = dir.join("codex");
    std::fs::write(
        &bin,
        format!(
            r#"#!/bin/sh
echo "$@" >> '{log}'
while IFS= read -r line; do
  echo "$line" >> '{log}'
  case $line in
    *'"method":"initialize"'*) echo '{{"id":0,"result":{{}}}}' ;;
    *'"method":"thread/start"'*) echo '{{"id":1,"result":{{"thread":{{"id":"r1"}}}}}}' ;;
    *'"method":"review/start"'*)
      echo '{{"id":2,"result":{{"turn":{{}},"reviewThreadId":"r1"}}}}'
      echo '{{"method":"item/completed","params":{{"threadId":"other","item":{{"type":"exitedReviewMode","review":"not this"}}}}}}'
      echo '{{"method":"item/completed","params":{{"threadId":"r1","item":{{"type":"exitedReviewMode","review":"- [P2] add subtracts"}}}}}}'
      ;;
  esac
done
"#,
            log = log.display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let cwd = dir.to_str().unwrap();
    assert_eq!(review(&bin, cwd, "").await.unwrap(), "- [P2] add subtracts");
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(
        logged.starts_with("app-server --disable hooks\n"),
        "{logged}"
    );
    assert!(
        logged.contains(r#""ephemeral":true"#) && logged.contains(r#""sandbox":"read-only""#),
        "{logged}"
    );
    assert!(logged.contains(r#""approvalPolicy":"never""#), "{logged}");
    assert!(
        logged.contains(r#""target":{"type":"uncommittedChanges"}"#),
        "{logged}"
    );
    // Not where the directory isn't itself any more.
    assert_eq!(
        review(&bin, &format!("{cwd}/."), "").await,
        Err(Text::session_moved())
    );
}
