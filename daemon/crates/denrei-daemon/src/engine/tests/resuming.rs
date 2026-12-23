//! Resuming past conversations from a device (`launch.start` `resume`), the list of them
//! (`launch.history`), and the titles sessions are shown with.

use super::launching::{LSID, Lab, THREAD, UUID, claude_hook, launch_id, opened};
use super::*;

/// A transcript of Claude Code session `UUID` in the lab's repository, with a title.
fn transcript(lab: &Lab) {
    let line = |v: Value| format!("{v}\n");
    let text = [
        line(json!({"type": "user", "cwd": lab.repo, "sessionId": UUID,
            "message": {"role": "user", "content": "Fix the login bug"}})),
        line(json!({"type": "custom-title", "customTitle": "Auth work"})),
    ]
    .concat();
    std::fs::write(
        lab.root.join(format!("claude/projects/p0/{UUID}.jsonl")),
        text,
    )
    .unwrap();
}

fn resume(lab: &Lab, e: &mut Engine, agents: &[u8], command_id: &str) -> CommandResult {
    let mut c = cmd(CommandOp::LaunchStart {
        agent: Agent::Claude,
        path: lab.repo.clone(),
        worktree: false,
        prompt: Some("now the tests".into()),
        attachments: vec![],
        model: None,
        effort: None,
        mode: None,
        resume: Some(UUID.into()),
    });
    c.command_id = command_id.into();
    lab.command_seeing(e, &c, agents)
}

/// A session at a terminal, turned on.
fn terminal_session(e: &mut Engine) {
    let on = json!({"command_name": "denrei:on", "prompt": "/denrei:on"});
    claude_hook(e, UUID, "UserPromptExpansion", on);
    claude_hook(e, UUID, "UserPromptSubmit", json!({"prompt": "/denrei:on"}));
    let _ = claude_hook(e, UUID, "Stop", json!({"last_assistant_message": "on"}));
    assert!(e.session(LSID).unwrap().rc);
}

/// A session at a terminal that the user turned off and ended there.
fn closed_terminal_session(e: &mut Engine) {
    terminal_session(e);
    claude_hook(
        e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": "/denrei:off", "prompt_id": "p9"}),
    );
    claude_hook(e, UUID, "SessionEnd", json!({"prompt_id": "p9"}));
    assert_eq!(e.session(LSID).unwrap().status, SessionStatus::Closed);
}

#[test]
fn resume_checks() {
    let lab = Lab::new();
    transcript(&lab);
    let mut e = lab.engine(Config::default());
    let start = |path: &str, resume: &str, worktree: bool| {
        cmd(CommandOp::LaunchStart {
            agent: Agent::Claude,
            path: path.into(),
            worktree,
            prompt: None,
            attachments: vec![],
            model: None,
            effort: None,
            mode: None,
            resume: Some(resume.into()),
        })
    };
    let code = |e: &mut Engine, c: Command| lab.command(e, &c).code;
    assert_eq!(
        code(&mut e, start(&lab.repo, "nope", false)).as_deref(),
        Some("bad_request")
    );
    assert_eq!(
        code(&mut e, start(&lab.repo, UUID, true)).as_deref(),
        Some("bad_request")
    );
    // It ran in the repository, not in the other directory.
    assert_eq!(
        code(&mut e, start(&lab.plain, UUID, false)).as_deref(),
        Some("not_found")
    );
    let unknown = "0b1f6c2e-1111-4222-8333-444455556666";
    assert_eq!(
        code(&mut e, start(&lab.repo, unknown, false)).as_deref(),
        Some("not_found")
    );
    // `claude agents` couldn't be read: whether it runs can't be told.
    let r = lab.command_seeing(&mut e, &start(&lab.repo, UUID, false), b"not json");
    assert_eq!(r.code.as_deref(), Some("unavailable"));
}

