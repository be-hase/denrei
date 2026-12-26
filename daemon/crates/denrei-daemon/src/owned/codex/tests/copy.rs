//! Going on in a copy of a thread another Codex has open.

use super::*;

/// The thread copied. The copy is `THREAD`.
pub const ORIGINAL: &str = "019b2c4d-0000-7000-8000-00000000abcd";
const ORIGINAL_SID: &str = "codex:019b2c4d-0000-7000-8000-00000000abcd";

fn turn(id: &str, status: &str, items: &[(&str, &str)]) -> Value {
    let items: Vec<Value> = items
        .iter()
        .map(|(kind, text)| match *kind {
            "userMessage" => {
                json!({"type": kind, "id": "u", "content": [{"type": "text", "text": text}]})
            }
            _ => json!({"type": kind, "id": "a", "text": text}),
        })
        .collect();
    let completed = (status == "completed").then_some(1_798_045_460);
    json!({"id": id, "status": status, "items": items, "startedAt": 1_798_045_400,
        "completedAt": completed})
}

fn said(id: &str, prompt: &str, reply: &str) -> Value {
    turn(
        id,
        "completed",
        &[("userMessage", prompt), ("agentMessage", reply)],
    )
}

impl Rig {
    /// A rig that has the rollout of the original too.
    fn with_original() -> Rig {
        let rig = Rig::new(Duration::from_secs(600));
        let rollout = rig.rollout.replace(THREAD, ORIGINAL);
        let meta = json!({"type": "session_meta", "payload": {"id": ORIGINAL, "cwd": rig.repo}});
        std::fs::write(rollout, format!("{meta}\n")).unwrap();
        rig
    }

    fn copy(&self, prompt: &str, mode: Option<&str>) -> CommandResult {
        self.command(CommandOp::LaunchStart {
            agent: Agent::Codex,
            path: self.repo.clone(),
            worktree: false,
            prompt: (!prompt.is_empty()).then(|| prompt.to_owned()),
            attachments: vec![],
            model: None,
            effort: None,
            mode: mode.map(str::to_owned),
            resume: Some(ORIGINAL.into()),
            take_over: None,
            copy: true,
            read: false,
        })
    }

    /// The original resumed from the phone, and refused, since an app has it.
    async fn refused_original(&mut self) {
        let r = self.command(CommandOp::LaunchStart {
            agent: Agent::Codex,
            path: self.repo.clone(),
            worktree: false,
            prompt: Some("go on".into()),
            attachments: vec![],
            model: None,
            effort: None,
            mode: None,
            resume: Some(ORIGINAL.into()),
            take_over: None,
            copy: false,
            read: false,
        });
        assert!(r.ok, "{r:?}");
        let mut c = self.conn().await;
        c.hello("0.180.0").await;
        let (id, _) = c.call("thread/read").await;
        c.reply(
            &id,
            json!({"thread": {"id": ORIGINAL, "status": {"type": "notLoaded"}}}),
        );
        let (id, _) = c.call("thread/resume").await;
        c.fail(&id, "the thread already has an active writer");
        self.until("the app has it", |e| {
            e.session(ORIGINAL_SID)
                .and_then(|s| s.launch?.mac)
                .is_some()
        })
        .await;
    }

    /// What the driver asks before it makes the copy, answered: the original, `turns` of it
    /// (newest first), and what a new thread runs with (`sandbox`).
    async fn source(&mut self, turns: &[Value], sandbox: &str) -> Server {
        let mut c = self.conn().await;
        c.hello("0.180.0").await;
        let (id, p) = c.call("thread/read").await;
        assert_eq!(p["threadId"], ORIGINAL);
        c.reply(
            &id,
            json!({"thread": {"id": ORIGINAL, "name": "Fix the build", "cwd": self.repo,
                "model": "gpt-other", "reasoningEffort": "high",
                "status": {"type": "notLoaded"}}}),
        );
        let (id, p) = c.call("thread/turns/list").await;
        assert_eq!(p["threadId"], ORIGINAL);
        c.reply(&id, json!({"data": turns, "nextCursor": null}));
        if turns.iter().any(|t| t["status"] == "completed") {
            let (id, p) = c.call("thread/start").await;
            assert_eq!(p["ephemeral"], true);
            c.reply(
                &id,
                json!({"thread": {"id": "eph"}, "approvalPolicy": "on-request",
                    "sandbox": {"type": sandbox, "writableRoots": []}}),
            );
        }
        c
    }

