//! Launches from devices: candidates, start, binding by the marker of the first prompt,
//! Codex wakes, End, limits and restart recovery. The agents' commands are not run: the
//! tests read the actions the engine hands its runner and report back as the runner would.

use super::*;
use crate::launch::{Action, Locations, launch_prompt, wake_prompt};
use denrei_proto::{LaunchInfo, LaunchState};

pub(super) struct Lab {
    _dir: tempfile::TempDir,
    pub(super) root: std::path::PathBuf,
    pub(super) repo: String,
    pub(super) plain: String,
}

impl Lab {
    /// A Claude and a Codex history that name a Git directory and a plain one.
    pub(super) fn new() -> Lab {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let plain = root.join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        let write = |p: std::path::PathBuf, text: String| {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        for (i, d) in [&repo, &plain].iter().enumerate() {
            write(
                root.join(format!("claude/projects/p{i}/{i}.jsonl")),
                format!("{}\n", json!({"type": "user", "cwd": d})),
            );
            write(
                root.join(format!("codex/sessions/2026/12/15/rollout-{i}.jsonl")),
                format!(
                    "{}\n",
                    json!({"type": "session_meta", "payload": {"cwd": d}})
                ),
            );
        }
        std::fs::create_dir_all(root.join("home")).unwrap();
        Lab {
            repo: repo.to_str().unwrap().to_owned(),
            plain: plain.to_str().unwrap().to_owned(),
            root,
            _dir: dir,
        }
    }

    pub(super) fn locations(&self) -> Locations {
        Locations {
            home: self.root.join("home"),
            claude: self.root.join("claude"),
            codex: self.root.join("codex"),
        }
    }

    pub(super) fn engine(&self, cfg: Config) -> Engine {
        let mut e = Engine::new(cfg, Store::open_in_memory().unwrap()).unwrap();
        e.set_launch_locations(self.locations());
        e
    }

    /// Runs a launch command as the control socket does, reading the history first.
    pub(super) fn command(&self, e: &mut Engine, c: &Command) -> CommandResult {
        self.command_seeing(e, c, b"[]")
    }

    /// As `command`, with what `claude agents --json --all` prints.
    pub(super) fn command_seeing(
        &self,
        e: &mut Engine,
        c: &Command,
        agents: &[u8],
    ) -> CommandResult {
        let (resume, history) = Engine::launch_history_wanted(c);
        let reads = Engine::launch_reads_wanted(c).map(|(agent, path)| {
            let mut r = crate::launch::read(agent, path.as_deref(), &self.locations())
                .with_history(
                    resume.as_deref(),
                    history.as_ref().map(|c| c.as_deref()),
                    &self.locations(),
                );
            if agent == Agent::Claude && (resume.is_some() || history.is_some()) {
                r.agents = Some(Some(agents.to_vec()));
            }
            r
        });
        e.set_launch_reads(reads);
        e.command("phone", c)
    }

    pub(super) fn start(
        &self,
        e: &mut Engine,
        agent: Agent,
        path: &str,
        prompt: &str,
    ) -> CommandResult {
        self.command(
            e,
            &cmd(CommandOp::LaunchStart {
                agent,
                path: path.to_owned(),
                worktree: false,
                prompt: Some(prompt.to_owned()),
                attachments: vec![],
                model: None,
                effort: None,
                mode: None,
                resume: None,
            }),
        )
    }
}

/// The answer that lets a marked prompt run.
pub(super) fn confirmed() -> Option<Value> {
    Some(json!({ crate::engine::LAUNCH_CONFIRMED: true }))
}

pub(super) fn launch_id(r: &CommandResult) -> String {
    assert!(r.ok, "{r:?}");
    r.data.as_ref().unwrap()["launch"]
        .as_str()
        .unwrap()
        .to_owned()
}

pub(super) fn launches(evs: &[EventBody]) -> Vec<LaunchInfo> {
    evs.iter()
        .filter_map(|b| match b {
            EventBody::LaunchUpdated(l) => Some(l.clone()),
            _ => None,
        })
        .collect()
}

/// An identity of a running `exec`, as the runner reports it.
pub(super) fn fake_exec(pid: i64) -> crate::launch::ExecIdentity {
    crate::launch::ExecIdentity {
        pid,
        start: "1765700000.000001".into(),
        exe: "/opt/codex".into(),
    }
}

/// The tests name a launch's marker by its id (`launch_prompt(&id)`): as the agent would,
/// the hook carries the launch's secret instead, from the launch's directory.
fn as_agent_would(e: &Engine, input: &mut Value, has_cwd: bool) {
    let Some(prompt) = input["prompt"].as_str() else {
        return;
    };
    let Some(id) = prompt
        .strip_prefix("[denrei ")
        .and_then(|r| r.split_once(']'))
        .map(|(id, _)| id)
    else {
        return;
    };
    if let Some(l) = e.launches.get(id) {
        input["prompt"] = json!(launch_prompt(&l.rec.secret));
        if !has_cwd {
            input["cwd"] = json!(l.rec.cwd);
        }
    }
}

/// A Claude hook of the launched session `uuid`.
pub(super) fn claude_hook(e: &mut Engine, uuid: &str, event: &str, extra: Value) -> HookReply {
    let mut input =
        json!({"session_id": uuid, "cwd": "/tmp", "prompt_id": "b1", "permission_mode": "auto"});
    for (k, x) in extra.as_object().unwrap() {
        input[k] = x.clone();
    }
    as_agent_would(e, &mut input, extra.get("cwd").is_some());
    e.hook(HookCall {
        agent: Agent::Claude,
        event: event.into(),
        input,
        diff: None,
        diff_token: None,
        sandbox: None,
        transcript: None,
        turn_gen: None,
        base: None,
        arrival: None,
    })
}

pub(super) const UUID: &str = "b3372839-fda9-47d8-b7f2-3e6aa5b5761c";
pub(super) const LSID: &str = "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c";

/// Starts a Claude launch and binds it; returns its id.
pub(super) fn bound_claude(lab: &Lab, e: &mut Engine, prompt: &str) -> String {
    let id = launch_id(&lab.start(e, Agent::Claude, &lab.repo, prompt));
    e.launch_started(&id, Some("b3372839".into()), None);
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
fn candidates_newest_first_with_git() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let r = lab.command(
        &mut e,
        &cmd(CommandOp::LaunchCandidates {
            agent: Agent::Claude,
            query: None,
            cursor: None,
        }),
    );
    assert!(r.ok, "{r:?}");
    let list = r.data.unwrap()["candidates"].as_array().unwrap().clone();
    assert_eq!(list.len(), 2);
    let repo = list
        .iter()
        .find(|c| c["path"] == lab.repo.as_str())
        .unwrap();
    assert_eq!(
        (repo["name"].as_str(), repo["git"].as_bool()),
        (Some("repo"), Some(true))
    );
    // Reads that didn't finish in time.
    e.set_launch_reads(None);
    let r = e.command(
        "phone",
        &cmd(CommandOp::LaunchCandidates {
            agent: Agent::Codex,
            query: Some("plain".into()),
            cursor: None,
        }),
    );
    assert_eq!(r.code.as_deref(), Some("unavailable"));
}

#[test]
fn a_claude_launch_binds_and_gets_its_prompt() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let mut events = e.subscribe();
    let r = lab.start(&mut e, Agent::Claude, &lab.repo, "fix the build");
    let id = launch_id(&r);
    let l = launches(&drain(&mut events));
    assert_eq!(l.len(), 1);
    assert_eq!(
        (l[0].state, l[0].device.as_str()),
        (LaunchState::Starting, "phone")
    );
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
            resume: None,
            saved_options: false,
            name: Some("fix the build".into()),
        }]
    );
    // The prompt waits with the launch: nothing is queued before it is bound.
    assert!(e.sessions.is_empty());
    e.launch_started(&id, Some("b3372839".into()), None);

    // Its first prompt binds it; the prompt runs (it isn't blocked) but isn't mirrored.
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
    assert_eq!(s.surface, Surface::Launched);
    assert_eq!(s.queue, 1);
    assert_eq!(
        s.launch.unwrap().attach_hint.as_deref(),
        Some("claude attach b3372839")
    );
    let evs = drain(&mut events);
    assert!(evs.iter().any(|b| matches!(
        b,
        EventBody::SessionConnected {
            by: Origin::Device,
            ..
        }
    )));
    assert!(
        !evs.iter()
            .any(|b| matches!(b, EventBody::MessageUser { .. }))
    );
    let bound = launches(&evs);
    assert_eq!(bound[0].state, LaunchState::Bound);
    assert_eq!(bound[0].session.as_deref(), Some(LSID));
    assert!(evs.iter().any(|b| matches!(
        b,
        EventBody::PromptState {
            state: PromptState::Queued,
            ..
        }
    )));
    assert_eq!(e.welcome_launches().len(), 1);

    // No tools in the bind turn.
    let out = done(claude_hook(
        &mut e,
        UUID,
        "PreToolUse",
        json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_use_id": "t1"}),
    ))
    .unwrap();
    assert_eq!(out["hookSpecificOutput"]["permissionDecision"], "deny");

    // Its Stop gets the real prompt; the bind reply isn't mirrored.
    match claude_hook(
        &mut e,
        UUID,
        "Stop",
        json!({"last_assistant_message": "ready"}),
    ) {
        HookReply::Deliver(d) => {
            assert_eq!(d.text, "[denrei] fix the build");
            assert_eq!(d.command_id, r.command_id);
            e.confirm_delivery(&d).unwrap();
        }
        _ => panic!("expected the prompt"),
    }
    let evs = drain(&mut events);
    assert!(
        !evs.iter()
            .any(|b| matches!(b, EventBody::MessageAssistant { .. }))
    );
    assert!(evs.iter().any(|b| matches!(b, EventBody::MessageUser { origin: Origin::Device, text, .. } if text == "fix the build")));
    // The real turn uses tools as usual.
    assert_eq!(
        done(claude_hook(
            &mut e,
            UUID,
            "PreToolUse",
            json!({"tool_name": "Bash", "tool_input": {"command": "make"}, "tool_use_id": "t2"}),
        )),
        None
    );
}

