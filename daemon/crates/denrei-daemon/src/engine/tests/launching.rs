//! Launches from devices: candidates, start, binding, End, limits and restart recovery. The
//! agents are not run: the tests read the actions the engine hands its drivers and report
//! back as the drivers would.

use super::*;
use crate::launch::Locations;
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
                    std::time::Instant::now() + Duration::from_secs(60),
                );
            if agent == Agent::Claude && (resume.is_some() || history.is_some()) {
                r.agents = Some(crate::launch::agents::Roster::new(agents, false));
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
                take_over: None,
                copy: false,
            }),
        )
    }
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

/// A Claude hook of session `uuid`: for a session the daemon runs, one its driver makes of
/// the process's output.
pub(super) fn claude_hook(e: &mut Engine, uuid: &str, event: &str, extra: Value) -> HookReply {
    let mut input =
        json!({"session_id": uuid, "cwd": "/tmp", "prompt_id": "b1", "permission_mode": "auto"});
    for (k, x) in extra.as_object().unwrap() {
        input[k] = x.clone();
    }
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
            take_over: None,
            copy: false,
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
            take_over: None,
            copy: false,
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
    assert_eq!(close(&mut e).code.as_deref(), Some("rc_on"));
    let end = cmd(CommandOp::SessionEnd {
        s: Some(CSID.into()),
        launch: None,
    });
    e.take_owned_actions();
    assert!(e.command("phone", &end).ok);
    // Bound until the driver has seen that nothing of it runs on Codex's app-server.
    assert_eq!(e.launches[&id].rec.state, LaunchState::Bound);
    assert_eq!(close(&mut e).code.as_deref(), Some("rc_on"));
    let run = e.launches[&id].run;
    let ending = crate::owned::OwnedAction::End {
        sid: CSID.into(),
        run,
    };
    assert_eq!(e.take_owned_actions(), [ending]);
    // Asked again meanwhile, it is still ending, and takes no instruction.
    assert!(e.command("phone", &end).ok);
    assert!(e.take_owned_actions().is_empty());
    let r = lab_send(&mut e, CSID, "more");
    assert_eq!(r.code.as_deref(), Some("busy"));
    e.codex_ended(CSID, run, false);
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

/// An End that comes as its driver gives up, which the driver never hears of, goes on in a run
/// of its own; that one failing, End can be asked again.
#[test]
fn an_end_the_driver_never_heard_of_goes_on() {
    let lab = Lab::new();
    let rollout = lab_rollout(&lab);
    let mut e = lab.engine(Config::default());
    let id = resident_codex(&lab, &mut e, &rollout);
    let end = |e: &mut Engine| {
        let c = cmd(CommandOp::SessionEnd {
            s: Some(CSID.into()),
            launch: None,
        });
        assert!(e.command("phone", &c).ok);
    };
    e.take_owned_actions();
    end(&mut e);
    let run = e.launches[&id].run;
    e.take_owned_actions();
    e.owned_exited(CSID, run, Some(Text::codex_connection_lost()));
    let spawn = opened(&mut e);
    assert!(spawn.ending && spawn.run > run && e.ending(CSID));
    e.codex_end_failed(CSID, spawn.run, Text::codex_no_answer(), false);
    e.owned_exited(CSID, spawn.run, None);
    assert!(!e.ending(CSID) && e.session(CSID).unwrap().rc);
    e.take_owned_actions();
    end(&mut e);
    assert!(opened(&mut e).ending);
}

/// A thread let go of by a daemon that didn't look at what it ran: End asks Codex first.
#[test]
fn end_of_a_thread_never_looked_at_asks_codex() {
    let lab = Lab::new();
    let rollout = lab_rollout(&lab);
    let mut e = lab.engine(Config::default());
    let id = resident_codex(&lab, &mut e, &rollout);
    let run = e.launches[&id].run;
    assert!(e.owned_idle(CSID, run));
    e.owned_exited(CSID, run, None);
    e.take_owned_actions();
    e.launches.get_mut(&id).unwrap().rec.codex_check = true;
    let c = cmd(CommandOp::SessionEnd {
        s: Some(CSID.into()),
        launch: None,
    });
    assert!(e.command("phone", &c).ok);
    let spawn = opened(&mut e);
    assert!(spawn.ending && e.session(CSID).unwrap().rc);
    e.codex_ended(CSID, spawn.run, false);
    let rec = &e.launches[&id].rec;
    assert!(rec.state == LaunchState::Ended && !rec.codex_check);
}

/// A Codex hook of thread `THREAD`, with the rollout `rollout` (a sandboxed one): for a
/// thread the daemon runs, one its driver makes of what Codex reports.
pub(super) fn codex_hook(e: &mut Engine, rollout: &str, event: &str, extra: Value) -> HookReply {
    let mut input = json!({"session_id": THREAD, "turn_id": "01a27876-ce8e-7e90-9f2d-c0beee775766",
        "transcript_path": rollout, "cwd": "/tmp", "hook_event_name": event, "permission_mode": "default"});
    for (k, x) in extra.as_object().unwrap() {
        input[k] = x.clone();
    }
    let owned = e.is_owned(CSID);
    if owned {
        let run = e.owned_launch(CSID).map(|l| l.run).unwrap_or_default();
        input["denrei_run"] = json!(run);
        if let Some(o) = input.as_object_mut() {
            o.remove("turn_id");
            o.remove("permission_mode");
        }
    }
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
        owned,
    })
}