#[test]
fn history_lists_conversations_with_titles() {
    let lab = Lab::new();
    transcript(&lab);
    let mut e = lab.engine(Config::default());
    closed_terminal_session(&mut e);
    let history = |cursor: Option<&str>| {
        cmd(CommandOp::LaunchHistory {
            agent: Agent::Claude,
            path: lab.repo.clone(),
            cursor: cursor.map(str::to_owned),
        })
    };
    let r = lab.command(&mut e, &history(None));
    assert!(r.ok, "{r:?}");
    assert_eq!(
        r.data.unwrap(),
        json!({"conversations": [{"id": UUID, "title": "Auth work",
            "updated_at": r_updated(&lab), "session": LSID}]})
    );
    // The user's name for the session in denrei comes first.
    e.command(
        "phone",
        &cmd(CommandOp::SessionRename {
            s: LSID.into(),
            label: "Mine".into(),
        }),
    );
    let r = lab.command(&mut e, &history(None));
    assert_eq!(r.data.unwrap()["conversations"][0]["title"], "Mine");
    let running =
        json!([{"sessionId": UUID, "kind": "background", "state": "working"}]).to_string();
    let r = lab.command_seeing(&mut e, &history(None), running.as_bytes());
    assert_eq!(r.data.unwrap()["conversations"][0]["running"], true);
    assert_eq!(
        lab.command(&mut e, &history(Some("x"))).code.as_deref(),
        Some("bad_request")
    );
    let elsewhere = cmd(CommandOp::LaunchHistory {
        agent: Agent::Claude,
        path: "/".into(),
        cursor: None,
    });
    assert_eq!(
        lab.command(&mut e, &elsewhere).code.as_deref(),
        Some("not_found")
    );
}

fn r_updated(lab: &Lab) -> i64 {
    let meta =
        std::fs::metadata(lab.root.join(format!("claude/projects/p0/{UUID}.jsonl"))).unwrap();
    meta.modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

#[test]
fn sessions_carry_the_agents_title() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    terminal_session(&mut e);
    claude_hook(
        &mut e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": "hello", "session_title": "  Login\tbug  ", "prompt_id": "p2"}),
    );
    assert_eq!(e.session(LSID).unwrap().title.as_deref(), Some("Login bug"));
    claude_hook(
        &mut e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": "more", "session_title": "Auth work", "prompt_id": "p3"}),
    );
    assert_eq!(e.session(LSID).unwrap().title.as_deref(), Some("Auth work"));
}

#[test]
fn a_launch_is_titled_after_its_first_instruction() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let r = lab.start(
        &mut e,
        Agent::Codex,
        &lab.repo,
        "Write the release notes\nfor 1.2",
    );
    let id = launch_id(&r);
    // The thread is named so when Codex starts it, and the session is too.
    let spawn = opened(&mut e);
    assert_eq!(spawn.name.as_deref(), Some("Write the release notes"));
    let sid = e
        .codex_bound(
            &id,
            spawn.run,
            THREAD,
            &lab.repo,
            (1, 2),
            spawn.name.unwrap(),
        )
        .expect("bound");
    assert_eq!(
        e.session(&sid).unwrap().title.as_deref(),
        Some("Write the release notes")
    );
}

#[test]
fn a_codex_resume_binds_at_once_and_has_the_thread_checked_idle() {
    const THREAD: &str = "01a29b1c-2614-7d71-9349-f4a87b8c52f6";
    let sid = format!("codex:{THREAD}");
    let lab = Lab::new();
    std::fs::write(
        lab.root.join(format!(
            "codex/sessions/2026/12/15/rollout-2026-12-15T00-00-00-{THREAD}.jsonl"
        )),
        format!(
            "{}\n",
            json!({"type": "session_meta", "payload": {"id": THREAD, "cwd": lab.repo}})
        ),
    )
    .unwrap();
    let start = |id: &str| {
        let mut c = cmd(CommandOp::LaunchStart {
            agent: Agent::Codex,
            path: lab.repo.clone(),
            worktree: false,
            prompt: None,
            attachments: vec![],
            model: None,
            effort: None,
            mode: None,
            resume: Some(THREAD.into()),
        });
        c.command_id = id.into();
        c
    };
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let id = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let id = launch_id(&lab.command(&mut e, &start("c1")));
        assert_eq!(
            e.launches[&id].rec.session_id.as_deref(),
            Some(sid.as_str())
        );
        // The driver is to check the thread runs no turn, then resume it.
        let spawn = opened(&mut e);
        assert_eq!(
            (spawn.agent, spawn.sid.as_str(), spawn.conversation.as_str()),
            (Agent::Codex, sid.as_str(), THREAD)
        );
        assert!(spawn.resume && spawn.check_idle && !spawn.worktree);
        // Ended before the thread opened: the driver is to let it go.
        e.command(
            "phone",
            &cmd(CommandOp::SessionEnd {
                s: None,
                launch: Some(id.clone()),
            }),
        );
        assert!(e.take_owned_actions().iter().any(|a| matches!(
            a,
            crate::owned::OwnedAction::Close { sid: s, .. } if *s == sid
        )));
        assert_eq!(e.launches[&id].rec.state, denrei_proto::LaunchState::Ended);
        id
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    e.set_launch_locations(lab.locations());
    let next = launch_id(&lab.command(&mut e, &start("c3")));
    assert_ne!(next, id);
    assert!(opened(&mut e).check_idle);
}

