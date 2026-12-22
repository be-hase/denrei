//! Resuming past conversations from a device (`launch.start` `resume`), the list of them
//! (`launch.history`), and the titles sessions are shown with.

use super::launching::{LSID, Lab, UUID, claude_hook, confirmed, launch_id};
use super::*;
use crate::launch::{Action, launch_prompt};
use denrei_proto::LaunchState;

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
fn a_closed_session_is_resumed_as_the_same_session() {
    let lab = Lab::new();
    transcript(&lab);
    let mut e = lab.engine(Config::default());
    closed_terminal_session(&mut e);
    let seq = e.session(LSID).unwrap().last_seq;

    // Open in a terminal at the Mac: refused.
    let at_mac = json!([{"sessionId": UUID, "kind": "interactive", "status": "idle"}]).to_string();
    let r = resume(&lab, &mut e, at_mac.as_bytes(), "c1");
    assert_eq!(r.code.as_deref(), Some("busy"), "{r:?}");
    assert!(e.take_launch_actions().is_empty());

    let r = resume(&lab, &mut e, b"[]", "c2");
    let id = launch_id(&r);
    assert_eq!(
        e.take_launch_actions(),
        vec![Action::Start {
            id: id.clone(),
            secret: crate::launch::Secret(e.launches[&id].rec.secret.clone()),
            agent: Agent::Claude,
            cwd: lab.repo.clone(),
            worktree: false,
            sandbox_flag: false,
            settings: Default::default(),
            resume: Some(UUID.into()),
            saved_options: false,
            // Named again as its transcript has it.
            name: Some("Auth work".into()),
        }]
    );
    // A second resume of it while this one starts: refused.
    assert_eq!(
        resume(&lab, &mut e, b"[]", "c3").code.as_deref(),
        Some("busy")
    );

    e.launch_started(&id, Some("b3372839".into()), None);
    assert_eq!(
        done(claude_hook(
            &mut e,
            UUID,
            "UserPromptSubmit",
            json!({"prompt": launch_prompt(&id)})
        )),
        confirmed()
    );
    let s = e.session(LSID).unwrap();
    assert!(s.rc && s.synced);
    assert_eq!(s.status, SessionStatus::Active);
    assert_eq!(s.surface, Surface::Launched);
    assert!(s.last_seq > seq, "its history goes on");
    assert_eq!(s.queue, 1);
    assert_eq!(e.launches[&id].rec.state, LaunchState::Bound);
    // Open now: refused.
    assert_eq!(
        resume(&lab, &mut e, b"[]", "c4").code.as_deref(),
        Some("busy")
    );
}

#[test]
fn a_resume_binds_only_its_conversation_and_a_copy_fails() {
    let lab = Lab::new();
    transcript(&lab);
    let mut e = lab.engine(Config::default());
    let id = launch_id(&resume(&lab, &mut e, b"[]", "c1"));
    e.take_launch_actions();
    // Another session can't take the resume's marker.
    let other = "0b1f6c2e-1111-4222-8333-444455556666";
    assert_ne!(
        done(claude_hook(
            &mut e,
            other,
            "UserPromptSubmit",
            json!({"prompt": launch_prompt(&id)})
        )),
        confirmed()
    );
    // `--bg --resume` started a copy: the launch fails, and the copy is stopped.
    e.launch_started(&id, Some("0b1f6c2e".into()), None);
    let l = &e.launches[&id].rec;
    assert_eq!(l.state, LaunchState::Failed);
    assert_eq!(l.reason, Some(Text::bg_copied()));
    assert!(e.take_launch_actions().iter().any(|a| matches!(
        a,
        Action::Stop { short_id: Some(s), .. } if s == "0b1f6c2e"
    )));
}

#[test]
fn a_background_session_resumes_with_its_own_options() {
    let lab = Lab::new();
    transcript(&lab);
    let mut e = lab.engine(Config::default());
    let bg = json!([{"sessionId": UUID, "kind": "background", "state": "stopped"}]).to_string();
    let id = launch_id(&resume(&lab, &mut e, bg.as_bytes(), "c1"));
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Start { saved_options: true, resume: Some(r), .. }] if r == UUID
    ));
    assert_eq!(e.launches[&id].rec.resume.as_deref(), Some(UUID));
    // One that runs: refused.
    let working =
        json!([{"sessionId": UUID, "kind": "background", "state": "working"}]).to_string();
    e.command(
        "phone",
        &cmd(CommandOp::SessionEnd {
            s: None,
            launch: Some(id),
        }),
    );
    assert_eq!(
        resume(&lab, &mut e, working.as_bytes(), "c2")
            .code
            .as_deref(),
        Some("busy")
    );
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
    e.take_launch_actions();
    e.launch_started(&id, None, Some(super::launching::fake_exec(4242)));
    let rollout = lab.root.join("rollout.jsonl");
    std::fs::write(
        &rollout,
        format!(
            "{}\n",
            json!({"type": "turn_context", "payload": {"cwd": lab.repo, "approval_policy": "on-request",
                "sandbox_policy": {"type": "workspace-write", "writable_roots": [], "network_access": false}}})
        ),
    )
    .unwrap();
    super::launching::codex_hook(
        &mut e,
        rollout.to_str().unwrap(),
        "UserPromptSubmit",
        json!({"prompt": launch_prompt(&id)}),
    );
    let sid = e.launches[&id].rec.session_id.clone().expect("bound");
    assert_eq!(
        e.session(&sid).unwrap().title.as_deref(),
        Some("Write the release notes")
    );
}

