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

#[test]
fn a_mode_goes_to_the_thread_with_its_model() {
    let settings = denrei_proto::LaunchSettings {
        model: None,
        effort: Some("high".into()),
        mode: Some("plan".into()),
    };
    let sends = std::sync::atomic::AtomicUsize::new(0);
    let on_send = || {
        sends.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    };
    let mut c = ModeUpdate::new(T, &settings, &on_send);
    let first: Value = serde_json::from_str(&c.start()).unwrap();
    assert_eq!(first["method"], "initialize");
    assert_eq!(first["params"]["capabilities"]["experimentalApi"], true);
    let next = sent(c.on(&json!({"id": 0, "result": {}})));
    assert_eq!(next[0]["method"], "initialized");
    assert_eq!(next[1]["method"], "thread/resume");
    assert_eq!(next[1]["params"]["excludeTurns"], true);
    // A turn still ending: the update waits until the thread is idle.
    assert!(
        sent(c.on(
            &json!({"id": 1, "result": {"model": "gpt-a", "reasoningEffort": "low",
        "thread": {"id": T, "status": {"type": "active", "activeFlags": []}}}})
        ))
        .is_empty()
    );
    assert!(!c.maybe_applied());
    assert_eq!(sends.load(std::sync::atomic::Ordering::SeqCst), 0);
    // The model the thread runs, the effort chosen.
    let next = sent(c.on(&json!({"method": "thread/status/changed",
        "params": {"threadId": T, "status": {"type": "idle"}}})));
    assert_eq!(sends.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(c.maybe_applied());
    assert_eq!(next[0]["method"], "thread/settings/update");
    assert_eq!(
        next[0]["params"],
        json!({"threadId": T, "approvalPolicy": "on-request", "approvalsReviewer": "user",
            "effort": "high",
            "collaborationMode": {"mode": "plan", "settings": {
                "model": "gpt-a", "reasoning_effort": "high", "developer_instructions": null}}})
    );
    assert_eq!(c.on(&json!({"id": 2, "result": {}})), Next::Done(Ok(())));
    // `auto`: Codex's reviewer, the default collaboration mode, the model chosen.
    let settings = denrei_proto::LaunchSettings {
        model: Some("gpt-b".into()),
        effort: None,
        mode: Some("auto".into()),
    };
    let c = ModeUpdate::new(T, &settings, &on_send);
    let p = c.update("gpt-b", None);
    assert_eq!(p["approvalsReviewer"], "auto_review");
    assert_eq!(p["collaborationMode"]["mode"], "default");
    assert_eq!(p["model"], "gpt-b");
    // An older Codex without the method says so: it took nothing.
    let mut c = ModeUpdate::new(T, &settings, &on_send);
    sent(c.on(&json!({"id": 0, "result": {}})));
    let next = sent(c.on(
        &json!({"id": 1, "result": {"model": "gpt-a", "thread": {"status": {"type": "idle"}}}}),
    ));
    assert_eq!(next[0]["method"], "thread/settings/update");
    assert!(c.maybe_applied());
    assert_eq!(
        c.on(&json!({"id": 2, "error": {"code": -32601, "message": "method not found"}})),
        Next::Done(Err(Text::plain("thread/settings/update: method not found")))
    );
    assert!(!c.maybe_applied());
}

#[test]
fn a_thread_to_resume_must_be_known_idle_and_not_written_lately() {
    let dir = tempfile::tempdir().unwrap();
    let rollout = dir.path().join("rollout.jsonl");
    std::fs::write(&rollout, "{}\n").unwrap();
    let old = std::time::SystemTime::now() - Duration::from_secs(10 * 60);
    std::fs::File::options()
        .write(true)
        .open(&rollout)
        .unwrap()
        .set_modified(old)
        .unwrap();
    let path = rollout.to_str().unwrap();
    let read = |status: Value, path: Value| {
        let mut c = ThreadIdle {
            thread: "01a29b1c-2614-7d71-9349-f4a87b8c52f6",
        };
        let _ = c.on(&json!({"id": 0, "result": {}}));
        match c.on(&json!({"id": 1, "result": {"thread": {"status": status, "path": path}}})) {
            Next::Done(r) => r,
            n => panic!("{n:?}"),
        }
    };
    assert_eq!(read(json!({"type": "notLoaded"}), json!(path)), Ok(()));
    assert_eq!(read(json!({"type": "idle"}), json!(path)), Ok(()));
    assert_eq!(
        read(json!({"type": "active", "activeFlags": []}), json!(path)),
        Err(Text::resume_running())
    );
    // A status not known to be idle, or none: it can't be told.
    for status in [
        json!({"type": "systemError"}),
        json!({"type": "new"}),
        json!(null),
    ] {
        assert_eq!(read(status, json!(path)), Err(Text::history_unreadable()));
    }
    // Without its rollout, or one that isn't a regular file, it can't be told either.
    assert_eq!(
        read(json!({"type": "idle"}), json!(null)),
        Err(Text::history_unreadable())
    );
    let link = dir.path().join("link.jsonl");
    std::os::unix::fs::symlink(&rollout, &link).unwrap();
    assert_eq!(
        read(json!({"type": "idle"}), json!(link.to_str().unwrap())),
        Err(Text::history_unreadable())
    );
    // Written to lately: another process may run it.
    std::fs::write(&rollout, "{}\n{}\n").unwrap();
    assert_eq!(
        read(json!({"type": "notLoaded"}), json!(path)),
        Err(Text::resume_recent())
    );
}