    /// The original's lock file, open in this process as an app would have it.
    fn app_has_original(&self) -> std::fs::File {
        let locks = self.rollout.split_once("/sessions/").unwrap().0.to_owned();
        let locks = std::path::Path::new(&locks).join("thread-writer-locks");
        std::fs::create_dir_all(&locks).unwrap();
        std::fs::File::create(locks.join(format!("{ORIGINAL}.lock"))).unwrap()
    }

    async fn failed(&self, launch: &str) -> String {
        self.until("the launch failed", |e| {
            e.launch_info(launch).unwrap().state == LaunchState::Failed
        })
        .await;
        let e = lock(&self.engine);
        e.launch_info(launch).unwrap().reason.unwrap()
    }
}

fn launch_of(r: CommandResult) -> String {
    assert!(r.ok, "{r:?}");
    r.data.unwrap()["launch"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn a_copy_has_the_users_own_permission_profile() {
    for kept in [true, false] {
        let mut rig = Rig::with_original();
        rig.refused_original().await;
        let _app = rig.app_has_original();
        let id = launch_of(rig.copy("now the changelog", None));
        let mut c = rig.conn().await;
        c.hello("0.180.0").await;
        let (rid, _) = c.call("thread/read").await;
        c.reply(
            &rid,
            json!({"thread": {"id": ORIGINAL, "cwd": rig.repo, "status": {"type": "notLoaded"}}}),
        );
        let (rid, _) = c.call("thread/turns/list").await;
        c.reply(
            &rid,
            json!({"data": [said("t1", "fix the build", "Fixed.")], "nextCursor": null}),
        );
        let sandbox = json!({"type": "workspaceWrite", "writableRoots": []});
        let (rid, _) = c.call("thread/start").await;
        c.reply(
            &rid,
            json!({"thread": {"id": "eph"}, "approvalPolicy": "on-request", "sandbox": sandbox,
                "activePermissionProfile": {"id": "mine", "extends": ":workspace"}}),
        );
        let (rid, p) = c.call("thread/fork").await;
        assert_eq!(p["permissions"], "mine");
        assert!(p.get("sandbox").is_none());
        let mut made = thread_answer(&rig.repo, &rig.rollout, "idle");
        if !kept {
            c.reply(&rid, made);
            let (_, p) = c.call("thread/delete").await;
            assert_eq!(p["threadId"], THREAD);
            drop(c);
            assert!(rig.failed(&id).await.contains("sandbox"));
            continue;
        }
        made["activePermissionProfile"] = json!({"id": "mine", "extends": ":workspace"});
        c.reply(&rid, made);
        let p = c.turn("t9").await;
        assert_eq!(p["permissions"], "mine");
        assert!(p.get("sandboxPolicy").is_none());
        rig.driver.abort();
    }
}

#[tokio::test]
async fn a_copy_has_what_was_said_and_takes_the_instruction() {
    let mut rig = Rig::with_original();
    rig.refused_original().await;
    let app = rig.app_has_original();
    let mut events = lock(&rig.engine).subscribe();
    let id = launch_of(rig.copy("now the changelog", None));
    let turns = [
        said("t2", "and the tests", "Done."),
        said("t1", "fix the build", "Fixed."),
    ];
    let mut c = rig.source(&turns, "workspaceWrite").await;
    let (rid, p) = c.call("thread/fork").await;
    // The original's directory, model and effort; the approvals and sandbox of a new thread,
    // whatever the app gave the original.
    assert_eq!(
        p,
        json!({"threadId": ORIGINAL, "cwd": rig.repo, "excludeTurns": true,
            "approvalPolicy": "on-request", "approvalsReviewer": "user", "lastTurnId": "t2",
            "sandbox": "workspace-write", "model": "gpt-other",
            "config": {"model_reasoning_effort": "high"}})
    );
    let mut made = thread_answer(&rig.repo, &rig.rollout, "idle");
    made["model"] = json!("gpt-other");
    c.reply(&rid, made);
    let (rid, p) = c.call("thread/name/set").await;
    assert_eq!(
        (p["threadId"].as_str(), p["name"].as_str()),
        (Some(THREAD), Some("Copy: Fix the build"))
    );
    c.reply(&rid, json!({}));
    let p = c.turn("t9").await;
    assert_eq!(p["threadId"], THREAD);
    assert_eq!(p["input"][0]["text"], "now the changelog");
    assert_eq!(p["model"], "gpt-other");
    assert_eq!(p["sandboxPolicy"]["type"], "workspaceWrite");
    // A session of its own.
    let info = lock(&rig.engine).launch_info(&id).unwrap();
    assert_eq!(
        (info.state, info.session.as_deref()),
        (LaunchState::Bound, Some(SID))
    );
    let s = lock(&rig.engine).session(SID).unwrap();
    assert_eq!(s.title.as_deref(), Some("Copy: Fix the build"));
    assert_eq!(
        s.launch.unwrap().settings.model.as_deref(),
        Some("gpt-other")
    );
    let evs: Vec<String> = drain(&mut events)
        .into_iter()
        .filter_map(|b| match b {
            EventBody::MessageUser { text, .. } => Some(format!("> {text}")),
            EventBody::MessageAssistant {
                markdown, is_final, ..
            } => {
                assert!(is_final);
                Some(markdown)
            }
            EventBody::Notice { text, code, .. } if code == "session.copied" => Some(text),
            EventBody::SessionDisconnected { reason, .. } => Some(format!("ended: {reason}")),
            _ => None,
        })
        .collect();
    assert_eq!(
        evs,
        [
            "This is a copy of “Fix the build”. The original stays as it is.",
            "> fix the build",
            "Fixed.",
            "> and the tests",
            "Done.",
            // Nothing can be done with the original here: its session ends.
            "ended: it goes on in “Copy: Fix the build”",
            "> now the changelog",
        ]
    );
    let original = lock(&rig.engine).session(ORIGINAL_SID).unwrap();
    assert!(!original.rc);
    drop(app);
    // Nothing was asked of the original but to read it and to copy it.
    assert!(
        c.skipped
            .iter()
            .all(|m| m["params"]["threadId"] != ORIGINAL)
    );
    rig.driver.abort();
}

#[tokio::test]
async fn a_copy_leaves_out_the_turn_that_runs() {
    let mut rig = Rig::with_original();
    let mut events = lock(&rig.engine).subscribe();
    launch_of(rig.copy("", Some("manual")));
    let turns = [
        turn("t2", "inProgress", &[("userMessage", "and the tests")]),
        said("t1", "fix the build", "Fixed."),
    ];
    let mut c = rig.source(&turns, "readOnly").await;
    let (rid, p) = c.call("thread/fork").await;
    // The copy ends with the last turn that is over, so no turn begun since is in it either.
    assert_eq!(p["lastTurnId"], "t1");
    assert_eq!(p["sandbox"], "read-only");
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "idle"));
    rig.until("the copy is open", |e| {
        e.session(SID).is_some_and(|s| s.last_seq > 4)
    })
    .await;
    let evs = drain(&mut events);
    let told = notices(&evs, "session.copied");
    assert!(
        told[1].contains("still running in the original"),
        "{told:?}"
    );
    assert!(!format!("{evs:?}").contains("and the tests"));
    rig.driver.abort();
}