#[test]
fn a_cancelled_resume_holds_the_conversation_until_its_stop_is_done() {
    let lab = Lab::new();
    transcript(&lab);
    let mut e = lab.engine(Config::default());
    let first = launch_id(&resume(&lab, &mut e, b"[]", "c1"));
    e.take_launch_actions();
    // Cancelled before `claude --bg --resume` named what it started: the stop waits for
    // that.
    let r = e.command(
        "phone",
        &cmd(CommandOp::SessionEnd {
            s: None,
            launch: Some(first.clone()),
        }),
    );
    assert!(r.ok, "{r:?}");
    assert_eq!(e.launches[&first].rec.state, LaunchState::Cancelled);
    assert!(e.launches[&first].rec.stop_pending);
    e.take_launch_actions();
    // Another resume would have the same short id, which that stop is to name: refused.
    assert_eq!(
        resume(&lab, &mut e, b"[]", "c2").code.as_deref(),
        Some("busy")
    );
    let short = &UUID[..8];
    e.launch_started(&first, Some(short.into()), None);
    assert!(e.take_launch_actions().iter().any(|a| matches!(
        a,
        Action::Stop { id, short_id: Some(s), .. } if *id == first && s == short
    )));
    assert_eq!(
        resume(&lab, &mut e, b"[]", "c3").code.as_deref(),
        Some("busy")
    );
    // That stop failed, and an End tries again: two stops are handed to the runner.
    e.launch_stop_failed(&first, Text::plain("timed out"));
    e.command(
        "phone",
        &cmd(CommandOp::SessionEnd {
            s: None,
            launch: Some(first.clone()),
        }),
    );
    assert!(e.take_launch_actions().iter().any(|a| matches!(
        a,
        Action::Stop { id, short_id: Some(_), .. } if *id == first
    )));
    assert_eq!(e.launches[&first].claude_runs, 2);
    // The second reports the process stopped first; the first is still to end, and would
    // still name the short id.
    e.launch_stopped(&first);
    e.launch_claude_run_done(&first);
    assert!(!e.launches[&first].rec.stop_pending);
    assert_eq!(
        resume(&lab, &mut e, b"[]", "c4").code.as_deref(),
        Some("busy")
    );
    // Both over: the conversation is free again.
    e.launch_claude_run_done(&first);
    let next = launch_id(&resume(&lab, &mut e, b"[]", "c5"));
    assert_ne!(next, first);
}

#[test]
fn a_launched_session_ended_at_the_mac_can_be_resumed() {
    let lab = Lab::new();
    transcript(&lab);
    let mut e = lab.engine(Config::default());
    let id = launch_id(&resume(&lab, &mut e, b"[]", "c1"));
    e.take_launch_actions();
    e.launch_started(&id, Some(UUID[..8].into()), None);
    assert_eq!(
        done(claude_hook(
            &mut e,
            UUID,
            "UserPromptSubmit",
            json!({"prompt": launch_prompt(&id)})
        )),
        confirmed()
    );
    // Its process ends at the Mac: the session closes, and the launch with it.
    claude_hook(&mut e, UUID, "SessionEnd", json!({}));
    assert_eq!(e.session(LSID).unwrap().status, SessionStatus::Closed);
    assert_eq!(e.launches[&id].rec.state, LaunchState::Ended);
    let r = lab.command(
        &mut e,
        &cmd(CommandOp::LaunchHistory {
            agent: Agent::Claude,
            path: lab.repo.clone(),
            cursor: None,
        }),
    );
    assert_eq!(r.data.unwrap()["conversations"][0].get("running"), None);
    let again = launch_id(&resume(&lab, &mut e, b"[]", "c2"));
    assert_ne!(again, id);
}

/// A resume of the lab's conversation, bound and confirmed.
fn bound_resume(lab: &Lab, e: &mut Engine, command_id: &str) -> String {
    let id = launch_id(&resume(lab, e, b"[]", command_id));
    e.take_launch_actions();
    e.launch_started(&id, Some(UUID[..8].into()), None);
    assert_eq!(
        done(claude_hook(
            e,
            UUID,
            "UserPromptSubmit",
            json!({"prompt": launch_prompt(&id)})
        )),
        confirmed()
    );
    id
}