#[test]
fn marked_prompts_that_dont_match_are_blocked() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let blocked = |r: HookReply| done(r).is_some_and(|v| v["decision"] == "block");
    // Unknown id, malformed marker, a wake of a session that isn't waking.
    assert!(blocked(claude_hook(
        &mut e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": launch_prompt("abcdefgh")})
    )));
    assert!(blocked(claude_hook(
        &mut e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": "[denrei x] hi"})
    )));
    assert!(blocked(claude_hook(
        &mut e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": wake_prompt("abcdefgh")})
    )));
    assert!(e.sessions.is_empty());
    // The right id, but for another agent.
    let id = launch_id(&lab.start(&mut e, Agent::Codex, &lab.repo, "x"));
    assert!(blocked(claude_hook(
        &mut e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": launch_prompt(&id)})
    )));
    // Bound once: the marker isn't accepted again, from another session either.
    let id = bound_claude(&lab, &mut e, "go");
    let other = "11111111-2222-4333-8444-555555555555";
    assert!(blocked(claude_hook(
        &mut e,
        other,
        "UserPromptSubmit",
        json!({"prompt": launch_prompt(&id)})
    )));
    assert!(e.session(&format!("claude:{other}")).is_none());
}

#[test]
fn launch_start_checks() {
    let lab = Lab::new();
    let cfg = Config {
        max_launched: 1,
        ..Config::default()
    };
    let mut e = lab.engine(cfg);
    let code = |r: CommandResult| r.code.unwrap_or_default();
    assert_eq!(
        code(lab.start(&mut e, Agent::Claude, "/etc", "x")),
        "not_found"
    );
    let worktree = |path: &str| {
        cmd(CommandOp::LaunchStart {
            agent: Agent::Claude,
            path: path.to_owned(),
            worktree: true,
            prompt: None,
            attachments: vec![],
            model: None,
            effort: None,
            mode: None,
            resume: None,
        })
    };
    assert_eq!(
        code(lab.command(&mut e, &worktree(&lab.plain))),
        "bad_request"
    );
    let mut old = worktree(&lab.repo);
    old.sent_at -= 11 * 60 * 1000;
    assert_eq!(code(lab.command(&mut e, &old)), "stale");
    let with_files = || {
        cmd(CommandOp::LaunchStart {
            agent: Agent::Claude,
            path: lab.repo.clone(),
            worktree: false,
            prompt: None,
            attachments: vec!["a1".into()],
            model: None,
            effort: None,
            mode: None,
            resume: None,
        })
    };
    // Without a place for them, then without them.
    assert_eq!(code(lab.command(&mut e, &with_files())), "storage");
    e.set_attachments_dir(crate::attach::ensure_dir(&lab.root.join("attachments")).unwrap());
    assert_eq!(code(lab.command(&mut e, &with_files())), "bad_attachment");
    assert!(lab.command(&mut e, &worktree(&lab.repo)).ok);
    // One is starting: the limit is reached.
    assert_eq!(
        code(lab.start(&mut e, Agent::Codex, &lab.plain, "x")),
        "limit"
    );
    assert!(e.take_launch_actions().len() == 1);
}

#[test]
fn an_unbound_launch_fails_and_is_stopped() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let mut events = e.subscribe();
    let id = launch_id(&lab.start(&mut e, Agent::Claude, &lab.repo, "go"));
    e.launch_started(&id, Some("b3372839".into()), None);
    e.take_launch_actions();
    e.launch_bind_timeout(&id);
    let l = launches(&drain(&mut events));
    let last = l.last().unwrap();
    assert_eq!(last.state, LaunchState::Failed);
    assert_eq!(last.reason.as_deref(), Some("not confirmed in time"));
    assert_eq!(last.detail, Some(json!({"code": "not_confirmed"})));
    assert_eq!(
        e.take_launch_actions(),
        vec![Action::Stop {
            id: id.clone(),
            agent: Agent::Claude,
            short_id: Some("b3372839".into())
        }]
    );
    // A late first prompt is blocked.
    let out = done(claude_hook(
        &mut e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": launch_prompt(&id)}),
    ));
    assert_eq!(out.unwrap()["decision"], "block");
    // The command failing reports its reason, and stops nothing it didn't start.
    let id = launch_id(&lab.start(&mut e, Agent::Claude, &lab.plain, "go"));
    e.take_launch_actions();
    e.launch_start_failed(&id, Text::plain("Workspace not trusted."), None);
    assert!(e.take_launch_actions().is_empty());
    assert_eq!(
        launches(&drain(&mut events))
            .last()
            .unwrap()
            .reason
            .as_deref(),
        Some("Workspace not trusted.")
    );
    // Ended while `claude --bg` ran: what it started is stopped once its id is known.
    let id = launch_id(&lab.start(&mut e, Agent::Claude, &lab.plain, "go"));
    let end = cmd(CommandOp::SessionEnd {
        s: None,
        launch: Some(id.clone()),
    });
    assert!(e.command("phone", &end).ok);
    e.take_launch_actions();
    e.launch_started(&id, Some("abcd1234".into()), None);
    assert_eq!(
        e.take_launch_actions(),
        vec![Action::Stop {
            id,
            agent: Agent::Claude,
            short_id: Some("abcd1234".into())
        }]
    );
}

#[test]
fn unsafe_modes_are_refused_at_binding() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = launch_id(&lab.start(&mut e, Agent::Claude, &lab.repo, "go"));
    e.launch_started(&id, Some("b3372839".into()), None);
    e.take_launch_actions();
    let out = done(claude_hook(
        &mut e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": launch_prompt(&id), "permission_mode": "bypassPermissions"}),
    ));
    assert_eq!(out.unwrap()["decision"], "block");
    assert!(e.session(LSID).is_none());
    assert_eq!(e.launches[&id].rec.state, LaunchState::Failed);
    assert_eq!(e.take_launch_actions().len(), 1);
}

#[test]
fn end_stops_the_session_and_the_agent() {
    let lab = Lab::new();
    let cfg = Config {
        max_launched: 1,
        ..Config::default()
    };
    let mut e = lab.engine(cfg);
    let id = bound_claude(&lab, &mut e, "");
    // Nothing was queued: the bind turn's Stop waits.
    let HookReply::StopWait(_w) = claude_hook(
        &mut e,
        UUID,
        "Stop",
        json!({"last_assistant_message": "ready"}),
    ) else {
        panic!("expected a wait")
    };
    assert_eq!(
        lab.start(&mut e, Agent::Claude, &lab.plain, "x")
            .code
            .as_deref(),
        Some("limit")
    );
    e.take_launch_actions();
    let mut events = e.subscribe();
    let r = e.command(
        "phone",
        &cmd(CommandOp::SessionEnd {
            s: Some(LSID.into()),
            launch: None,
        }),
    );
    assert!(r.ok, "{r:?}");
    assert!(!e.session(LSID).unwrap().rc);
    let evs = drain(&mut events);
    assert!(evs.iter().any(|b| matches!(
        b,
        EventBody::SessionDisconnected {
            by: Origin::Device,
            ..
        }
    )));
    assert_eq!(launches(&evs).last().unwrap().state, LaunchState::Ended);
    assert_eq!(
        e.take_launch_actions(),
        vec![Action::Stop {
            id,
            agent: Agent::Claude,
            short_id: Some("b3372839".into())
        }]
    );
    // Ended again: nothing more happens.
    let again = cmd(CommandOp::SessionEnd {
        s: Some(LSID.into()),
        launch: None,
    });
    assert!(e.command("phone", &again).ok);
    assert!(e.take_launch_actions().is_empty());
    // The limit counts only launches still connected.
    assert!(lab.start(&mut e, Agent::Claude, &lab.plain, "x").ok);
    // Sessions rc on at the PC can't be ended from a device.
    let mut w = on_and_wait(&mut e);
    let _ = &mut w;
    let r = e.command(
        "phone",
        &cmd(CommandOp::SessionEnd {
            s: Some(SID.into()),
            launch: None,
        }),
    );
    assert_eq!(r.code.as_deref(), Some("not_launched"));
}

#[test]
fn a_launch_still_running_is_ended_rather_than_closed() {
    let lab = Lab::new();
    let rollout = lab_rollout(&lab);
    let mut e = lab.engine(Config::default());
    let id = resident_codex(&lab, &mut e, &rollout);
    let close =
        |e: &mut Engine| e.command("phone", &cmd(CommandOp::SessionClose { s: CSID.into() }));
    assert!(
        e.command("phone", &cmd(CommandOp::SessionRcOff { s: CSID.into() }))
            .ok
    );
    assert_eq!(close(&mut e).code.as_deref(), Some("launch_active"));
    let end = cmd(CommandOp::SessionEnd {
        s: Some(CSID.into()),
        launch: None,
    });
    assert!(e.command("phone", &end).ok);
    assert_eq!(e.launches[&id].rec.state, LaunchState::Ended);
    // Its launch ended, nothing closes it by itself: the device does.
    assert_eq!(e.session(CSID).unwrap().status, SessionStatus::Active);
    // While a stop of what it started is still to report (a Claude launch's, say), it
    // isn't closed: the stop may fail, and End is to be tried again.
    e.launches.get_mut(&id).unwrap().rec.stop_pending = true;
    assert_eq!(close(&mut e).code.as_deref(), Some("busy"));
    e.launches.get_mut(&id).unwrap().rec.stop_pending = false;
    e.take_launch_actions();
    let r = close(&mut e);
    assert!(r.ok, "{r:?}");
    assert_eq!(e.session(CSID).unwrap().status, SessionStatus::Closed);
    assert!(e.take_launch_actions().is_empty());
}

/// A Codex hook of thread `THREAD`, with the rollout `rollout` (a sandboxed one).
pub(super) fn codex_hook(e: &mut Engine, rollout: &str, event: &str, extra: Value) -> HookReply {
    let mut input = json!({"session_id": THREAD, "turn_id": "01a27876-ce8e-7e90-9f2d-c0beee775766",
        "transcript_path": rollout, "cwd": "/tmp", "hook_event_name": event, "permission_mode": "default"});
    for (k, x) in extra.as_object().unwrap() {
        input[k] = x.clone();
    }
    as_agent_would(e, &mut input, extra.get("cwd").is_some());
    let sandbox = e
        .sandbox_wanted(Agent::Codex, event, &input)
        .map(|p| (p.clone(), crate::codex::sandbox(&p)));
    e.hook(HookCall {
        agent: Agent::Codex,
        event: event.into(),
        input,
        diff: None,
        diff_token: None,
        sandbox,
        transcript: None,
        turn_gen: None,
        base: None,
        arrival: None,
    })
}