/// Codex started thread `THREAD` for run `run` of new launch `id` in `cwd`, and it is open:
/// what it does first.
pub(super) fn codex_opened(
    e: &mut Engine,
    id: &str,
    run: u64,
    cwd: &str,
    rollout: &str,
) -> crate::engine::CodexStart {
    let sid = e.codex_bound(
        id,
        run,
        THREAD,
        cwd,
        crate::launch::DirId { dev: 1, ino: 2 },
        Some("a title".into()),
    );
    assert_eq!(sid.as_deref(), Some(CSID));
    e.codex_started(CSID, run, Some(rollout), false)
}

/// Starts a Codex launch in `lab.repo` with instruction `prompt` (none if empty), as its
/// driver would: Codex starts thread `THREAD`, which takes the instruction (its turn runs,
/// as Codex says it started) or waits. Returns the launch's id.
pub(super) fn codex_launch(lab: &Lab, e: &mut Engine, rollout: &str, prompt: &str) -> String {
    let id = launch_id(&lab.start(e, Agent::Codex, &lab.repo, prompt));
    let spawn = opened(e);
    assert_eq!(spawn.sid, format!("launch:{id}"));
    match codex_opened(e, &id, spawn.run, &lab.repo, rollout) {
        crate::engine::CodexStart::Wait(HookReply::Deliver(d)) => {
            assert!(e.confirm_delivery(&d).is_some());
            e.owned_written(CSID, &d.command_id);
        }
        crate::engine::CodexStart::Wait(HookReply::StopWait(_)) => assert!(prompt.is_empty()),
        _ => panic!("the thread neither waits nor takes its instruction"),
    }
    id
}

/// A Codex launch in `lab.repo` that waits for an instruction.
pub(super) fn resident_codex(lab: &Lab, e: &mut Engine, rollout: &str) -> String {
    codex_launch(lab, e, rollout, "")
}

pub(super) const THREAD: &str = "01a27876-ba84-7133-bdc9-e83b6569ac35";
pub(super) const CSID: &str = "codex:01a27876-ba84-7133-bdc9-e83b6569ac35";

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
        let run = opened(&mut e).run;
        e.codex_launch_failed(&id, run, Some(Text::command_not_found("codex")));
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
    let rollout = lab_rollout(&lab);
    let (starting, bound) = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        let starting = launch_id(&lab.start(&mut e, Agent::Codex, &lab.plain, "x"));
        e.take_owned_actions();
        let bound = resident_codex(&lab, &mut e, &rollout);
        e.take_owned_actions();
        e.codex_ran(CSID);
        (starting, bound)
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    // A thread Codex hadn't started is the launch's failure; one the daemon had open stays
    // bound, and is opened again at once, or Codex would unload it and end what it left
    // running.
    assert_eq!(e.launches[&starting].rec.state, LaunchState::Failed);
    assert_eq!(
        e.launches[&starting].rec.reason.as_ref().map(Text::english),
        Some("the denrei daemon restarted")
    );
    assert_eq!(e.launches[&bound].rec.state, LaunchState::Bound);
    let spawn = opened(&mut e);
    assert!(spawn.sid == CSID && spawn.known && !spawn.ending);
    assert!(e.take_launch_actions().is_empty());
    let s = e.session(CSID).unwrap();
    assert_eq!(
        s.launch.unwrap().attach_hint,
        Some(format!("codex resume {THREAD}"))
    );
    assert_eq!(e.welcome_launches().len(), 1);
}

/// After a restart, a new thread no turn is known to have run in is opened, so Codex says
/// whether one ran (at the Mac, while the daemon was down); it isn't ended on a guess.
#[test]
fn after_a_restart_a_thread_no_turn_is_known_to_have_run_in_is_opened() {
    let lab = Lab::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let rollout = lab_rollout(&lab);
    let bound = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_launch_locations(lab.locations());
        resident_codex(&lab, &mut e, &rollout)
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    assert_eq!(e.launches[&bound].rec.state, LaunchState::Bound);
    assert!(e.session(CSID).unwrap().rc);
    let opened = e.take_owned_actions();
    assert!(
        opened
            .iter()
            .any(|a| matches!(a, crate::owned::OwnedAction::Open(o) if o.sid == CSID)),
        "{opened:?}"
    );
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
        take_over: None,
        copy: false,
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
            take_over: None,
            copy: false,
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

/// A Codex launch cancelled before Codex has started its thread (as its driver connects,
/// or its device revoked): its driver is told to go by the launch's key, so it starts no
/// thread.
#[test]
fn a_codex_launch_cancelled_before_its_thread_lets_its_driver_go() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let closes = |e: &mut Engine, key: &str| {
        e.take_owned_actions()
            .iter()
            .filter(|a| matches!(a, crate::owned::OwnedAction::Close { sid, .. } if sid == key))
            .count()
    };
    let id = launch_id(&lab.start(&mut e, Agent::Codex, &lab.repo, "go"));
    opened(&mut e);
    let r = e.command(
        "phone",
        &cmd(CommandOp::SessionEnd {
            s: None,
            launch: Some(id.clone()),
        }),
    );
    assert!(r.ok, "{r:?}");
    assert_eq!(e.launches[&id].rec.state, LaunchState::Cancelled);
    assert_eq!(closes(&mut e, &format!("launch:{id}")), 1);
    // Revoked: the same.
    let id = launch_id(&lab.start(&mut e, Agent::Codex, &lab.repo, "go"));
    opened(&mut e);
    let owner = e.launches[&id].rec.device_id.clone();
    e.cancel_launches_of(&owner, Text::sender_revoked());
    assert_eq!(e.launches[&id].rec.state, LaunchState::Cancelled);
    assert_eq!(closes(&mut e, &format!("launch:{id}")), 1);
}