#[tokio::test]
async fn a_copy_stops_before_the_turn_that_runs_after_one_left_unfinished() {
    let mut rig = Rig::with_original();
    launch_of(rig.copy("", None));
    let turns = [
        turn("t3", "inProgress", &[("userMessage", "and the docs")]),
        turn("t2", "interrupted", &[("userMessage", "and the tests")]),
        said("t1", "fix the build", "Fixed."),
    ];
    let mut c = rig.source(&turns, "workspaceWrite").await;
    let (rid, p) = c.call("thread/fork").await;
    // Codex takes only a turn that ended as the last one.
    assert!(p.get("lastTurnId").is_none(), "{p}");
    assert_eq!(p["beforeTurnId"], "t3");
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "idle"));
    rig.until("the copy is open", |e| e.session(SID).is_some())
        .await;
    rig.driver.abort();
}

#[tokio::test]
async fn a_copy_needs_a_sandbox_also_where_unsafe_modes_are_allowed() {
    let mut rig = Rig::with_original();
    lock(&rig.engine).allow_unsafe_modes();
    let id = launch_of(rig.copy("go on", None));
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    let (rid, _) = c.call("thread/read").await;
    c.reply(
        &rid,
        json!({"thread": {"id": ORIGINAL, "cwd": rig.repo, "status": {"type": "notLoaded"}}}),
    );
    let (rid, _) = c.call("thread/turns/list").await;
    c.reply(
        &rid,
        json!({"data": [said("t1", "a", "b")], "nextCursor": null}),
    );
    // Codex doesn't say which sandbox a new thread has.
    let (rid, _) = c.call("thread/start").await;
    c.reply(
        &rid,
        json!({"thread": {"id": "eph"}, "approvalPolicy": "on-request"}),
    );
    assert!(rig.failed(&id).await.contains("sandbox"));
    assert!(!c.asked("thread/fork"));
    rig.driver.abort();
}