pub(super) const THREAD: &str = "01a27876-ba84-7133-bdc9-e83b6569ac35";
pub(super) const CSID: &str = "codex:01a27876-ba84-7133-bdc9-e83b6569ac35";

#[test]
fn a_codex_launch_is_woken_for_its_prompt() {
    let lab = Lab::new();
    let rollout = lab.root.join("rollout.jsonl");
    std::fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/codex/rollout.jsonl"),
        &rollout,
    )
    .unwrap();
    let rollout = rollout.to_str().unwrap().to_owned();
    let mut e = lab.engine(Config::default());
    let mut events = e.subscribe();
    let id = launch_id(&lab.start(&mut e, Agent::Codex, &lab.repo, "add a test"));
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Start {
            sandbox_flag: true,
            ..
        }]
    ));
    e.launch_started(&id, None, Some(fake_exec(4242)));
    assert_eq!(
        done(codex_hook(
            &mut e,
            &rollout,
            "UserPromptSubmit",
            json!({"prompt": launch_prompt(&id)})
        )),
        confirmed()
    );
    assert!(e.session(CSID).unwrap().rc);
    // The bind turn's Stop returns at once, so that exec exits.
    assert_eq!(
        done(codex_hook(
            &mut e,
            &rollout,
            "Stop",
            json!({"last_assistant_message": "ready", "stop_hook_active": false})
        )),
        None
    );
    assert!(e.take_launch_actions().is_empty());
    e.launch_exec_exited(&id, None);
    let wake = match &e.take_launch_actions()[..] {
        [
            Action::Wake {
                id: l,
                wake,
                thread,
                ..
            },
        ] => {
            assert_eq!((l, thread.as_str()), (&id, THREAD));
            wake.clone()
        }
        other => panic!("expected a wake, got {other:?}"),
    };
    // One wake at a time.
    assert!(lab_send(&mut e, CSID, "more").ok);
    assert!(e.take_launch_actions().is_empty());
    // The wake's turn: not mirrored, and its Stop gets the queued prompt.
    let turn2 =
        json!({"prompt": wake_prompt(&wake), "turn_id": "01a27877-0000-7000-8000-000000000001"});
    assert_eq!(
        done(codex_hook(&mut e, &rollout, "UserPromptSubmit", turn2)),
        confirmed()
    );
    drain(&mut events);
    match codex_hook(
        &mut e,
        &rollout,
        "Stop",
        json!({"last_assistant_message": "ready", "turn_id": "01a27877-0000-7000-8000-000000000001", "stop_hook_active": false}),
    ) {
        HookReply::Deliver(d) => assert_eq!(d.text, "[denrei] add a test"),
        _ => panic!("expected the prompt"),
    }
    assert!(
        !drain(&mut events)
            .iter()
            .any(|b| matches!(b, EventBody::MessageAssistant { .. }))
    );
    // The wake's marker is used up.
    let out = done(codex_hook(
        &mut e,
        &rollout,
        "UserPromptSubmit",
        json!({"prompt": wake_prompt(&wake), "turn_id": "01a27878-0000-7000-8000-000000000001"}),
    ));
    assert_eq!(out.unwrap()["decision"], "block");
}

pub(super) fn lab_send(e: &mut Engine, sid: &str, text: &str) -> CommandResult {
    e.command(
        "phone",
        &cmd(CommandOp::PromptSend {
            s: sid.into(),
            text: text.into(),
            attachments: vec![],
            epoch: None,
            after_seq: None,
            command: None,
        }),
    )
}

#[test]
fn a_wake_that_doesnt_start_is_withdrawn() {
    let lab = Lab::new();
    let rollout = lab.root.join("rollout.jsonl");
    std::fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/codex/rollout.jsonl"),
        &rollout,
    )
    .unwrap();
    let rollout = rollout.to_str().unwrap().to_owned();
    let mut e = lab.engine(Config::default());
    let id = launch_id(&lab.start(&mut e, Agent::Codex, &lab.repo, ""));
    e.launch_started(&id, None, Some(fake_exec(4242)));
    done(codex_hook(
        &mut e,
        &rollout,
        "UserPromptSubmit",
        json!({"prompt": launch_prompt(&id)}),
    ));
    done(codex_hook(
        &mut e,
        &rollout,
        "Stop",
        json!({"stop_hook_active": false}),
    ));
    e.launch_exec_exited(&id, None);
    e.take_launch_actions();
    // Nothing queued: no wake.
    let r = lab_send(&mut e, CSID, "go");
    assert!(r.message.unwrap().contains("resuming"));
    let Action::Wake { wake, .. } = e.take_launch_actions().remove(0) else {
        panic!("expected a wake")
    };
    let mut events = e.subscribe();
    e.launch_wake_timeout(&id, &wake);
    assert!(
        drain(&mut events)
            .iter()
            .any(|b| matches!(b, EventBody::Notice { code, .. } if code == "launch.wake_failed"))
    );
    assert_eq!(e.session(CSID).unwrap().queue, 1);
    // Its late turn is blocked; the next instruction wakes it again.
    let late = done(codex_hook(
        &mut e,
        &rollout,
        "UserPromptSubmit",
        json!({"prompt": wake_prompt(&wake), "turn_id": "01a27879-0000-7000-8000-000000000001"}),
    ));
    assert_eq!(late.unwrap()["decision"], "block");
    assert!(lab_send(&mut e, CSID, "again").ok);
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Wake { .. }]
    ));
}

/// A failed launch's reason keeps its code, also read back after a restart.
#[test]
fn a_failed_launch_keeps_its_reason_code() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let id = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let mut events = e.subscribe();
        let id = launch_id(&lab.start(&mut e, Agent::Codex, &lab.plain, "x"));
        e.launch_start_failed(&id, Text::command_not_found("codex"), None);
        let l = launches(&drain(&mut events));
        let last = l.last().unwrap();
        assert_eq!(last.state, LaunchState::Failed);
        assert_eq!(
            last.reason.as_deref(),
            Some("the codex command wasn't found")
        );
        assert_eq!(
            last.detail,
            Some(json!({"code": "command_not_found", "agent": "codex"}))
        );
        id
    };
    let e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    assert_eq!(
        e.launches[&id].rec.reason,
        Some(Text::command_not_found("codex"))
    );
}

#[test]
fn launches_after_a_restart() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let rollout = lab.root.join("rollout.jsonl");
    std::fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/codex/rollout.jsonl"),
        &rollout,
    )
    .unwrap();
    let rollout = rollout.to_str().unwrap().to_owned();
    let (starting_claude, starting_codex, bound_codex) = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let a = launch_id(&lab.start(&mut e, Agent::Claude, &lab.repo, "x"));
        e.launch_started(&a, Some("aaaa1111".into()), None);
        let b = launch_id(&lab.start(&mut e, Agent::Codex, &lab.plain, "x"));
        e.launch_started(&b, None, Some(fake_exec(1)));
        let c = launch_id(&lab.start(&mut e, Agent::Codex, &lab.repo, "x"));
        e.launch_started(&c, None, Some(fake_exec(2)));
        done(codex_hook(
            &mut e,
            &rollout,
            "UserPromptSubmit",
            json!({"prompt": launch_prompt(&c)}),
        ));
        (a, b, c)
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    let actions = e.take_launch_actions();
    assert!(actions.contains(&Action::Stop {
        id: starting_claude.clone(),
        agent: Agent::Claude,
        short_id: Some("aaaa1111".into())
    }));
    let Some(Action::KillLeftovers { launches, then }) = actions
        .iter()
        .find(|a| matches!(a, Action::KillLeftovers { .. }))
    else {
        panic!("{actions:?}")
    };
    let ids: Vec<&String> = launches.iter().map(|l| &l.id).collect();
    assert!(ids.contains(&&starting_codex) && ids.contains(&&bound_codex));
    // The wake waits until what the launches left is gone.
    assert!(matches!(&then[..], [Action::Wake { id, .. }] if *id == bound_codex));
    assert!(!actions.iter().any(|a| matches!(a, Action::Wake { .. })));
    for id in [&starting_claude, &starting_codex] {
        assert_eq!(e.launches[id].rec.state, LaunchState::Failed);
        assert_eq!(
            e.launches[id].rec.reason.as_ref().map(Text::english),
            Some("the denrei daemon restarted")
        );
    }
    let s = e.session(CSID).unwrap();
    assert_eq!(
        s.launch.unwrap().attach_hint,
        Some(format!("codex resume {THREAD}"))
    );
    assert_eq!(e.welcome_launches().len(), 1);
}

#[test]
fn a_claude_launch_binds_only_the_session_it_started() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    // The first prompt arrives before `claude --bg` answered: bound, the prompt waits.
    let id = launch_id(&lab.start(&mut e, Agent::Claude, &lab.repo, "go"));
    assert_eq!(
        done(claude_hook(
            &mut e,
            UUID,
            "UserPromptSubmit",
            json!({"prompt": launch_prompt(&id)})
        )),
        confirmed()
    );
    assert_eq!(e.session(LSID).unwrap().queue, 0);
    e.launch_started(&id, Some("b3372839".into()), None);
    assert_eq!(e.session(LSID).unwrap().queue, 1);
    assert_eq!(e.launches[&id].rec.state, LaunchState::Bound);

    // Another session bound first: when `--bg` names the one it started, the launch fails,
    // the wrong session goes rc off and gets nothing, and what was started is stopped.
    let other = "11111111-2222-4333-8444-555555555555";
    let id = launch_id(&lab.start(&mut e, Agent::Claude, &lab.plain, "secret"));
    e.take_launch_actions();
    assert_eq!(
        done(claude_hook(
            &mut e,
            other,
            "UserPromptSubmit",
            json!({"prompt": launch_prompt(&id)})
        )),
        confirmed()
    );
    e.launch_started(&id, Some("abcd1234".into()), None);
    let osid = format!("claude:{other}");
    let s = e.session(&osid).unwrap();
    assert!(!s.rc);
    assert_eq!(s.queue, 0);
    assert!(s.launch.is_none());
    assert_eq!(e.launches[&id].rec.state, LaunchState::Failed);
    assert_eq!(
        e.take_launch_actions(),
        vec![Action::Stop {
            id: id.clone(),
            agent: Agent::Claude,
            short_id: Some("abcd1234".into())
        }]
    );
    // What is stopped isn't that session's process: the session is never closed for it.
    assert_eq!(e.launch_gone_check(&id), None);
    e.launch_stopped(&id);
    assert_eq!(e.launch_gone_check(&id), None);
    // Its check turn still can't use tools.
    let out = done(claude_hook(
        &mut e,
        other,
        "PreToolUse",
        json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_use_id": "t1"}),
    ))
    .unwrap();
    assert_eq!(out["hookSpecificOutput"]["permissionDecision"], "deny");

    // Once `--bg` named its session, only that session binds.
    let id = launch_id(&lab.start(&mut e, Agent::Claude, &lab.plain, "x"));
    e.launch_started(&id, Some("99999999".into()), None);
    let third = "22222222-2222-4333-8444-555555555555";
    let out = done(claude_hook(
        &mut e,
        third,
        "UserPromptSubmit",
        json!({"prompt": launch_prompt(&id)}),
    ));
    assert_eq!(out.unwrap()["decision"], "block");
    assert_eq!(e.launches[&id].rec.state, LaunchState::Starting);
}