#[test]
fn an_idle_background_process_is_in_use() {
    let lab = Lab::new();
    transcript(&lab);
    let mut e = lab.engine(Config::default());
    // Its last turn ended, but its process is still there: Claude Code would copy it.
    let idle = json!([{"sessionId": UUID, "kind": "background", "state": "done",
        "status": "idle", "pid": 34300}])
    .to_string();
    assert_eq!(
        resume(&lab, &mut e, idle.as_bytes(), "c1").code.as_deref(),
        Some("busy")
    );
    let history = || {
        cmd(CommandOp::LaunchHistory {
            agent: Agent::Claude,
            path: lab.repo.clone(),
            cursor: None,
        })
    };
    let r = lab.command_seeing(&mut e, &history(), idle.as_bytes());
    assert_eq!(r.data.unwrap()["conversations"][0]["running"], true);
    // Exited: listed with `--all` only, without a pid.
    let exited = json!([{"sessionId": UUID, "kind": "background", "state": "done"}]).to_string();
    let r = lab.command_seeing(&mut e, &history(), exited.as_bytes());
    assert_eq!(r.data.unwrap()["conversations"][0].get("running"), None);
    // Without Claude Code's roster, none would be shown as free to resume.
    let r = lab.command_seeing(&mut e, &history(), b"not json");
    assert_eq!(r.code.as_deref(), Some("unavailable"), "{r:?}");
}

#[test]
fn history_titles_are_masked_before_they_are_cut() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let key = "sk-abcdefghijklmnopqrstuvwxyz012345";
    let prompt = format!("{} {key} done", "word ".repeat(14));
    std::fs::write(
        lab.root.join(format!("claude/projects/p0/{UUID}.jsonl")),
        format!(
            "{}\n",
            json!({"type": "user", "cwd": lab.repo, "sessionId": UUID,
                "message": {"role": "user", "content": prompt}})
        ),
    )
    .unwrap();
    let r = lab.command(
        &mut e,
        &cmd(CommandOp::LaunchHistory {
            agent: Agent::Claude,
            path: lab.repo.clone(),
            cursor: None,
        }),
    );
    let title = r.data.unwrap()["conversations"][0]["title"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(!title.contains("sk-"), "{title}");
    assert!(title.chars().count() <= crate::launch::history::MAX_TITLE);
    assert!(title.contains("[REDACTED"), "{title}");
}

/// A linked worktree of the lab's repository, as `git worktree add` makes one, at `wt`.
fn linked_worktree(lab: &Lab, wt: &str, name: &str) {
    std::fs::create_dir_all(wt).unwrap();
    let record = format!("{}/.git/worktrees/{name}", lab.repo);
    std::fs::create_dir_all(&record).unwrap();
    std::fs::write(format!("{record}/commondir"), "../..\n").unwrap();
    std::fs::write(format!("{record}/gitdir"), format!("{wt}/.git\n")).unwrap();
    std::fs::write(format!("{wt}/.git"), format!("gitdir: {record}\n")).unwrap();
}

/// A Claude transcript of conversation `id` recorded in `cwd`, in project `project`.
fn transcript_in(lab: &Lab, project: &str, id: &str, cwd: &str, prompt: &str) {
    let dir = lab.root.join(format!("claude/projects/{project}"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("{id}.jsonl")),
        format!(
            "{}\n",
            json!({"type": "user", "cwd": cwd, "sessionId": id,
                "message": {"role": "user", "content": prompt}})
        ),
    )
    .unwrap();
}

