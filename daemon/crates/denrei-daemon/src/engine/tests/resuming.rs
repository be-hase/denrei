//! Resuming past conversations from a device (`launch.start` `resume`), the list of them
//! (`launch.history`), and the titles sessions are shown with.

use super::launching::{LSID, Lab, UUID, claude_hook, launch_id, opened};
use super::*;
use crate::launch::launch_prompt;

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
    e.take_launch_actions();
    e.launch_started(&id, Some(super::launching::fake_exec(4242)));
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
