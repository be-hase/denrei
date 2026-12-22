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

/// A Claude hook of session `uuid`: for a session the daemon runs, one its driver makes of
/// the process's output.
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
        owned: e.is_owned(&format!("claude:{uuid}")),
    })
}

pub(super) const UUID: &str = "b3372839-fda9-47d8-b7f2-3e6aa5b5761c";
pub(super) const LSID: &str = "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c";

/// Starts a Claude launch in `lab.repo`, of conversation `UUID`; returns its id. The
/// daemon is to start its process (`opened`).
pub(super) fn start_claude(lab: &Lab, e: &mut Engine, prompt: &str) -> String {
    crate::engine::owned::NEXT_CONVERSATION.with(|n| *n.borrow_mut() = Some(UUID.into()));
    launch_id(&lab.start(e, Agent::Claude, &lab.repo, prompt))
}

/// The process the engine last had the driver start.
pub(super) fn opened(e: &mut Engine) -> crate::owned::Spawn {
    e.take_owned_actions()
        .into_iter()
        .filter_map(|a| match a {
            crate::owned::OwnedAction::Open(s) => Some(s),
            _ => None,
        })
        .next_back()
        .expect("a process to start")
}

/// The process of owned session `sid` started (as run `run`): what it does first.
pub(super) fn started(e: &mut Engine, sid: &str, run: u64) -> HookReply {
    e.owned_spawned(sid, run, Some(4242), Some("1700000000.000001".into()));
    e.owned_started(sid, run, Some(4242))
}

/// Starts a Claude launch and its process: its instruction, if any, is delivered (its turn
/// runs), else the process waits. Returns the launch's id.
pub(super) fn bound_claude(lab: &Lab, e: &mut Engine, prompt: &str) -> String {
    let id = start_claude(lab, e, prompt);
    let run = opened(e).run;
    if let HookReply::Deliver(d) = started(e, LSID, run) {
        assert!(e.confirm_delivery(&d).is_some());
        // Its turn begins (`system/init`).
        e.owned_init(LSID, run, None, Some("default"));
    }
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
    // One runs: the limit is reached.
    assert_eq!(
        code(lab.start(&mut e, Agent::Codex, &lab.plain, "x")),
        "limit"
    );
    assert!(e.take_launch_actions().is_empty());
    let spawn = opened(&mut e);
    assert!(spawn.worktree && !spawn.resume && spawn.cwd == lab.repo);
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
        owned: false,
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
    e.launch_started(&id, Some(fake_exec(4242)));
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
    e.launch_started(&id, Some(fake_exec(4242)));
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
        e.launch_start_failed(&id, Text::command_not_found("codex"));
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
    let (starting_codex, bound_codex) = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let b = launch_id(&lab.start(&mut e, Agent::Codex, &lab.plain, "x"));
        e.launch_started(&b, Some(fake_exec(1)));
        let c = launch_id(&lab.start(&mut e, Agent::Codex, &lab.repo, "x"));
        e.launch_started(&c, Some(fake_exec(2)));
        done(codex_hook(
            &mut e,
            &rollout,
            "UserPromptSubmit",
            json!({"prompt": launch_prompt(&c)}),
        ));
        (b, c)
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    let actions = e.take_launch_actions();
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
    assert_eq!(e.launches[&starting_codex].rec.state, LaunchState::Failed);
    assert_eq!(
        e.launches[&starting_codex]
            .rec
            .reason
            .as_ref()
            .map(Text::english),
        Some("the denrei daemon restarted")
    );
    let s = e.session(CSID).unwrap();
    assert_eq!(
        s.launch.unwrap().attach_hint,
        Some(format!("codex resume {THREAD}"))
    );
    assert_eq!(e.welcome_launches().len(), 1);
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
    assert_eq!(opened(&mut e).cwd, lab.repo);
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
    e.launch_started(&id, Some(fake_exec(4242)));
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
    e.launch_started(&id, Some(fake_exec(4242)));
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
    e.launch_started(&id, Some(fake_exec(4242)));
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
        e.launch_started(&id, Some(fake_exec(4242)));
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
    e.launch_started(&id, Some(fake_exec(4242)));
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
        e.launch_started(&id, Some(fake_exec(4242)));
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
        e.launch_started(&id, Some(fake_exec(4242)));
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
        e.launch_started(&id, Some(fake_exec(4242)));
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
fn a_cleanup_that_failed_is_tried_again_by_the_next_instruction() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let rollout = lab_rollout(&lab);
    let id = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let id = launch_id(&lab.start(&mut e, Agent::Codex, &lab.repo, ""));
        e.launch_started(&id, Some(fake_exec(4242)));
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
    let id = launch_id(&lab.start(&mut e, Agent::Codex, &lab.repo, "go"));
    e.take_launch_actions();
    e.launch_bind_timeout(&id);
    assert!(
        e.launch_actions
            .iter()
            .any(|a| matches!(a, Action::Forget { id: f } if *f == id))
    );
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
        e.launch_started(&id, Some(fake_exec(4242)));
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