#[test]
fn an_ended_worktree_session_is_resumed_in_its_worktree() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let wt = format!("{}/.claude/worktrees/w1", lab.repo);
    linked_worktree(&lab, &wt, "w1");
    transcript_in(&lab, "p-wt", UUID, &wt, "In the worktree");
    // The parent's history lists it, and a resume from there goes on in the worktree.
    let r = lab.command(
        &mut e,
        &cmd(CommandOp::LaunchHistory {
            agent: Agent::Claude,
            path: lab.repo.clone(),
            cursor: None,
        }),
    );
    let listed = r.data.unwrap()["conversations"].clone();
    assert_eq!(listed[0]["id"], UUID, "{listed}");
    assert_eq!(listed[0]["title"], "In the worktree");
    // The session's own directory, the worktree, which is no candidate: it stands for the
    // candidate it is a worktree of.
    let start = |path: &str| {
        cmd(CommandOp::LaunchStart {
            agent: Agent::Claude,
            path: path.into(),
            worktree: false,
            prompt: None,
            attachments: vec![],
            model: None,
            effort: None,
            mode: None,
            resume: Some(UUID.into()),
        })
    };
    let id = launch_id(&lab.command(&mut e, &start(&wt)));
    let spawn = opened(&mut e);
    assert!(spawn.cwd == wt && spawn.resume && spawn.conversation == UUID && !spawn.worktree);
    assert_eq!(e.launches[&id].rec.cwd, wt);
    e.command(
        "phone",
        &cmd(CommandOp::SessionEnd {
            s: None,
            launch: Some(id.clone()),
        }),
    );
    // A directory of the repository that no agent made is no stand-in for it, and neither
    // is one that only lies under `.claude/worktrees/` in the repository's own work tree.
    let sub = format!("{}/sub", lab.repo);
    std::fs::create_dir_all(&sub).unwrap();
    assert_eq!(
        lab.command(&mut e, &start(&sub)).code.as_deref(),
        Some("not_found")
    );
    let other = "0b1f6c2e-1111-4222-8333-444455556666";
    let plain = format!("{}/.claude/worktrees/plain", lab.repo);
    std::fs::create_dir_all(&plain).unwrap();
    transcript_in(&lab, "p-plain", other, &plain, "Not a worktree");
    let mut c = start(&plain);
    if let CommandOp::LaunchStart { resume, .. } = &mut c.op {
        *resume = Some(other.into());
    }
    assert_eq!(lab.command(&mut e, &c).code.as_deref(), Some("not_found"));
    let mut c = start(&lab.repo);
    if let CommandOp::LaunchStart { resume, .. } = &mut c.op {
        *resume = Some(other.into());
    }
    let r = lab.command(&mut e, &c);
    assert_eq!(r.code.as_deref(), Some("not_found"), "{r:?}");
}

#[test]
fn titles_are_masked_whole_and_names_given_masked() {
    let lab = Lab::new();
    // A pattern that needs the next line to match.
    let cfg = Config {
        redact_extra_patterns: vec![r"SECRET[0-9]+\nEND".into()],
        ..Config::default()
    };
    let mut e = lab.engine(cfg);
    std::fs::write(
        lab.root.join(format!("claude/projects/p0/{UUID}.jsonl")),
        format!(
            "{}\n",
            json!({"type": "user", "cwd": lab.repo, "sessionId": UUID,
                "message": {"role": "user", "content": "SECRET12345\nEND of it"}})
        ),
    )
    .unwrap();
    let r = lab.command(
        &mut e,
        &cmd(CommandOp::LaunchHistory {
            agent: Agent::Claude,
            path: lab.repo.clone(),
            cursor: None,
        }),
    );
    let title = r.data.unwrap()["conversations"][0]["title"].clone();
    assert_eq!(title, "[REDACTED] of it");
    // Nothing is trimmed or cut before the masking: a pattern that needs the text's
    // trailing line break, or its end far along, still matches.
    let mut e = lab.engine(Config {
        redact_extra_patterns: vec![r"TOKEN[0-9]+\n".into(), r"BEGIN-[a-z]+-END".into()],
        ..Config::default()
    });
    let long = format!("BEGIN-{}-END", "x".repeat(20_000));
    for (prompt, want) in [
        ("TOKEN12345\n".to_owned(), "[REDACTED]"),
        (long, "[REDACTED]"),
    ] {
        std::fs::write(
            lab.root.join(format!("claude/projects/p0/{UUID}.jsonl")),
            format!(
                "{}\n",
                json!({"type": "user", "cwd": lab.repo, "sessionId": UUID,
                    "message": {"role": "user", "content": prompt}})
            ),
        )
        .unwrap();
        let r = lab.command(
            &mut e,
            &cmd(CommandOp::LaunchHistory {
                agent: Agent::Claude,
                path: lab.repo.clone(),
                cursor: None,
            }),
        );
        assert_eq!(r.data.unwrap()["conversations"][0]["title"], want);
    }
    // The name a new Claude launch gives Claude Code is masked, then cut.
    let key = "sk-abcdefghijklmnopqrstuvwxyz012345";
    let r = lab.start(
        &mut e,
        Agent::Claude,
        &lab.repo,
        &format!("{}{key}", "w".repeat(40)),
    );
    launch_id(&r);
    let names: Vec<String> = e
        .take_owned_actions()
        .into_iter()
        .filter_map(|a| match a {
            crate::owned::OwnedAction::Open(spawn) => spawn.name,
            _ => None,
        })
        .collect();
    assert_eq!(names.len(), 1);
    assert!(!names[0].contains("sk-"), "{}", names[0]);
}