#[test]
fn the_same_command_starts_one_launch() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let c = cmd(CommandOp::LaunchStart {
        agent: Agent::Claude,
        path: lab.repo.clone(),
        worktree: false,
        prompt: None,
        attachments: vec![],
        model: None,
        effort: None,
        mode: None,
        resume: None,
    });
    let first = launch_id(&lab.command(&mut e, &c));
    e.take_launch_actions();
    // As if its stored result had expired.
    let reads = crate::launch::read(Agent::Claude, Some(&lab.repo), &lab.locations());
    e.set_launch_reads(Some(reads));
    let again = e.launch_command("phone", None, &c);
    assert_eq!(launch_id(&again), first);
    assert!(e.take_launch_actions().is_empty());
    assert_eq!(e.launches.len(), 1);
}

#[test]
fn a_path_is_matched_where_it_leads() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let link = lab.root.join("link-to-repo");
    std::os::unix::fs::symlink(&lab.repo, &link).unwrap();
    let id = launch_id(&lab.start(&mut e, Agent::Claude, link.to_str().unwrap(), "x"));
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Start { cwd, .. }] if *cwd == lab.repo
    ));
    assert_eq!(e.launches[&id].rec.cwd, lab.repo);
}

#[test]
fn codex_exec_ending_mid_turn_ends_the_turn_and_wakes() {
    let lab = Lab::new();
    let rollout = lab.root.join("rollout.jsonl");
    std::fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/codex/rollout.jsonl"),
        &rollout,
    )
    .unwrap();
    let rollout = rollout.to_str().unwrap().to_owned();
    let mut e = lab.engine(Config::default());
    let id = launch_id(&lab.start(&mut e, Agent::Codex, &lab.repo, "go"));
    // A Stop before the runner reported the exec still returns at once.
    assert!(e.launches[&id].exec_running);
    done(codex_hook(
        &mut e,
        &rollout,
        "UserPromptSubmit",
        json!({"prompt": launch_prompt(&id)}),
    ));
    e.take_launch_actions();
    // exec ends before its turn's Stop.
    e.launch_exec_exited(&id, Some(Text::plain("killed")));
    assert_eq!(turn_of(&e, CSID), TurnState::Idle);
    let Action::Wake { wake, .. } = e.take_launch_actions().remove(0) else {
        panic!("expected a wake")
    };
    // rc off withdraws the wake.
    let off = cmd(CommandOp::SessionRcOff { s: CSID.into() });
    assert!(e.command("phone", &off).ok);
    assert!(!e.launch_wake_wanted(&id, &wake));
}

pub(super) fn turn_of(e: &Engine, sid: &str) -> TurnState {
    e.sessions[sid].rec.turn
}

#[test]
fn a_purged_session_ends_its_launch() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = bound_claude(&lab, &mut e, "x");
    e.launch_session_purged(LSID);
    assert_eq!(e.launches[&id].rec.state, LaunchState::Ended);
}

#[test]
fn a_stop_not_done_is_done_again_after_a_restart() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let (done_id, pending_id) = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let a = bound_claude(&lab, &mut e, "x");
        let end = |l: &str| {
            cmd(CommandOp::SessionEnd {
                s: None,
                launch: Some(l.to_owned()),
            })
        };
        assert!(e.command("phone", &end(&a)).ok);
        e.launch_stopped(&a);
        let b = launch_id(&lab.start(&mut e, Agent::Claude, &lab.plain, "y"));
        e.launch_started(&b, Some("cccc3333".into()), None);
        assert!(e.command("phone", &end(&b)).ok);
        (a, b)
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    let actions = e.take_launch_actions();
    assert_eq!(actions.len(), 2, "{actions:?}");
    assert!(actions.contains(&Action::Stop {
        id: pending_id.clone(),
        agent: Agent::Claude,
        short_id: Some("cccc3333".into())
    }));
    // The one stopped left its session open: it is checked.
    assert!(actions.contains(&Action::ConfirmGone {
        id: done_id.clone(),
        short_id: "b3372839".into(),
    }));
    assert!(!e.launches[&done_id].rec.stop_pending);
    e.launch_stopped(&pending_id);
    assert!(!e.launches[&pending_id].rec.stop_pending);
}

#[test]
fn an_unconfirmed_claude_launch_takes_nothing_from_devices() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = launch_id(&lab.start(&mut e, Agent::Claude, &lab.repo, "first"));
    done(claude_hook(
        &mut e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": launch_prompt(&id)}),
    ));
    let r = lab_send(&mut e, LSID, "follow-up");
    assert_eq!(r.code.as_deref(), Some("unsynced"));
    e.launch_started(&id, Some("b3372839".into()), None);
    assert!(lab_send(&mut e, LSID, "follow-up").ok);
    let queue: Vec<String> = e.sessions[LSID]
        .queue
        .iter()
        .map(|p| p.text.clone())
        .collect();
    assert_eq!(queue, ["first", "follow-up"]);

    // rc off before `--bg` answered: the prompt isn't queued later, in a new epoch.
    let id = launch_id(&lab.start(&mut e, Agent::Claude, &lab.plain, "old"));
    let other = "33333333-2222-4333-8444-555555555555";
    let osid = format!("claude:{other}");
    done(claude_hook(
        &mut e,
        other,
        "UserPromptSubmit",
        json!({"prompt": launch_prompt(&id)}),
    ));
    let off = cmd(CommandOp::SessionRcOff { s: osid.clone() });
    assert!(e.command("phone", &off).ok);
    e.launch_started(&id, Some("33333333".into()), None);
    assert!(e.sessions[&osid].queue.is_empty());
}

#[test]
fn ending_a_launch_whose_session_is_gone_leaves_other_sessions() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = bound_claude(&lab, &mut e, "x");
    // The session now belongs to no launch (as after a purge and a new rc on at the PC).
    e.sessions.get_mut(LSID).unwrap().launch = None;
    e.take_launch_actions();
    let end = cmd(CommandOp::SessionEnd {
        s: None,
        launch: Some(id.clone()),
    });
    assert!(e.command("phone", &end).ok);
    assert!(e.session(LSID).unwrap().rc);
    assert_eq!(e.launches[&id].rec.state, LaunchState::Ended);
}

#[test]
fn ending_a_codex_launch_in_its_exec_settles_the_turn() {
    let lab = Lab::new();
    let rollout = lab.root.join("rollout.jsonl");
    std::fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/codex/rollout.jsonl"),
        &rollout,
    )
    .unwrap();
    let rollout = rollout.to_str().unwrap().to_owned();
    let mut e = lab.engine(Config::default());
    let id = launch_id(&lab.start(&mut e, Agent::Codex, &lab.repo, "go"));
    e.launch_started(&id, None, Some(fake_exec(4242)));
    done(codex_hook(
        &mut e,
        &rollout,
        "UserPromptSubmit",
        json!({"prompt": launch_prompt(&id)}),
    ));
    // The instruction is queued; the launch keeps no copy.
    assert!(e.launches[&id].rec.prompt.is_empty());
    let end = cmd(CommandOp::SessionEnd {
        s: Some(CSID.into()),
        launch: None,
    });
    assert!(e.command("phone", &end).ok);
    assert_eq!(turn_of(&e, CSID), TurnState::Stopping);
    e.launch_exec_exited(&id, None);
    assert_eq!(turn_of(&e, CSID), TurnState::Idle);
}

#[test]
fn a_session_a_launch_let_go_works_after_rc_on() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = launch_id(&lab.start(&mut e, Agent::Claude, &lab.repo, "x"));
    let other = "44444444-2222-4333-8444-555555555555";
    let osid = format!("claude:{other}");
    done(claude_hook(
        &mut e,
        other,
        "UserPromptSubmit",
        json!({"prompt": launch_prompt(&id)}),
    ));
    e.launch_start_failed(&id, Text::plain("boom"), None);
    assert!(!e.sessions[&osid].rec.rc);
    assert!(!e.sessions[&osid].provisional);
    assert!(!e.launches[&id].rec.stop_pending);
}

#[test]
fn the_session_end_of_a_launch_exec_keeps_the_session() {
    let lab = Lab::new();
    let rollout = lab.root.join("rollout.jsonl");
    std::fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/codex/rollout.jsonl"),
        &rollout,
    )
    .unwrap();
    let rollout = rollout.to_str().unwrap().to_owned();
    let mut e = lab.engine(Config::default());
    let id = launch_id(&lab.start(&mut e, Agent::Codex, &lab.repo, "go"));
    e.launch_started(&id, None, Some(fake_exec(4242)));
    done(codex_hook(
        &mut e,
        &rollout,
        "UserPromptSubmit",
        json!({"prompt": launch_prompt(&id)}),
    ));
    done(codex_hook(
        &mut e,
        &rollout,
        "Stop",
        json!({"stop_hook_active": false}),
    ));
    // exec ends its session as it exits.
    done(codex_hook(
        &mut e,
        &rollout,
        "SessionEnd",
        json!({"reason": "other"}),
    ));
    let s = e.session(CSID).unwrap();
    assert!(s.rc);
    assert_eq!(s.queue, 1);
    e.take_launch_actions();
    e.launch_exec_exited(&id, None);
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Wake { .. }]
    ));
}