#[tokio::test]
async fn an_unfinished_turn_nothing_runs_is_copied() {
    let mut rig = Rig::with_original();
    let mut events = lock(&rig.engine).subscribe();
    launch_of(rig.copy("", None));
    // As Codex shows one a crash left: no process has the thread.
    let turns = [
        turn("t2", "interrupted", &[("userMessage", "and the tests")]),
        said("t1", "fix the build", "Fixed."),
    ];
    let mut c = rig.source(&turns, "workspaceWrite").await;
    let (rid, p) = c.call("thread/fork").await;
    assert!(p.get("lastTurnId").is_none(), "{p}");
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "idle"));
    rig.until("the copy is open", |e| {
        e.session(SID).is_some_and(|s| s.last_seq > 4)
    })
    .await;
    let evs = drain(&mut events);
    assert_eq!(notices(&evs, "session.copied").len(), 1);
    assert!(format!("{evs:?}").contains("and the tests"));
    rig.driver.abort();
}

#[tokio::test]
async fn a_conversation_in_its_first_turn_isnt_copied() {
    let mut rig = Rig::with_original();
    let id = launch_of(rig.copy("go on", None));
    let turns = [turn(
        "t1",
        "inProgress",
        &[("userMessage", "fix the build")],
    )];
    let mut c = rig.source(&turns, "workspaceWrite").await;
    assert!(rig.failed(&id).await.contains("nothing to copy yet"));
    assert!(!c.asked("thread/fork"));
    rig.driver.abort();
}

#[tokio::test]
async fn a_copy_codex_refuses_fails_the_launch_and_leaves_the_original() {
    let mut rig = Rig::with_original();
    rig.refused_original().await;
    for (why, told) in [
        ("history is too long", "thread/fork: history is too long"),
        (
            "session x is archived. Run `codex unarchive x`",
            "archived in Codex",
        ),
    ] {
        let id = launch_of(rig.copy("go on", None));
        let mut c = rig.source(&[said("t1", "a", "b")], "workspaceWrite").await;
        let (rid, _) = c.call("thread/fork").await;
        c.fail(&rid, why);
        assert!(rig.failed(&id).await.contains(told));
    }
    let original = lock(&rig.engine).session(ORIGINAL_SID).unwrap();
    assert!(original.rc && original.launch.unwrap().mac.is_some());
    rig.driver.abort();
}