/// A `codex exec` an earlier version of denrei ran for a thread may still write it, without
/// Codex's app-server knowing: known by its pid and start time, it holds the thread (a
/// resume is refused) until no process has them, and it is never signalled.
#[test]
fn a_codex_exec_from_before_holds_its_thread_until_it_is_gone() {
    const THREAD: &str = "01a29b1c-2614-7d71-9349-f4a87b8c52f7";
    let lab = Lab::new();
    std::fs::write(
        lab.root.join(format!(
            "codex/sessions/2026/12/15/rollout-2026-12-15T00-00-00-{THREAD}.jsonl"
        )),
        format!(
            "{}\n",
            json!({"type": "session_meta", "payload": {"id": THREAD, "cwd": lab.repo}})
        ),
    )
    .unwrap();
    let start = |id: &str| {
        let mut c = cmd(CommandOp::LaunchStart {
            agent: Agent::Codex,
            path: lab.repo.clone(),
            worktree: false,
            prompt: None,
            attachments: vec![],
            model: None,
            effort: None,
            mode: None,
            resume: Some(THREAD.into()),
        });
        c.command_id = id.into();
        c
    };
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    // A process that runs: this test's own.
    let me = std::process::id();
    let id = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let id = launch_id(&lab.command(&mut e, &start("c1")));
        // As a launch an earlier version ran with `codex exec` was stored.
        let l = e.launches.get_mut(&id).unwrap();
        l.rec.owned = false;
        l.rec.exec_pid = Some(i64::from(me));
        l.rec.exec_start = crate::launch::proc_start(me);
        assert!(l.rec.exec_start.is_some());
        let rec = l.rec.clone();
        e.ops.push(StoreOp::Launch(Box::new(rec)));
        e.commit();
        id
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    e.set_launch_locations(lab.locations());
    assert_eq!(e.launches[&id].rec.state, denrei_proto::LaunchState::Ended);
    assert!(e.take_owned_actions().is_empty());
    // Retention keeps its launch while it may run.
    e.prune_launches(i64::MAX);
    assert!(e.launches.contains_key(&id));
    let r = lab.command(&mut e, &start("c2"));
    assert_eq!(r.code.as_deref(), Some("busy"), "{r:?}");
    // Gone: a process that has ended.
    let mut done = std::process::Command::new("true").spawn().unwrap();
    let gone = done.id();
    done.wait().unwrap();
    e.launches.get_mut(&id).unwrap().rec.exec_pid = Some(i64::from(gone));
    let r = lab.command(&mut e, &start("c3"));
    assert!(r.ok, "{r:?}");
    assert_eq!(e.launches[&id].rec.exec_pid, None);
}

#[test]
fn a_codex_exec_from_before_is_pruned_only_once_it_is_gone() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let me = std::process::id();
    let id = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let mut c = cmd(CommandOp::LaunchStart {
            agent: Agent::Codex,
            path: lab.repo.clone(),
            worktree: false,
            prompt: Some("go".into()),
            attachments: vec![],
            model: None,
            effort: None,
            mode: None,
            resume: None,
        });
        c.command_id = "c1".into();
        let id = launch_id(&lab.command(&mut e, &c));
        let l = e.launches.get_mut(&id).unwrap();
        l.rec.owned = false;
        l.rec.exec_pid = Some(i64::from(me));
        l.rec.exec_start = crate::launch::proc_start(me);
        let rec = l.rec.clone();
        e.ops.push(StoreOp::Launch(Box::new(rec)));
        e.commit();
        id
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    e.set_launch_locations(lab.locations());
    assert_ne!(
        e.launches[&id].rec.state,
        denrei_proto::LaunchState::Starting
    );
    e.prune_launches(i64::MAX);
    assert!(e.launches.contains_key(&id));
    // The process is gone: the launch is pruned, from the store too.
    let mut done = std::process::Command::new("true").spawn().unwrap();
    let gone = done.id();
    done.wait().unwrap();
    e.launches.get_mut(&id).unwrap().rec.exec_pid = Some(i64::from(gone));
    e.prune_launches(i64::MAX);
    assert!(!e.launches.contains_key(&id));
    drop(e);
    let e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    assert!(!e.launches.contains_key(&id));
}