#[test]
fn ending_a_resident_codex_turn_waits_for_codex() {
    let lab = Lab::new();
    let rollout = lab.root.join("rollout.jsonl");
    std::fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/codex/rollout.jsonl"),
        &rollout,
    )
    .unwrap();
    let rollout = rollout.to_str().unwrap().to_owned();
    let mut e = lab.engine(Config::default());
    let id = launch_id(&lab.start(&mut e, Agent::Codex, &lab.repo, "go"));
    e.launch_started(&id, None, Some(fake_exec(4242)));
    done(codex_hook(
        &mut e,
        &rollout,
        "UserPromptSubmit",
        json!({"prompt": launch_prompt(&id)}),
    ));
    done(codex_hook(
        &mut e,
        &rollout,
        "Stop",
        json!({"stop_hook_active": false}),
    ));
    e.take_launch_actions();
    e.launch_exec_exited(&id, None);
    let Action::Wake { wake, .. } = e.take_launch_actions().remove(0) else {
        panic!("expected a wake")
    };
    let turn =
        json!({"prompt": wake_prompt(&wake), "turn_id": "01a27877-0000-7000-8000-000000000009"});
    done(codex_hook(&mut e, &rollout, "UserPromptSubmit", turn));
    let end = cmd(CommandOp::SessionEnd {
        s: Some(CSID.into()),
        launch: None,
    });
    assert!(e.command("phone", &end).ok);
    assert_eq!(turn_of(&e, CSID), TurnState::Stopping);
    // No exec to end: nothing is left for the runner, and the turn is Codex's to end.
    assert!(
        !e.take_launch_actions()
            .iter()
            .any(|a| matches!(a, Action::Stop { .. }))
    );
    assert!(!e.launches[&id].rec.stop_pending);
    e.launch_stopped(&id);
    assert_eq!(turn_of(&e, CSID), TurnState::Stopping);
}

#[test]
fn a_turn_stopping_in_an_exec_from_before_a_restart_ends_with_it() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let rollout = lab.root.join("rollout.jsonl");
    std::fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/codex/rollout.jsonl"),
        &rollout,
    )
    .unwrap();
    let rollout = rollout.to_str().unwrap().to_owned();
    let id = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let id = launch_id(&lab.start(&mut e, Agent::Codex, &lab.repo, "go"));
        e.launch_started(&id, None, Some(fake_exec(4242)));
        done(codex_hook(
            &mut e,
            &rollout,
            "UserPromptSubmit",
            json!({"prompt": launch_prompt(&id)}),
        ));
        let stop = cmd(CommandOp::TurnStop {
            s: CSID.into(),
            generation: None,
        });
        assert!(e.command("phone", &stop).ok);
        assert_eq!(turn_of(&e, CSID), TurnState::Stopping);
        id
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    assert_eq!(turn_of(&e, CSID), TurnState::Stopping);
    // No wake while the stop is unconfirmed; the cleanup ends the exec, and its turn.
    match &e.take_launch_actions()[..] {
        [Action::KillLeftovers { then, .. }] => assert!(then.is_empty()),
        other => panic!("expected the cleanup, got {other:?}"),
    }
    e.launch_stopped(&id);
    assert_eq!(turn_of(&e, CSID), TurnState::Idle);
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Wake { .. }]
    ));
}

/// A bound Codex launch whose exec has ended, its session resident and idle.
pub(super) fn resident_codex(lab: &Lab, e: &mut Engine, rollout: &str) -> String {
    let id = launch_id(&lab.start(e, Agent::Codex, &lab.repo, ""));
    e.launch_started(&id, None, Some(fake_exec(4242)));
    done(codex_hook(
        e,
        rollout,
        "UserPromptSubmit",
        json!({"prompt": launch_prompt(&id)}),
    ));
    done(codex_hook(
        e,
        rollout,
        "Stop",
        json!({"stop_hook_active": false}),
    ));
    e.launch_exec_exited(&id, None);
    e.take_launch_actions();
    id
}

#[test]
fn a_wake_waits_for_a_stop_in_progress() {
    let lab = Lab::new();
    let rollout = lab.root.join("rollout.jsonl");
    std::fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/codex/rollout.jsonl"),
        &rollout,
    )
    .unwrap();
    let rollout = rollout.to_str().unwrap().to_owned();
    let mut e = lab.engine(Config::default());
    resident_codex(&lab, &mut e, &rollout);
    e.sessions.get_mut(CSID).unwrap().rec.turn = TurnState::Stopping;
    assert!(!e.maybe_wake(CSID, true));
    e.sessions.get_mut(CSID).unwrap().rec.turn = TurnState::Idle;
    assert!(e.maybe_wake(CSID, true));
}

#[test]
fn a_stale_offer_lets_the_next_instruction_wake() {
    let lab = Lab::new();
    let rollout = lab.root.join("rollout.jsonl");
    std::fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/codex/rollout.jsonl"),
        &rollout,
    )
    .unwrap();
    let rollout = rollout.to_str().unwrap().to_owned();
    let mut e = lab.engine(Config::default());
    resident_codex(&lab, &mut e, &rollout);
    assert!(lab_send(&mut e, CSID, "first").ok);
    let Action::Wake { wake, .. } = e.take_launch_actions().remove(0) else {
        panic!("expected a wake")
    };
    let turn =
        json!({"prompt": wake_prompt(&wake), "turn_id": "01a27877-0000-7000-8000-00000000000a"});
    done(codex_hook(&mut e, &rollout, "UserPromptSubmit", turn));
    let HookReply::Deliver(offer) = codex_hook(
        &mut e,
        &rollout,
        "Stop",
        json!({"turn_id": "01a27877-0000-7000-8000-00000000000a", "stop_hook_active": false}),
    ) else {
        panic!("expected the instruction")
    };
    // The phone stops it before Codex takes it, and sends another.
    let stop = cmd(CommandOp::TurnStop {
        s: CSID.into(),
        generation: None,
    });
    assert!(e.command("phone", &stop).ok);
    assert!(lab_send(&mut e, CSID, "second").ok);
    assert!(e.take_launch_actions().is_empty());
    // The offer comes back unused: the thread is free, so the second wakes it.
    assert!(e.confirm_delivery(&offer).is_none());
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Wake { .. }]
    ));
}

#[test]
fn an_exec_from_before_a_restart_keeps_its_session() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let rollout = lab.root.join("rollout.jsonl");
    std::fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/codex/rollout.jsonl"),
        &rollout,
    )
    .unwrap();
    let rollout = rollout.to_str().unwrap().to_owned();
    let id = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let id = launch_id(&lab.start(&mut e, Agent::Codex, &lab.repo, "go"));
        e.launch_started(&id, None, Some(fake_exec(4242)));
        done(codex_hook(
            &mut e,
            &rollout,
            "UserPromptSubmit",
            json!({"prompt": launch_prompt(&id)}),
        ));
        id
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    // The old exec ends as it is terminated: its SessionEnd keeps the session.
    done(codex_hook(
        &mut e,
        &rollout,
        "SessionEnd",
        json!({"reason": "other"}),
    ));
    assert!(e.session(CSID).unwrap().rc);
    e.launch_stopped(&id);
    assert!(!e.launches[&id].exec_running);
}

/// A copy of the Codex rollout fixture in `lab`.
pub(super) fn lab_rollout(lab: &Lab) -> String {
    let rollout = lab.root.join("rollout.jsonl");
    std::fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/codex/rollout.jsonl"),
        &rollout,
    )
    .unwrap();
    rollout.to_str().unwrap().to_owned()
}

#[test]
fn an_exec_not_known_at_a_restart_is_left_alone() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let rollout = lab_rollout(&lab);
    let id = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let id = launch_id(&lab.start(&mut e, Agent::Codex, &lab.repo, "go"));
        // The exec binds before the runner stores what it is; then the daemon goes away.
        done(codex_hook(
            &mut e,
            &rollout,
            "UserPromptSubmit",
            json!({"prompt": launch_prompt(&id)}),
        ));
        id
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    // Nothing that can't be told from other processes is signalled.
    assert!(
        !e.take_launch_actions()
            .iter()
            .any(|a| matches!(a, Action::KillLeftovers { .. }))
    );
    assert!(!e.launches[&id].exec_running && !e.launches[&id].rec.stop_pending);
}

#[test]
fn a_leftover_not_ended_is_tried_again_by_end() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let rollout = lab_rollout(&lab);
    let id = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let id = launch_id(&lab.start(&mut e, Agent::Codex, &lab.repo, "go"));
        e.launch_started(&id, None, Some(fake_exec(4242)));
        done(codex_hook(
            &mut e,
            &rollout,
            "UserPromptSubmit",
            json!({"prompt": launch_prompt(&id)}),
        ));
        id
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    let mut events = e.subscribe();
    e.take_launch_actions();
    // The cleanup couldn't end it: shown, as an exec was known to run.
    e.launch_stop_failed(&id, Text::plain("its codex exec didn't end"));
    assert!(e.launches[&id].rec.stop_pending);
    let shown = |evs: &[EventBody]| {
        evs.iter().any(|b| {
            matches!(b, EventBody::Notice { code, launch: Some(l), .. }
                if code == "launch.stop_failed" && *l == id)
        })
    };
    assert!(shown(&drain(&mut events)));
    let end = || {
        cmd(CommandOp::SessionEnd {
            s: None,
            launch: Some(id.clone()),
        })
    };
    assert!(e.command("phone", &end()).ok);
    let again = |e: &mut Engine| {
        e.take_launch_actions().iter().any(|a| {
            matches!(a, Action::KillLeftovers { launches, then }
                if then.is_empty() && launches.len() == 1 && launches[0].id == id)
        })
    };
    assert!(again(&mut e));
    // Ended now; while that try runs, End has nothing more to do.
    let r = e.command("phone", &end());
    assert_eq!(r.message.as_deref(), Some("already ended"));
    assert!(!again(&mut e));
    // It fails too: shown, and End tries again.
    drain(&mut events);
    e.launch_stop_failed(&id, Text::plain("processes couldn't be listed"));
    assert!(shown(&drain(&mut events)));
    let r = e.command("phone", &end());
    assert_eq!(r.message.as_deref(), Some("stopping"));
    assert!(again(&mut e));
    // Its success is told too.
    e.launch_stopped(&id);
    assert!(!e.launches[&id].rec.stop_pending);
    assert!(drain(&mut events).iter().any(|b| {
        matches!(b, EventBody::Notice { code, launch: Some(l), .. }
            if code == "launch.stopped" && *l == id)
    }));
    let r = e.command("phone", &end());
    assert_eq!(r.message.as_deref(), Some("already ended"));
}