#[test]
fn a_session_closed_while_off_frees_its_launch_when_its_process_ends() {
    let lab = Lab::new();
    transcript(&lab);
    let mut e = lab.engine(Config::default());
    let id = bound_resume(&lab, &mut e, "c1");
    let r = e.command("phone", &cmd(CommandOp::SessionRcOff { s: LSID.into() }));
    assert!(r.ok, "{r:?}");
    // Closed as idle and off for too long, its process still there.
    {
        let s = e.sessions.get_mut(LSID).unwrap();
        s.rec.status = SessionStatus::Closed;
        s.rec.closed_at = Some(now_ms());
        e.dirty.insert(LSID.into());
    }
    e.commit();
    assert_eq!(e.launches[&id].rec.state, LaunchState::Bound);
    assert_eq!(
        resume(&lab, &mut e, b"[]", "c2").code.as_deref(),
        Some("busy")
    );
    // Its process ends: the launch ends with it.
    claude_hook(&mut e, UUID, "SessionEnd", json!({}));
    assert_eq!(e.launches[&id].rec.state, LaunchState::Ended);
    let again = launch_id(&resume(&lab, &mut e, b"[]", "c3"));
    assert_ne!(again, id);
}

#[test]
fn a_failed_stop_keeps_nothing_busy_once_the_process_ended() {
    let lab = Lab::new();
    transcript(&lab);
    let mut e = lab.engine(Config::default());
    let id = bound_resume(&lab, &mut e, "c1");
    let r = e.command(
        "phone",
        &cmd(CommandOp::SessionEnd {
            s: Some(LSID.into()),
            launch: None,
        }),
    );
    assert!(r.ok, "{r:?}");
    assert!(e.take_launch_actions().iter().any(|a| matches!(
        a,
        Action::Stop { id: l, short_id: Some(_), .. } if *l == id
    )));
    // The stop times out; its task is over.
    e.launch_stop_failed(&id, Text::plain("timed out"));
    e.launch_claude_run_done(&id);
    assert!(e.launches[&id].rec.stop_pending);
    assert_eq!(
        resume(&lab, &mut e, b"[]", "c2").code.as_deref(),
        Some("busy")
    );
    // The process then ends at the Mac: nothing is left to stop.
    claude_hook(&mut e, UUID, "SessionEnd", json!({}));
    assert_eq!(e.session(LSID).unwrap().status, SessionStatus::Closed);
    assert!(!e.launches[&id].rec.stop_pending);
    let again = launch_id(&resume(&lab, &mut e, b"[]", "c3"));
    assert_ne!(again, id);
}

#[test]
fn a_stop_still_running_keeps_the_conversation_held_past_the_session_end() {
    let lab = Lab::new();
    transcript(&lab);
    let mut e = lab.engine(Config::default());
    let id = bound_resume(&lab, &mut e, "c1");
    e.command(
        "phone",
        &cmd(CommandOp::SessionEnd {
            s: Some(LSID.into()),
            launch: None,
        }),
    );
    e.take_launch_actions();
    // The stop reports its failure, but its task (which may still run `claude stop`) isn't
    // over when the process ends.
    e.launch_stop_failed(&id, Text::plain("timed out"));
    claude_hook(&mut e, UUID, "SessionEnd", json!({}));
    assert!(e.launches[&id].rec.stop_pending);
    assert_eq!(
        resume(&lab, &mut e, b"[]", "c2").code.as_deref(),
        Some("busy")
    );
}

#[test]
fn a_codex_resume_cancelled_before_its_exec_is_free_after_a_restart() {
    const THREAD: &str = "01a29b1c-2614-7d71-9349-f4a87b8c52f6";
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
        // Cancelled while the runner checks the thread, before any `exec` ran; the daemon
        // stops before the runner reports.
        e.command(
            "phone",
            &cmd(CommandOp::SessionEnd {
                s: None,
                launch: Some(id.clone()),
            }),
        );
        assert!(e.launches[&id].rec.stop_pending);
        assert_eq!(
            lab.command(&mut e, &start("c2")).code.as_deref(),
            Some("busy")
        );
        id
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    e.set_launch_locations(lab.locations());
    // Nothing of it is known to run.
    assert!(!e.launches[&id].rec.stop_pending);
    let next = launch_id(&lab.command(&mut e, &start("c3")));
    assert_ne!(next, id);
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
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Start { cwd, resume: Some(r), .. }] if *cwd == wt && r == UUID
    ));
    assert_eq!(e.launches[&id].rec.cwd, wt);
    e.command(
        "phone",
        &cmd(CommandOp::SessionEnd {
            s: None,
            launch: Some(id.clone()),
        }),
    );
    e.launch_stopped(&id);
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
        .take_launch_actions()
        .into_iter()
        .filter_map(|a| match a {
            Action::Start { name, .. } => name,
            _ => None,
        })
        .collect();
    assert_eq!(names.len(), 1);
    assert!(!names[0].contains("sk-"), "{}", names[0]);
}