#[test]
fn a_conversation_the_session_didnt_mirror_is_caught_up_from_its_start_once() {
    let lab = Lab::new();
    let path = lab.root.join(format!("claude/projects/p0/{UUID}.jsonl"));
    let mut text = format!(
        "{}\n",
        json!({"type": "user", "cwd": lab.repo, "sessionId": UUID,
            "message": {"role": "user", "content": "q1"}})
    );
    text.push_str(&format!(
        "{}\n",
        json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "a1"}]}})
    ));
    for i in 2..=22 {
        for v in [
            json!({"type": "user", "message": {"content": format!("q{i}")}}),
            json!({"type": "assistant", "message": {"content": [
                {"type": "text", "text": format!("a{i}")}, {"type": "tool_use", "id": "t"}]}}),
            json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "t"}]}}),
            json!({"type": "assistant", "message": {"content": [{"type": "text", "text": format!("b{i}")}]}}),
        ] {
            text.push_str(&format!("{v}\n"));
        }
    }
    std::fs::write(&path, &text).unwrap();
    let mut e = lab.engine(Config::default());
    let r = resume(&lab, &mut e, b"[]", "c1");
    assert!(r.ok, "{r:?}");
    let run = opened(&mut e).run;
    let after = e.events_page(LSID, 0).last().map_or(0, |ev| ev.seq);
    let want = e.catch_up_wanted(LSID, run, None).expect("a catch-up");
    assert_eq!(want.from, None);
    let read = want.read();
    e.caught_up(LSID, run, want, Some(read));
    let shown: Vec<String> = e
        .events_page(LSID, after)
        .into_iter()
        .filter_map(|ev| match ev.body {
            EventBody::MessageUser { origin, text, .. } => {
                assert_eq!(origin, Origin::Pc);
                Some(format!("pc: {text}"))
            }
            EventBody::MessageAssistant { is_final, markdown } => Some(format!(
                "{}: {markdown}",
                if is_final { "final" } else { "text" }
            )),
            EventBody::Notice { code, text, .. } => Some(format!("{code}: {text}")),
            _ => None,
        })
        .collect();
    let mut expected = vec![
        "session.caught_up: Earlier turns at the Mac aren't shown here (2 left out).".to_owned(),
    ];
    for i in 3..=22 {
        expected.extend([
            format!("pc: q{i}"),
            format!("text: a{i}"),
            format!("final: b{i}"),
        ]);
    }
    assert_eq!(shown, expected);
    // Mirrored from the end on, in this file: nothing is caught up again.
    let s = &e.sessions[LSID];
    assert_eq!(s.rec.transcript_offset, text.len() as u64);
    assert!(s.rec.transcript_file.is_some());
    let want = e.catch_up_wanted(LSID, run, None).unwrap();
    assert_eq!(
        want.from,
        Some((text.len() as u64, s.rec.transcript_file.clone()))
    );
    assert!(matches!(
        want.read(),
        crate::transcript::CaughtUp::Read { exchanges, left_out: 0, cut: false, .. } if exchanges.is_empty()
    ));
}

/// The messages of session `sid` after event `after`, as `pc: …`, `text: …`, `final: …`.
fn messages_after(e: &Engine, sid: &str, after: i64) -> Vec<String> {
    e.events_page(sid, after)
        .into_iter()
        .filter_map(|ev| match ev.body {
            EventBody::MessageUser { text, .. } => Some(format!("pc: {text}")),
            EventBody::MessageAssistant { is_final, markdown } => Some(format!(
                "{}: {markdown}",
                if is_final { "final" } else { "text" }
            )),
            _ => None,
        })
        .collect()
}

fn last_seq(e: &Engine, sid: &str) -> i64 {
    e.events_page(sid, 0).last().map_or(0, |ev| ev.seq)
}

/// Catches run `run` of `sid` up, as the driver does.
fn catch_up(e: &mut Engine, sid: &str, run: u64) {
    let want = e.catch_up_wanted(sid, run, None).expect("a catch-up");
    let read = want.read();
    e.caught_up(sid, run, want, Some(read));
}

#[test]
fn a_conversation_resumed_again_is_caught_up_from_where_its_session_stopped() {
    let lab = Lab::new();
    let path = lab.root.join(format!("claude/projects/p0/{UUID}.jsonl"));
    let append = |lines: &[Value]| {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
    };
    let said = |text: &str| json!({"type": "assistant", "message": {"content": [{"type": "text", "text": text}]}});
    append(&[
        json!({"type": "user", "cwd": lab.repo, "sessionId": UUID, "message": {"content": "one"}}),
        said("a"),
    ]);
    let mut e = lab.engine(Config::default());
    let id = launch_id(&resume(&lab, &mut e, b"[]", "c1"));
    let run = opened(&mut e).run;
    let after = last_seq(&e, LSID);
    catch_up(&mut e, LSID, run);
    assert_eq!(messages_after(&e, LSID, after), ["pc: one", "final: a"]);
    e.command(
        "phone",
        &cmd(CommandOp::SessionEnd {
            s: None,
            launch: Some(id),
        }),
    );
    e.owned_exited(LSID, run, None);
    // At the Mac meanwhile: two turns.
    append(&[
        json!({"type": "user", "message": {"content": "two"}}),
        said("b"),
        json!({"type": "user", "message": {"content": "three"}}),
        said("c"),
    ]);
    let r = resume(&lab, &mut e, b"[]", "c2");
    assert!(r.ok, "{r:?}");
    let run = opened(&mut e).run;
    let after = last_seq(&e, LSID);
    catch_up(&mut e, LSID, run);
    assert_eq!(
        messages_after(&e, LSID, after),
        ["pc: two", "final: b", "pc: three", "final: c"]
    );
}