#[test]
fn a_session_resumed_during_cleanup_is_woken_for_its_queue() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let rollout = lab_rollout(&lab);
    let id = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        // Bound, its exec still running at the restart.
        let id = launch_id(&lab.start(&mut e, Agent::Codex, &lab.repo, ""));
        e.launch_started(&id, None, Some(fake_exec(4242)));
        done(codex_hook(
            &mut e,
            &rollout,
            "UserPromptSubmit",
            json!({"prompt": launch_prompt(&id)}),
        ));
        done(codex_hook(
            &mut e,
            &rollout,
            "Stop",
            json!({"stop_hook_active": false}),
        ));
        id
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    // The recovery wake waits for the cleanup; the PC turns rc on again meanwhile, which
    // withdraws it.
    let Action::KillLeftovers { then, .. } = e.take_launch_actions().remove(0) else {
        panic!("expected the cleanup")
    };
    assert!(matches!(&then[..], [Action::Wake { .. }]));
    e.launches.get_mut(&id).unwrap().wake = None;
    e.sessions.get_mut(CSID).unwrap().rec.synced = true;
    assert!(lab_send(&mut e, CSID, "next").ok);
    // In the exec phase until the cleanup ends: no wake yet.
    e.launches.get_mut(&id).unwrap().exec_running = true;
    assert!(!e.maybe_wake(CSID, false));
    e.launch_stopped(&id);
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Wake { .. }]
    ));
}

#[test]
fn a_wake_turn_that_never_runs_is_withdrawn() {
    let lab = Lab::new();
    let rollout = lab_rollout(&lab);
    let mut e = lab.engine(Config::default());
    let id = resident_codex(&lab, &mut e, &rollout);
    assert!(lab_send(&mut e, CSID, "first").ok);
    let Action::Wake { wake, .. } = e.take_launch_actions().remove(0) else {
        panic!("expected a wake")
    };
    // Let run, but the hook client never hears it and blocks the prompt.
    let turn =
        json!({"prompt": wake_prompt(&wake), "turn_id": "01a27877-0000-7000-8000-00000000000b"});
    assert_eq!(
        done(codex_hook(&mut e, &rollout, "UserPromptSubmit", turn)),
        confirmed()
    );
    assert_eq!(turn_of(&e, CSID), TurnState::Running);
    // The timer, set when the wake was sent, finds the turn younger than the timeout.
    assert!(e.launch_wake_timeout(&id, &wake).is_some());
    e.launches.get_mut(&id).unwrap().woke.as_mut().unwrap().at -= 121_000;
    let mut events = e.subscribe();
    assert!(e.launch_wake_timeout(&id, &wake).is_none());
    assert_eq!(turn_of(&e, CSID), TurnState::Idle);
    assert!(
        drain(&mut events)
            .iter()
            .any(|b| matches!(b, EventBody::Notice { code, .. } if code == "launch.wake_failed"))
    );
    assert_eq!(e.session(CSID).unwrap().queue, 1);
    assert!(lab_send(&mut e, CSID, "again").ok);
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Wake { .. }]
    ));
}

#[test]
fn a_wake_turn_that_runs_outlives_the_timeout() {
    let lab = Lab::new();
    let rollout = lab_rollout(&lab);
    let mut e = lab.engine(Config::default());
    let id = resident_codex(&lab, &mut e, &rollout);
    assert!(lab_send(&mut e, CSID, "first").ok);
    let Action::Wake { wake, .. } = e.take_launch_actions().remove(0) else {
        panic!("expected a wake")
    };
    let turn_id = "01a27877-0000-7000-8000-00000000000c";
    done(codex_hook(
        &mut e,
        &rollout,
        "UserPromptSubmit",
        json!({"prompt": wake_prompt(&wake), "turn_id": turn_id}),
    ));
    // A later hook of the turn shows it ran.
    done(codex_hook(
        &mut e,
        &rollout,
        "PreToolUse",
        json!({"turn_id": turn_id, "tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_use_id": "t1"}),
    ));
    assert!(e.launches[&id].woke.is_none());
    assert!(e.launch_wake_timeout(&id, &wake).is_none());
    assert_eq!(turn_of(&e, CSID), TurnState::Running);
}

#[test]
fn a_failed_bg_that_named_its_session_stops_it() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = launch_id(&lab.start(&mut e, Agent::Claude, &lab.repo, "go"));
    e.take_launch_actions();
    e.launch_start_failed(
        &id,
        Text::plain("later step failed"),
        Some("b3372839".into()),
    );
    assert_eq!(e.launches[&id].rec.state, LaunchState::Failed);
    assert!(e.launches[&id].rec.stop_pending);
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Stop { short_id: Some(s), .. }] if s == "b3372839"
    ));
}

#[test]
fn an_ended_wake_turn_that_never_runs_is_settled() {
    let lab = Lab::new();
    let rollout = lab_rollout(&lab);
    let mut e = lab.engine(Config::default());
    let id = resident_codex(&lab, &mut e, &rollout);
    assert!(lab_send(&mut e, CSID, "first").ok);
    let Action::Wake { wake, .. } = e.take_launch_actions().remove(0) else {
        panic!("expected a wake")
    };
    let turn =
        json!({"prompt": wake_prompt(&wake), "turn_id": "01a27877-0000-7000-8000-00000000000d"});
    done(codex_hook(&mut e, &rollout, "UserPromptSubmit", turn));
    let end = cmd(CommandOp::SessionEnd {
        s: Some(CSID.into()),
        launch: None,
    });
    assert!(e.command("phone", &end).ok);
    assert_eq!(turn_of(&e, CSID), TurnState::Stopping);
    // The ended launch keeps the wake's timer.
    assert!(
        !e.launch_actions
            .iter()
            .any(|a| matches!(a, Action::Forget { .. }))
    );
    // No hook ever comes: the wake's timeout ends the turn.
    e.launches.get_mut(&id).unwrap().woke.as_mut().unwrap().at -= 121_000;
    assert!(e.launch_wake_timeout(&id, &wake).is_none());
    assert_eq!(turn_of(&e, CSID), TurnState::Idle);
}

#[test]
fn a_launch_binds_only_in_its_directory() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = launch_id(&lab.start(&mut e, Agent::Claude, &lab.repo, "go"));
    e.launch_started(&id, Some("b3372839".into()), None);
    // The right secret from elsewhere is still refused.
    let out = done(claude_hook(
        &mut e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": launch_prompt(&id), "cwd": lab.plain}),
    ));
    assert_eq!(out.unwrap()["decision"], "block");
    assert!(e.sessions.is_empty());
    assert_eq!(e.launches[&id].rec.state, LaunchState::Starting);
    // The secret is the marker; the launch id devices see isn't.
    let out = done(claude_hook(
        &mut e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": format!("[denrei {id}{id}{id}{id}] x"), "cwd": lab.repo}),
    ));
    assert_eq!(out.unwrap()["decision"], "block");
    // A worktree launch binds in a worktree of its directory.
    let wt = cmd(CommandOp::LaunchStart {
        agent: Agent::Claude,
        path: lab.repo.clone(),
        worktree: true,
        prompt: None,
        attachments: vec![],
        model: None,
        effort: None,
        mode: None,
        resume: None,
    });
    let wid = launch_id(&lab.command(&mut e, &wt));
    let dir = format!("{}/.claude/worktrees/w1", lab.repo);
    std::fs::create_dir_all(&dir).unwrap();
    assert_eq!(
        done(claude_hook(
            &mut e,
            UUID,
            "UserPromptSubmit",
            json!({"prompt": launch_prompt(&wid), "cwd": dir}),
        )),
        confirmed()
    );
    // Nothing a device sees carries a secret.
    let secret = e.launches[&wid].rec.secret.clone();
    assert!(
        !serde_json::to_string(&e.summaries())
            .unwrap()
            .contains(&secret)
    );
}

#[test]
fn ending_a_provisional_launch_cancels_it() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = launch_id(&lab.start(&mut e, Agent::Claude, &lab.repo, "go"));
    // Bound before `claude --bg` answered: not yet known to be its session.
    assert_eq!(
        done(claude_hook(
            &mut e,
            UUID,
            "UserPromptSubmit",
            json!({"prompt": launch_prompt(&id)})
        )),
        confirmed()
    );
    let end = cmd(CommandOp::SessionEnd {
        s: Some(LSID.into()),
        launch: None,
    });
    let r = e.command("phone", &end);
    assert_eq!(r.message.as_deref(), Some("cancelled"));
    assert_eq!(e.launches[&id].rec.state, LaunchState::Cancelled);
    // The session leaves the launch; its turn isn't stopped.
    assert_ne!(turn_of(&e, LSID), TurnState::Stopping);
    assert!(e.sessions[LSID].launch.is_none());
}

#[test]
fn staleness_is_measured_on_the_daemon_clock() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let start = |sent_at: i64| {
        let mut c = cmd(CommandOp::LaunchStart {
            agent: Agent::Claude,
            path: lab.repo.clone(),
            worktree: false,
            prompt: None,
            attachments: vec![],
            model: None,
            effort: None,
            mode: None,
            resume: None,
        });
        c.sent_at = sent_at;
        c
    };
    // The phone's clock is 15 minutes behind: corrected by its channel's offset.
    let behind = 15 * 60 * 1000;
    let now = now_ms();
    e.set_command_clock(Some((now, behind)));
    assert!(lab.command(&mut e, &start(now - behind)).ok);
    e.set_command_clock(None);
    let r = lab.command(&mut e, &start(now - behind));
    assert_eq!(r.code.as_deref(), Some("stale"));
    // Measured from when it was received, not when it is run.
    e.set_command_clock(Some((now - 11 * 60 * 1000, 0)));
    assert!(lab.command(&mut e, &start(now - 11 * 60 * 1000)).ok);
}