#[tokio::test]
async fn nothing_is_copied_without_a_sandbox_or_once_cancelled() {
    let mut rig = Rig::with_original();
    // The user's configuration gives new threads no sandbox.
    let id = launch_of(rig.copy("go on", None));
    let mut c = rig
        .source(&[said("t1", "a", "b")], "dangerFullAccess")
        .await;
    assert!(rig.failed(&id).await.contains("sandbox"));
    assert!(!c.asked("thread/fork"));
    // Ended as it is made: the copy, which nobody asked for any more, is taken away again.
    let id = launch_of(rig.copy("go on", None));
    let mut c = rig.source(&[said("t1", "a", "b")], "workspaceWrite").await;
    let (rid, _) = c.call("thread/fork").await;
    let end = CommandOp::SessionEnd {
        s: None,
        launch: Some(id),
    };
    lock(&rig.engine).command("phone", &cmd(end));
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "idle"));
    let (_, p) = c.call("thread/delete").await;
    assert_eq!(p["threadId"], THREAD);
    assert!(lock(&rig.engine).session(SID).is_none());
    rig.driver.abort();
}

#[tokio::test]
async fn the_originals_session_goes_on_if_it_is_free_by_then() {
    let mut rig = Rig::with_original();
    rig.refused_original().await;
    launch_of(rig.copy("", None));
    // The app has quit: nobody has the lock file open.
    let mut c = rig.source(&[said("t1", "a", "b")], "workspaceWrite").await;
    let (rid, _) = c.call("thread/fork").await;
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "idle"));
    rig.until("the copy is open", |e| e.session(SID).is_some())
        .await;
    // It is looked for among all processes, which can take a moment longer.
    rig.until("the original is free", |e| {
        let original = e.session(ORIGINAL_SID).unwrap();
        original.rc && original.launch.unwrap().mac.is_none()
    })
    .await;
    rig.driver.abort();
}

#[tokio::test]
async fn a_copy_that_cant_be_used_is_deleted_and_its_turns_have_the_configurations_sandbox() {
    let mut rig = Rig::with_original();
    let id = launch_of(rig.copy("go on", None));
    let mut c = rig.source(&[said("t1", "a", "b")], "workspaceWrite").await;
    let (rid, _) = c.call("thread/fork").await;
    let mut made = thread_answer("/", &rig.rollout, "idle");
    made["sandbox"] = json!({"type": "dangerFullAccess"});
    c.reply(&rid, made.clone());
    let (rid, p) = c.call("thread/delete").await;
    assert_eq!(p["threadId"], THREAD);
    c.reply(&rid, json!({}));
    assert!(rig.failed(&id).await.contains("directory"));
    // Whatever the fork says it has, a turn has what a new thread would.
    launch_of(rig.copy("go on", None));
    let mut c = rig.source(&[said("t1", "a", "b")], "workspaceWrite").await;
    let (rid, _) = c.call("thread/fork").await;
    let mut made = thread_answer(&rig.repo, &rig.rollout, "idle");
    made["sandbox"] = json!({"type": "dangerFullAccess"});
    c.reply(&rid, made);
    let p = c.turn("t9").await;
    assert_eq!(p["sandboxPolicy"]["type"], "workspaceWrite");
    rig.driver.abort();
}

#[test]
fn a_turn_of_images_alone_keeps_its_reply() {
    let t = json!({"items": [
        {"type": "userMessage", "id": "u", "content": [{"type": "localImage", "path": "/x.png"}]},
        {"type": "agentMessage", "id": "a", "text": "A cat."}]});
    assert_eq!(exchange_of(&t), Some((None, vec!["A cat.".to_owned()])));
    assert_eq!(exchange_of(&json!({"items": []})), None);
}