#[test]
fn a_codex_thread_opened_again_is_followed_from_where_its_catch_up_stopped() {
    use super::launching::{CSID, lab_send, resident_codex};
    let lab = Lab::new();
    let rollout = lab.root.join("rollout-catch-up.jsonl");
    let line = |v: Value| format!("{v}\n");
    std::fs::write(
        &rollout,
        line(json!({"type": "session_meta", "payload": {"id": THREAD, "cwd": lab.repo}})),
    )
    .unwrap();
    let rollout = rollout.to_str().unwrap().to_owned();
    let mut e = lab.engine(Config::default());
    let id = resident_codex(&lab, &mut e, &rollout);
    let run = e.launches[&id].run;
    // Read from its end on, as its driver settles that end once the thread is open.
    assert_eq!(e.end_wanted(CSID, run).as_deref(), Some(rollout.as_str()));
    let (end, mark) = crate::transcript::end_of(&rollout).unwrap();
    e.end_found(CSID, run, &rollout, end, mark);
    assert_eq!(e.sessions[CSID].rec.transcript_offset, end);
    assert_eq!(e.end_wanted(CSID, run), None);
    e.owned_idle(CSID, run);
    e.owned_exited(CSID, run, None);
    assert_eq!(e.launches[&id].held, Held::Released);
    // At the Mac meanwhile: a turn that ended, and one that still runs.
    let event = |kind: &str, turn: &str| {
        line(json!({"type": "event_msg", "payload": {"type": kind, "turn_id": turn}}))
    };
    let message = |role: &str, kind: &str, text: &str| {
        line(
            json!({"type": "response_item", "payload": {"type": "message", "role": role,
            "content": [{"type": kind, "text": text}]}}),
        )
    };
    let ended = [
        event("task_started", "m1"),
        message("user", "input_text", "one"),
        message("assistant", "output_text", "a"),
        event("task_complete", "m1"),
    ]
    .concat();
    let open = [
        event("task_started", "m2"),
        message("user", "input_text", "two"),
        message("assistant", "output_text", "working"),
    ]
    .concat();
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&rollout)
            .unwrap();
        f.write_all(ended.as_bytes()).unwrap();
        f.write_all(open.as_bytes()).unwrap();
    }
    let boundary = std::fs::metadata(&rollout).unwrap().len() - open.len() as u64;
    assert!(lab_send(&mut e, CSID, "next").ok);
    let spawn = opened(&mut e);
    // As the driver opens the thread: the catch-up, then what Codex says of it.
    let after = last_seq(&e, CSID);
    let want = e
        .catch_up_wanted(CSID, spawn.run, Some(&rollout))
        .expect("a catch-up");
    let read = want.read();
    assert_eq!(
        e.caught_up(CSID, spawn.run, want, Some(read)),
        ["m1".to_owned()]
    );
    assert_eq!(messages_after(&e, CSID, after), ["pc: one", "final: a"]);
    e.codex_started(CSID, spawn.run, Some(&rollout), true);
    // The turn that runs is read on from its start, as it is followed.
    let s = &e.sessions[CSID];
    assert_eq!(s.rec.transcript_offset, boundary);
    assert!(s.rec.transcript_file.is_some());
}