#[test]
fn an_ended_launch_still_to_stop_is_ended_again_by_its_session() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let id = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let id = bound_claude(&lab, &mut e, "go");
        let end = cmd(CommandOp::SessionEnd {
            s: Some(LSID.into()),
            launch: None,
        });
        assert!(e.command("phone", &end).ok);
        id
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    assert!(e.launches[&id].rec.stop_pending);
    e.take_launch_actions();
    e.launch_stop_failed(&id, Text::plain("claude stop: it took too long"));
    let end = cmd(CommandOp::SessionEnd {
        s: Some(LSID.into()),
        launch: None,
    });
    let r = e.command("phone", &end);
    assert_eq!(r.message.as_deref(), Some("stopping"));
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Stop { short_id: Some(s), .. }] if s == "b3372839"
    ));
}

#[test]
fn a_check_turn_stays_one_across_a_restart() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        bound_claude(&lab, &mut e, "go");
    }
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    assert!(e.sessions[LSID].on_turn);
    let out = done(claude_hook(
        &mut e,
        UUID,
        "PreToolUse",
        json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_use_id": "t1"}),
    ))
    .unwrap();
    assert_eq!(out["hookSpecificOutput"]["permissionDecision"], "deny");
}

#[test]
fn a_cleanup_that_failed_is_tried_again_by_the_next_instruction() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let rollout = lab_rollout(&lab);
    let id = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let id = launch_id(&lab.start(&mut e, Agent::Codex, &lab.repo, ""));
        e.launch_started(&id, None, Some(fake_exec(4242)));
        done(codex_hook(
            &mut e,
            &rollout,
            "UserPromptSubmit",
            json!({"prompt": launch_prompt(&id)}),
        ));
        done(codex_hook(
            &mut e,
            &rollout,
            "Stop",
            json!({"stop_hook_active": false}),
        ));
        id
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    let Action::KillLeftovers { then, .. } = e.take_launch_actions().remove(0) else {
        panic!("expected the cleanup")
    };
    let [Action::Wake { wake, .. }] = &then[..] else {
        panic!("expected a wake after it")
    };
    // The cleanup fails, and with it the wake that waited for it.
    e.launch_stop_failed(&id, Text::plain("its codex exec didn't end"));
    e.launch_wake_failed(
        &id,
        wake,
        Text::plain("the exec from before the restart couldn't be ended"),
    );
    // Still unsynced: the instruction is refused, and the cleanup tried again.
    let r = lab_send(&mut e, CSID, "go");
    assert!(!r.ok);
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::KillLeftovers { launches, .. }] if launches[0].id == id
    ));
    // Once the exec is gone, the session is woken.
    e.launch_stopped(&id);
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::Wake { .. }]
    ));
}

#[test]
fn an_ended_launch_ends_its_timers() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = launch_id(&lab.start(&mut e, Agent::Claude, &lab.repo, "go"));
    e.take_launch_actions();
    e.launch_bind_timeout(&id);
    assert!(
        e.launch_actions
            .iter()
            .any(|a| matches!(a, Action::Forget { id: f } if *f == id))
    );
}

#[test]
fn ending_a_launch_not_confirmed_after_rc_on_cancels_it() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = launch_id(&lab.start(&mut e, Agent::Claude, &lab.repo, "go"));
    done(claude_hook(
        &mut e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": launch_prompt(&id)}),
    ));
    // Turned on at the PC before `claude --bg` answered: still not known to be the launch's.
    claude_hook(
        &mut e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": "/denrei:on"}),
    );
    assert!(!e.sessions[LSID].provisional);
    let end = cmd(CommandOp::SessionEnd {
        s: Some(LSID.into()),
        launch: None,
    });
    let r = e.command("phone", &end);
    assert_eq!(r.message.as_deref(), Some("cancelled"));
    assert_eq!(e.launches[&id].rec.state, LaunchState::Cancelled);
    assert_ne!(turn_of(&e, LSID), TurnState::Stopping);
    assert!(e.sessions[LSID].launch.is_none());
}

#[test]
fn a_failed_cleanup_is_tried_again_while_its_turn_stops() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let rollout = lab_rollout(&lab);
    let id = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let id = launch_id(&lab.start(&mut e, Agent::Codex, &lab.repo, ""));
        e.launch_started(&id, None, Some(fake_exec(4242)));
        done(codex_hook(
            &mut e,
            &rollout,
            "UserPromptSubmit",
            json!({"prompt": launch_prompt(&id)}),
        ));
        id
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::KillLeftovers { .. }, ..]
    ));
    e.launch_stop_failed(&id, Text::plain("its codex exec didn't end"));
    // Re-synced, its turn being stopped: the instruction is queued, and the cleanup tried.
    let s = e.sessions.get_mut(CSID).unwrap();
    s.rec.turn = TurnState::Stopping;
    s.rec.synced = true;
    assert!(lab_send(&mut e, CSID, "go").ok);
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::KillLeftovers { launches, .. }] if launches[0].id == id
    ));
}

#[test]
fn a_check_turn_ending_after_a_restart_is_not_mirrored() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let id = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        bound_claude(&lab, &mut e, "go")
    };
    let mirrored = |evs: &[EventBody]| {
        evs.iter()
            .any(|b| matches!(b, EventBody::MessageAssistant { .. }))
    };
    let stop = json!({"stop_hook_active": false, "last_assistant_message": "the reply"});
    let wanted = json!({"session_id": UUID, "transcript_path": "/t.jsonl"});
    // Its transcript ends with the check's marked prompt: that turn's Stop, not mirrored.
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    assert_eq!(
        e.last_prompt_wanted(Agent::Claude, "Stop", &wanted)
            .as_deref(),
        Some("/t.jsonl")
    );
    let mut events = e.subscribe();
    let secret = e.launches[&id].rec.secret.clone();
    e.set_hook_last_prompt(Some(launch_prompt(&secret)));
    claude_hook(&mut e, UUID, "Stop", stop.clone());
    assert!(!mirrored(&drain(&mut events)));
    assert!(!e.sessions[LSID].rec.check_turn);
    drop(e);
    // Another prompt, or none known: a PC turn's reply, mirrored.
    for last in [Some("fix the bug".to_owned()), None] {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.sessions.get_mut(LSID).unwrap().rec.check_turn = true;
        e.sessions.get_mut(LSID).unwrap().on_turn = true;
        e.sessions.get_mut(LSID).unwrap().rec.synced = false;
        let mut events = e.subscribe();
        e.set_hook_last_prompt(last);
        claude_hook(&mut e, UUID, "Stop", stop.clone());
        assert!(mirrored(&drain(&mut events)));
        assert!(!e.sessions[LSID].rec.check_turn);
    }
}

#[test]
fn a_check_turn_ends_with_a_hook_of_another_turn() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        bound_claude(&lab, &mut e, "go");
    }
    // An unmarked prompt after a restart: a PC turn, whose tools aren't denied.
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    assert!(e.sessions[LSID].rec.check_turn);
    claude_hook(
        &mut e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": "fix the bug"}),
    );
    assert!(!e.sessions[LSID].rec.check_turn);
    assert!(!e.sessions[LSID].on_turn);
    let out = done(claude_hook(
        &mut e,
        UUID,
        "PreToolUse",
        json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_use_id": "t2"}),
    ));
    assert_ne!(
        out.as_ref()
            .and_then(|o| o.pointer("/hookSpecificOutput/permissionDecision")),
        Some(&json!("deny"))
    );

    // Codex: a hook naming another turn.
    let rollout = lab_rollout(&lab);
    let mut e = lab.engine(Config::default());
    resident_codex(&lab, &mut e, &rollout);
    let s = e.sessions.get_mut(CSID).unwrap();
    s.rec.check_turn = true;
    s.on_turn = true;
    s.rec.turn_prompt_id = Some("01a27877-0000-7000-8000-0000000000aa".into());
    codex_hook(
        &mut e,
        &rollout,
        "PreToolUse",
        json!({"turn_id": "01a27877-0000-7000-8000-0000000000bb", "tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_use_id": "t3"}),
    );
    assert!(!e.sessions[CSID].rec.check_turn);
}

#[test]
fn launch_updates_name_their_command() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let mut events = e.subscribe();
    let r = lab.start(&mut e, Agent::Claude, &lab.repo, "go");
    let id = launch_id(&r);
    let first = launches(&drain(&mut events)).remove(0);
    assert_eq!(first.launch, id);
    assert_eq!(first.state, LaunchState::Starting);
    assert_eq!(first.command_id.as_deref(), Some(r.command_id.as_str()));
    assert_eq!(first.device, "phone");
}

#[test]
fn a_launch_s_images_go_with_its_first_instruction() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let dir = crate::attach::ensure_dir(&lab.root.join("attachments")).unwrap();
    e.set_attachments_dir(dir.clone());
    let png = crate::attach::tests::png(8, 8, false);
    let aid = super::attachments::upload(&mut e, "dev1", &png).unwrap();
    let start = |e: &mut Engine, owner: &str| {
        let c = cmd(CommandOp::LaunchStart {
            agent: Agent::Claude,
            path: lab.repo.clone(),
            worktree: false,
            prompt: Some("what is this?".into()),
            attachments: vec![aid.clone()],
            model: None,
            effort: None,
            mode: None,
            resume: None,
        });
        let reads = Engine::launch_reads_wanted(&c)
            .map(|(agent, path)| crate::launch::read(agent, path.as_deref(), &lab.locations()));
        e.set_launch_reads(reads);
        e.device_command("phone", owner, &c)
    };
    // Another device's upload can't go with a launch.
    assert_eq!(
        start(&mut e, "dev2").code.as_deref(),
        Some("bad_attachment")
    );
    let id = launch_id(&start(&mut e, "dev1"));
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
    let file = dir.join(format!("{aid}.png"));
    match claude_hook(
        &mut e,
        UUID,
        "Stop",
        json!({"last_assistant_message": "ready"}),
    ) {
        HookReply::Deliver(d) => {
            assert_eq!(
                d.text,
                format!(
                    "[denrei] what is this?\n\n[denrei] Attached images (view them before answering):\n- {}",
                    file.display()
                )
            );
            e.confirm_delivery(&d).unwrap();
        }
        _ => panic!("expected the prompt"),
    }
    // The launched session reads it without asking.
    let out = done(claude_hook(
        &mut e,
        UUID,
        "PreToolUse",
        json!({"tool_name": "Read", "tool_input": {"file_path": file.to_str().unwrap()}, "tool_use_id": "t9"}),
    ))
    .unwrap();
    assert_eq!(out["hookSpecificOutput"]["permissionDecision"], "allow");
    assert_eq!(e.attachments[&aid].rec.session_id.as_deref(), Some(LSID));
}