#[test]
fn an_instruction_written_before_the_daemon_lost_track_isnt_caught_up_as_the_pcs() {
    let lab = Lab::new();
    let path = lab.root.join(format!("claude/projects/p0/{UUID}.jsonl"));
    let append = |lines: &[Value]| {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
    };
    let said = |text: &str| json!({"type": "assistant", "message": {"content": [{"type": "text", "text": text}]}});
    append(&[
        json!({"type": "user", "cwd": lab.repo, "sessionId": UUID, "message": {"content": "one"}}),
        said("a"),
    ]);
    let mut e = lab.engine(Config::default());
    let id = launch_id(&resume(&lab, &mut e, b"[]", "c1"));
    let spawn = opened(&mut e);
    catch_up(&mut e, LSID, spawn.run);
    let at = e.sessions[LSID].rec.transcript_offset;
    // The launch's instruction is written to the conversation; its process dies before
    // anything reads the transcript on.
    let HookReply::Deliver(d) = super::launching::started(&mut e, LSID, spawn.run) else {
        panic!("expected the instruction")
    };
    assert!(e.confirm_delivery(&d).is_some());
    append(&[
        json!({"type": "user", "message": {"content": d.text}}),
        said("going"),
    ]);
    e.owned_exited(LSID, spawn.run, Some(denrei_proto::Text::plain("killed")));
    assert_eq!(e.sessions[LSID].rec.transcript_offset, at);
    // Kept with the session: a restart doesn't lose it.
    assert_eq!(
        e.sessions[LSID].rec.transcript_echoes,
        [crate::transcript::prompt_key(&d.text)]
    );
    // At the Mac after that.
    append(&[
        json!({"type": "user", "message": {"content": "later"}}),
        said("ok"),
    ]);
    let _ = id;
    assert!(super::launching::lab_send(&mut e, LSID, "next").ok);
    let spawn = opened(&mut e);
    let after = last_seq(&e, LSID);
    catch_up(&mut e, LSID, spawn.run);
    assert_eq!(messages_after(&e, LSID, after), ["pc: later", "final: ok"]);
    assert!(e.sessions[LSID].rec.transcript_echoes.is_empty());
}

#[test]
fn a_catch_up_that_doesnt_finish_or_isnt_the_conversations_leaves_the_cursor() {
    let lab = Lab::new();
    let path = lab.root.join(format!("claude/projects/p0/{UUID}.jsonl"));
    std::fs::write(
        &path,
        format!(
            "{}\n",
            json!({"type": "user", "cwd": lab.repo, "sessionId": UUID, "message": {"content": "one"}})
        ),
    )
    .unwrap();
    let mut e = lab.engine(Config::default());
    resume(&lab, &mut e, b"[]", "c1");
    let spawn = opened(&mut e);
    let before = (
        e.sessions[LSID].rec.transcript_offset,
        e.sessions[LSID].rec.transcript_file.clone(),
    );
    assert_eq!(before.0, crate::transcript::FROM_THE_END);
    // Timed out.
    let want = e.catch_up_wanted(LSID, spawn.run, None).unwrap();
    assert!(e.caught_up(LSID, spawn.run, want, None).is_empty());
    let s = &e.sessions[LSID];
    assert_eq!(
        (s.rec.transcript_offset, s.rec.transcript_file.clone()),
        before
    );
    // Another conversation's file at its path: refused.
    std::fs::write(
        &path,
        format!(
            "{}\n",
            json!({"type": "user", "sessionId": "another", "message": {"content": "theirs"}})
        ),
    )
    .unwrap();
    let after = last_seq(&e, LSID);
    let want = e.catch_up_wanted(LSID, spawn.run, None).unwrap();
    let read = want.read();
    assert_eq!(read, crate::transcript::CaughtUp::Refused);
    e.caught_up(LSID, spawn.run, want, Some(read));
    assert!(messages_after(&e, LSID, after).is_empty());
    let s = &e.sessions[LSID];
    assert_eq!(
        (s.rec.transcript_offset, s.rec.transcript_file.clone()),
        before
    );
}

#[test]
fn a_catch_up_masks_what_it_shows_as_it_was_written() {
    let lab = Lab::new();
    let path = lab.root.join(format!("claude/projects/p0/{UUID}.jsonl"));
    let line = |v: Value| format!("{v}\n");
    std::fs::write(
        &path,
        [
            line(json!({"type": "user", "cwd": lab.repo, "sessionId": UUID,
                "message": {"content": "\nTOKEN-1 is it?"}})),
            line(json!({"type": "assistant", "message": {"content": [
                {"type": "text", "text": "\nTOKEN-2"}]}})),
        ]
        .concat(),
    )
    .unwrap();
    // A mask that needs the space around what it masks.
    let cfg = Config {
        redact_extra_patterns: vec![r"\nTOKEN-[0-9]".to_owned()],
        ..Config::default()
    };
    let mut e = lab.engine(cfg);
    resume(&lab, &mut e, b"[]", "c1");
    let spawn = opened(&mut e);
    let after = last_seq(&e, LSID);
    catch_up(&mut e, LSID, spawn.run);
    let shown = messages_after(&e, LSID, after);
    assert_eq!(shown.len(), 2, "{shown:?}");
    assert!(shown.iter().all(|m| !m.contains("TOKEN")), "{shown:?}");
}