#[test]
fn revoking_a_device_cancels_its_starting_launches_and_leaves_its_sessions() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let d = crate::relay::tests::Device::new("phone");
    e.add_device(d.rec.clone()).unwrap();
    let start = |e: &mut Engine, path: &str| device_start(&lab, e, &d, path);
    // One bound and confirmed, one still starting, and one from another sender.
    let bound = start(&mut e, &lab.repo);
    assert_eq!(
        done(claude_hook(
            &mut e,
            UUID,
            "UserPromptSubmit",
            json!({"prompt": launch_prompt(&bound)})
        )),
        confirmed()
    );
    e.launch_started(&bound, Some("b3372839".into()), None);
    assert_eq!(e.launches[&bound].rec.state, LaunchState::Bound);
    let starting = start(&mut e, &lab.plain);
    e.launch_started(&starting, Some("abcd1234".into()), None);
    let others = launch_id(&lab.start(&mut e, Agent::Claude, &lab.plain, "go"));
    e.take_launch_actions();
    e.revoke_device("phone").unwrap();
    assert_eq!(e.launches[&starting].rec.state, LaunchState::Cancelled);
    assert_eq!(
        e.take_launch_actions(),
        vec![Action::Stop {
            id: starting.clone(),
            agent: Agent::Claude,
            short_id: Some("abcd1234".into())
        }]
    );
    assert_eq!(e.launches[&bound].rec.state, LaunchState::Bound);
    assert!(e.session(LSID).unwrap().rc);
    assert_eq!(e.launches[&others].rec.state, LaunchState::Starting);
    // Its launch prompt, queued in the bound session, went with the device's instructions.
    assert_eq!(e.session(LSID).unwrap().queue, 0);
}

/// A Claude launch from paired device `d`.
fn device_start(lab: &Lab, e: &mut Engine, d: &crate::relay::tests::Device, path: &str) -> String {
    let c = cmd(CommandOp::LaunchStart {
        agent: Agent::Claude,
        path: path.to_owned(),
        worktree: false,
        prompt: Some("go".into()),
        attachments: vec![],
        model: None,
        effort: None,
        mode: None,
        resume: None,
    });
    let reads = Engine::launch_reads_wanted(&c)
        .map(|(agent, path)| crate::launch::read(agent, path.as_deref(), &lab.locations()));
    e.set_launch_reads(reads);
    launch_id(&e.device_command(&d.rec.name, &d.rec.id, &c))
}

#[test]
fn a_revoked_devices_launch_bound_before_confirming_never_gets_its_prompt() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let d = crate::relay::tests::Device::new("phone");
    e.add_device(d.rec.clone()).unwrap();
    let id = device_start(&lab, &mut e, &d, &lab.repo);
    // Bound by its first prompt before `claude --bg` named the session: the prompt waits.
    assert_eq!(
        done(claude_hook(
            &mut e,
            UUID,
            "UserPromptSubmit",
            json!({"prompt": launch_prompt(&id)})
        )),
        confirmed()
    );
    assert_eq!(e.launches[&id].rec.state, LaunchState::Bound);
    let mut events = e.subscribe();
    e.revoke_device("phone").unwrap();
    assert!(drain(&mut events).iter().any(|b| matches!(
        b,
        EventBody::PromptState {
            command_id,
            state: PromptState::Discarded,
            ..
        } if *command_id == e.launches[&id].rec.command_id
    )));
    // Confirmed afterwards: the session is the user's, with nothing queued from the device.
    e.launch_started(&id, Some("b3372839".into()), None);
    assert_eq!(e.launches[&id].rec.state, LaunchState::Bound);
    assert_eq!(e.session(LSID).unwrap().queue, 0);
    assert!(e.session(LSID).unwrap().rc);
}

/// Ends launch `id` from a device.
fn end_launch(e: &mut Engine, id: &str) {
    let r = e.command(
        "phone",
        &cmd(CommandOp::SessionEnd {
            s: None,
            launch: Some(id.to_owned()),
        }),
    );
    assert!(r.ok, "{r:?}");
}

#[test]
fn the_session_of_an_ended_launch_closes_once_its_process_is_gone() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = bound_claude(&lab, &mut e, "");
    end_launch(&mut e, &id);
    e.take_launch_actions();
    // In the runner's place, before `claude stop`: a check begins.
    let (token, uuid) = e.launch_gone_check(&id).unwrap();
    assert_eq!(uuid, UUID);
    // `claude stop` ran (the session had been retired: no SessionEnd comes).
    e.launch_stopped(&id);
    assert!(e.launch_claude_gone(&id, &token));
    assert_eq!(e.session(LSID).unwrap().status, SessionStatus::Active);
    e.launch_claude_gone_settled(&id, &token);
    assert_eq!(e.session(LSID).unwrap().status, SessionStatus::Closed);
    // Once closed, nothing more.
    assert!(!e.launch_claude_gone(&id, &token));
    assert_eq!(e.launch_gone_check(&id), None);
}

#[test]
fn the_session_of_an_ended_launch_that_may_run_stays_open() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = bound_claude(&lab, &mut e, "");
    end_launch(&mut e, &id);
    e.take_launch_actions();
    // Any hook of the session during the stop or the grace ends the check, a subagent's
    // too: the session runs.
    let (token, _) = e.launch_gone_check(&id).unwrap();
    done(claude_hook(
        &mut e,
        UUID,
        "SubagentStart",
        json!({"agent_id": "a1", "agent_type": "Explore"}),
    ));
    e.launch_stopped(&id);
    assert!(!e.launch_claude_gone(&id, &token));
    e.launch_claude_gone_settled(&id, &token);
    assert_eq!(e.session(LSID).unwrap().status, SessionStatus::Active);
    // A hook after the stop too (continued at the Mac): no new check, and End asks for none.
    std::thread::sleep(std::time::Duration::from_millis(5));
    done(claude_hook(
        &mut e,
        UUID,
        "UserPromptSubmit",
        json!({"prompt": "hello", "prompt_id": "p9"}),
    ));
    assert_eq!(e.launch_gone_check(&id), None);
    end_launch(&mut e, &id);
    assert!(e.take_launch_actions().is_empty());
}

#[test]
fn a_later_check_of_an_ended_launch_replaces_an_earlier_one_once_it_finds_the_same() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = bound_claude(&lab, &mut e, "");
    end_launch(&mut e, &id);
    e.take_launch_actions();
    let (first, _) = e.launch_gone_check(&id).unwrap();
    e.launch_stopped(&id);
    assert!(e.launch_claude_gone(&id, &first));
    // Ended again: another check, which hasn't found anything yet (its `claude agents`
    // may time out): the first one's grace still closes the session.
    end_launch(&mut e, &id);
    assert!(matches!(
        &e.take_launch_actions()[..],
        [Action::ConfirmGone { .. }]
    ));
    let (second, _) = e.launch_gone_check(&id).unwrap();
    assert_ne!(first, second);
    assert!(e.launch_gone_check_stands(&id, &first));
    assert!(e.launch_gone_check_stands(&id, &second));
    // The second finds the process gone too: it takes over, and the first's timer does
    // nothing.
    assert!(e.launch_claude_gone(&id, &second));
    assert!(!e.launch_gone_check_stands(&id, &first));
    e.launch_claude_gone_settled(&id, &first);
    assert_eq!(e.session(LSID).unwrap().status, SessionStatus::Active);
    e.launch_claude_gone_settled(&id, &second);
    assert_eq!(e.session(LSID).unwrap().status, SessionStatus::Closed);
}

#[test]
fn a_later_check_that_finds_nothing_leaves_the_earlier_one() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = bound_claude(&lab, &mut e, "");
    end_launch(&mut e, &id);
    e.take_launch_actions();
    let (first, _) = e.launch_gone_check(&id).unwrap();
    e.launch_stopped(&id);
    assert!(e.launch_claude_gone(&id, &first));
    let (second, _) = e.launch_gone_check(&id).unwrap();
    // A check that only began isn't one that found the process gone.
    e.launch_claude_gone_settled(&id, &second);
    assert_eq!(e.session(LSID).unwrap().status, SessionStatus::Active);
    e.launch_claude_gone_settled(&id, &first);
    assert_eq!(e.session(LSID).unwrap().status, SessionStatus::Closed);
}

#[test]
fn the_session_of_an_ended_launch_turned_rc_on_stays_open() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let id = bound_claude(&lab, &mut e, "");
    end_launch(&mut e, &id);
    e.take_launch_actions();
    let (token, _) = e.launch_gone_check(&id).unwrap();
    e.launch_stopped(&id);
    assert!(e.launch_claude_gone(&id, &token));
    // Turned rc on during the grace (its hook ends the check too): it is the user's again.
    e.sessions.get_mut(LSID).unwrap().rec.rc = true;
    e.launch_claude_gone_settled(&id, &token);
    assert_eq!(e.session(LSID).unwrap().status, SessionStatus::Active);
}

#[test]
fn after_a_restart_the_open_session_of_an_ended_launch_is_checked() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let id = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let id = bound_claude(&lab, &mut e, "");
        end_launch(&mut e, &id);
        // The stop was taken as done, its outcome not known (an older daemon, or it failed).
        e.launch_stopped(&id);
        id
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    assert_eq!(
        e.take_launch_actions(),
        vec![Action::ConfirmGone {
            id: id.clone(),
            short_id: "b3372839".into(),
        }]
    );
    let (token, _) = e.launch_gone_check(&id).unwrap();
    assert!(e.launch_claude_gone(&id, &token));
    e.launch_claude_gone_settled(&id, &token);
    assert_eq!(e.session(LSID).unwrap().status, SessionStatus::Closed);
    // Ending it again asks for the same check (the session is closed now: nothing).
    end_launch(&mut e, &id);
    assert!(e.take_launch_actions().is_empty());
    // Closed: nothing to check at the next start.
    drop(e);
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    assert!(e.take_launch_actions().is_empty());
}
