//! Launches from devices (docs/spec/02-agent-adapters.md#launching-sessions-from-a-device):
//! `launch.candidates`, `launch.start` and `session.end`, binding a launch by the marker of
//! its first prompt, Codex wakes, and restart recovery. The agents' commands themselves run
//! in `launch::Runner`, which reports back through `Reporter`.

use std::sync::{Arc, Mutex};

use rca_proto::{LaunchInfo, LaunchRef, LaunchState};

use super::*;
use crate::launch::{self, Action, Marker};

pub(super) struct Launch {
    pub rec: LaunchRec,
    /// Codex: its `exec` still runs (`phase = exec`).
    pub exec_running: bool,
    /// Codex: the wake in flight.
    pub wake: Option<String>,
}

fn attach_hint(rec: &LaunchRec) -> Option<String> {
    let id = rec.session_id.as_deref()?.split_once(':')?.1;
    Some(match rec.agent {
        Agent::Claude => {
            let short = rec
                .short_id
                .clone()
                .unwrap_or_else(|| id.chars().take(8).collect());
            format!("claude attach {short}")
        }
        Agent::Codex => format!("codex resume {id}"),
    })
}

fn info(rec: &LaunchRec) -> LaunchInfo {
    LaunchInfo {
        launch: rec.id.clone(),
        agent: rec.agent,
        path: rec.path.clone(),
        worktree: rec.worktree,
        state: rec.state,
        device: rec.device_name.clone(),
        session: rec.session_id.clone(),
        reason: rec.reason.clone(),
        attach_hint: attach_hint(rec),
    }
}

fn err(id: &str, code: &str, msg: impl Into<String>) -> CommandResult {
    CommandResult::err(id, code, msg)
}

impl Engine {
    /// Hands the engine the runner's queue. Actions recovered at start go out now.
    pub fn set_launcher(&mut self, tx: mpsc::UnboundedSender<Action>) {
        self.launch_tx = Some(tx);
        self.send_launch_actions();
    }

    pub(super) fn send_launch_actions(&mut self) {
        let Some(tx) = &self.launch_tx else {
            return;
        };
        for a in self.launch_actions.drain(..) {
            let _ = tx.send(a);
        }
    }

    /// Actions not handed to a runner (tests).
    pub fn take_launch_actions(&mut self) -> Vec<Action> {
        std::mem::take(&mut self.launch_actions)
    }

    pub fn launch_locations(&self) -> launch::Locations {
        self.locations.clone()
    }

    pub fn set_launch_locations(&mut self, loc: launch::Locations) {
        self.locations = loc;
    }

    /// What `cmd` needs read off the lock: the agent, and the path `launch.start` names.
    pub fn launch_reads_wanted(cmd: &Command) -> Option<(Agent, Option<String>)> {
        match &cmd.op {
            CommandOp::LaunchCandidates { agent, .. } => Some((*agent, None)),
            CommandOp::LaunchStart { agent, path, .. } => Some((*agent, Some(path.clone()))),
            _ => None,
        }
    }

    /// Hands over what the next launch command read off the lock.
    pub fn set_launch_reads(&mut self, reads: Option<launch::Reads>) {
        self.launch_reads = reads;
    }

    fn act(&mut self, a: Action) {
        self.launch_actions.push(a);
    }

    /// Stores launch `id` and tells devices.
    fn launch_changed(&mut self, id: &str) {
        let Some(l) = self.launches.get_mut(id) else {
            return;
        };
        l.rec.updated_at = now_ms();
        let rec = l.rec.clone();
        self.ops.push(StoreOp::Launch(Box::new(rec.clone())));
        self.emit("", EventBody::LaunchUpdated(info(&rec)));
    }

    /// Launches that count toward `maxLaunched`.
    fn counting(&self) -> usize {
        self.launches
            .values()
            .filter(|l| match l.rec.state {
                LaunchState::Starting => true,
                LaunchState::Bound => l
                    .rec
                    .session_id
                    .as_deref()
                    .is_some_and(|sid| self.rc_is_on(sid)),
                _ => false,
            })
            .count()
    }

    pub(super) fn welcome_launches(&self) -> Vec<LaunchInfo> {
        let mut v: Vec<&Launch> = self
            .launches
            .values()
            .filter(|l| match l.rec.state {
                LaunchState::Starting => true,
                LaunchState::Bound => l.rec.session_id.as_deref().is_some_and(|sid| {
                    self.sessions
                        .get(sid)
                        .is_some_and(|s| s.rec.status == SessionStatus::Active)
                }),
                _ => false,
            })
            .collect();
        v.sort_by_key(|l| l.rec.created_at);
        v.into_iter()
            .map(|l| {
                let mut i = info(&l.rec);
                i.path = self.redactor.text(&i.path);
                i.reason = i.reason.map(|r| self.redactor.text(&r));
                i
            })
            .collect()
    }

    fn launch_of(&self, sid: &str) -> Option<&Launch> {
        let id = &self.sessions.get(sid)?.launch.as_ref()?.id;
        self.launches.get(id)
    }

    /// Codex: the session is a launch whose `exec` still runs.
    pub(super) fn exec_phase(&self, sid: &str) -> bool {
        self.launch_of(sid)
            .is_some_and(|l| l.rec.agent == Agent::Codex && l.exec_running)
    }

    /// docs/spec/03-session-lifecycle.md#daemon-restart, step 4.
    pub(super) fn recover_launches(&mut self) -> anyhow::Result<()> {
        let mut leftovers = Vec::new();
        for rec in self.store.load_launches()? {
            if rec.agent == Agent::Codex
                && (rec.state == LaunchState::Starting || rec.exec_pid.is_some())
            {
                leftovers.push(rec.id.clone());
            }
            let id = rec.id.clone();
            self.launches.insert(
                id,
                Launch {
                    rec,
                    exec_running: false,
                    wake: None,
                },
            );
        }
        let ids: Vec<String> = self.launches.keys().cloned().collect();
        for id in &ids {
            let l = self.launches.get_mut(id).expect("listed");
            if l.rec.exec_pid.take().is_some() {
                self.ops.push(StoreOp::Launch(Box::new(l.rec.clone())));
            }
            match l.rec.state {
                LaunchState::Starting => {
                    l.rec.state = LaunchState::Failed;
                    l.rec.reason = Some("the rca daemon restarted".into());
                    if l.rec.agent == Agent::Claude && l.rec.short_id.is_some() {
                        let a = Action::Stop {
                            id: id.clone(),
                            agent: Agent::Claude,
                            short_id: l.rec.short_id.clone(),
                        };
                        self.act(a);
                    }
                    self.launch_changed(id);
                }
                LaunchState::Bound => {
                    let rec = l.rec.clone();
                    if let Some(sid) = &rec.session_id
                        && let Some(s) = self.sessions.get_mut(sid)
                    {
                        s.launch = Some(LaunchRef {
                            id: rec.id.clone(),
                            attach_hint: attach_hint(&rec),
                        });
                    }
                }
                _ => {}
            }
        }
        if !leftovers.is_empty() {
            self.act(Action::KillLeftovers { ids: leftovers });
        }
        // Their Stop hooks stopped waiting with the daemon: a wake re-syncs them.
        let woken: Vec<String> = self
            .launches
            .values()
            .filter(|l| l.rec.state == LaunchState::Bound && l.rec.agent == Agent::Codex)
            .filter_map(|l| l.rec.session_id.clone())
            .collect();
        for sid in woken {
            self.maybe_wake(&sid, true);
        }
        Ok(())
    }

    pub(super) fn prune_launches(&mut self, before: i64) {
        match self.store.prune_launches(before) {
            Ok(_) => {
                let store_ids: HashSet<String> = match self.store.load_launches() {
                    Ok(v) => v.into_iter().map(|l| l.id).collect(),
                    Err(_) => return,
                };
                self.launches.retain(|id, _| store_ids.contains(id));
            }
            Err(e) => tracing::warn!(error = %e, "pruning launches failed"),
        }
    }

    // ------------------------------------------------------------ commands

    pub(super) fn launch_command(
        &mut self,
        device: &str,
        device_id: Option<&str>,
        cmd: &Command,
    ) -> CommandResult {
        let reads = self.launch_reads.take();
        let id = cmd.command_id.as_str();
        match &cmd.op {
            CommandOp::LaunchCandidates {
                agent,
                query,
                cursor,
            } => {
                let Some(all) = reads
                    .filter(|r| r.agent == *agent)
                    .and_then(|r| r.candidates)
                else {
                    return err(
                        id,
                        "unavailable",
                        "reading the agent's history took too long",
                    );
                };
                let Some((page, next)) = launch::page(&all, query.as_deref(), cursor.as_deref())
                else {
                    return err(id, "bad_request", "not a cursor this command returned");
                };
                let mut r = CommandResult::ok(id, None);
                let mut data = json!({"candidates": page});
                if let Some(next) = next {
                    data["cursor"] = json!(next);
                }
                r.data = Some(data);
                r
            }
            CommandOp::LaunchStart {
                agent,
                path,
                worktree,
                prompt,
                attachments,
            } => self.launch_start(
                device,
                device_id,
                cmd,
                reads,
                (*agent, path, *worktree, prompt.as_deref(), attachments),
            ),
            CommandOp::SessionEnd { s, launch } => {
                self.session_end(device, id, s.as_deref(), launch.as_deref())
            }
            _ => err(id, "bad_request", "not a launch command"),
        }
    }

    fn launch_start(
        &mut self,
        device: &str,
        device_id: Option<&str>,
        cmd: &Command,
        reads: Option<launch::Reads>,
        (agent, path, worktree, prompt, attachments): (
            Agent,
            &String,
            bool,
            Option<&str>,
            &Vec<String>,
        ),
    ) -> CommandResult {
        let id = cmd.command_id.as_str();
        let Some(reads) = reads.filter(|r| r.agent == agent) else {
            return err(
                id,
                "unavailable",
                "reading the agent's history took too long",
            );
        };
        let Some(candidate) = reads
            .candidates
            .as_ref()
            .and_then(|c| c.iter().find(|c| &c.path == path))
        else {
            return err(id, "not_found", "not a directory this agent was used in");
        };
        if worktree && !candidate.git {
            return err(id, "bad_request", "a worktree needs a Git directory");
        }
        if !attachments.is_empty() {
            return err(id, "unsupported", "attachments are not supported yet");
        }
        if now_ms().saturating_sub(cmd.sent_at) > self.cfg.stale_threshold.as_millis() as i64 {
            return err(id, "stale", "this command was sent too long ago");
        }
        if self.counting() >= self.cfg.max_launched {
            return err(
                id,
                "limit",
                format!(
                    "{} launched sessions are already running; end one first",
                    self.cfg.max_launched
                ),
            );
        }
        let cwd = match reads.resolved {
            Some(Ok(cwd)) => cwd,
            Some(Err(why)) => return err(id, "not_found", why),
            None => return err(id, "not_found", "the directory wasn't checked"),
        };
        let mut launch_id = launch::new_id();
        while self.launches.contains_key(&launch_id) {
            launch_id = launch::new_id();
        }
        let now = now_ms();
        let rec = LaunchRec {
            id: launch_id.clone(),
            device_id: device_id.map_or_else(|| format!("local:{device}"), str::to_owned),
            device_name: device.to_owned(),
            command_id: id.to_owned(),
            agent,
            path: path.clone(),
            cwd: cwd.clone(),
            worktree,
            prompt: prompt.unwrap_or("").to_owned(),
            sent_at: cmd.sent_at,
            state: LaunchState::Starting,
            reason: None,
            short_id: None,
            session_id: None,
            exec_pid: None,
            created_at: now,
            updated_at: now,
        };
        self.launches.insert(
            launch_id.clone(),
            Launch {
                rec,
                exec_running: false,
                wake: None,
            },
        );
        self.launch_changed(&launch_id);
        self.act(Action::Start {
            id: launch_id.clone(),
            agent,
            cwd,
            worktree,
            sandbox_flag: agent == Agent::Codex && !reads.sandbox_set,
        });
        tracing::info!(launch = %launch_id, agent = agent.as_str(), "launch started");
        let mut r = CommandResult::ok(id, Some("starting".to_owned()));
        r.data = Some(json!({"launch": launch_id}));
        r
    }

    fn session_end(
        &mut self,
        device: &str,
        id: &str,
        sid: Option<&str>,
        launch_id: Option<&str>,
    ) -> CommandResult {
        let launch_id = match (sid, launch_id) {
            (Some(sid), None) => {
                let Some(s) = self.sessions.get(sid) else {
                    return err(id, "no_session", "unknown session");
                };
                match &s.launch {
                    Some(l) => l.id.clone(),
                    None => {
                        return err(
                            id,
                            "not_launched",
                            "only sessions launched from a device can be ended",
                        );
                    }
                }
            }
            (None, Some(l)) => {
                if !self.launches.contains_key(l) {
                    return err(id, "no_session", "unknown launch");
                }
                l.to_owned()
            }
            _ => return err(id, "bad_request", "name a session (s) or a launch"),
        };
        let l = &self.launches[&launch_id];
        let (agent, state, short_id) = (l.rec.agent, l.rec.state, l.rec.short_id.clone());
        match state {
            LaunchState::Starting => {
                let l = self.launches.get_mut(&launch_id).expect("checked");
                l.rec.state = LaunchState::Cancelled;
                l.rec.reason = Some(format!("ended from {device}"));
                self.launch_changed(&launch_id);
                self.act(Action::Stop {
                    id: launch_id,
                    agent,
                    short_id,
                });
                CommandResult::ok(id, Some("cancelled".to_owned()))
            }
            LaunchState::Bound => {
                let sid = l.rec.session_id.clone().unwrap_or_default();
                if self.sessions.get(&sid).is_some_and(|s| s.turn_active()) {
                    let _ = self.stop_turn(device, &sid, id);
                }
                self.rc_off(&sid, Origin::Device, &format!("ended from {device}"));
                let l = self.launches.get_mut(&launch_id).expect("checked");
                l.rec.state = LaunchState::Ended;
                l.wake = None;
                self.launch_changed(&launch_id);
                self.act(Action::Stop {
                    id: launch_id,
                    agent,
                    short_id,
                });
                CommandResult::ok(id, Some("ended".to_owned()))
            }
            _ => CommandResult::ok(id, Some("already ended".to_owned())),
        }
    }

    // ------------------------------------------------------------ hooks

    /// A `UserPromptSubmit` with a marked prompt: binds a launch, starts a wake's turn, or
    /// is blocked so the model never sees it.
    pub(super) fn on_marked(
        &mut self,
        agent: Agent,
        sid: &str,
        input: &Value,
        marker: Option<Marker>,
    ) -> Option<Value> {
        let unexpected =
            || block("rca: this launch confirmation isn't expected (expired or already used).");
        match marker {
            Some(Marker::Launch(id)) => {
                let fits =
                    self.launches.get(&id).is_some_and(|l| {
                        l.rec.state == LaunchState::Starting && l.rec.agent == agent
                    }) && !self.sessions.contains_key(sid);
                if !fits {
                    tracing::info!(sid, launch = %id, "blocked an unexpected launch prompt");
                    return unexpected();
                }
                self.bind(agent, sid, input, &id)
            }
            Some(Marker::Wake(wake)) => {
                let launch_id = self
                    .launch_of(sid)
                    .filter(|l| l.wake.as_deref() == Some(wake.as_str()))
                    .map(|l| l.rec.id.clone());
                let Some(launch_id) = launch_id else {
                    tracing::info!(sid, "blocked an unexpected wake");
                    return unexpected();
                };
                if !self.rc_is_on(sid) || self.is_older_codex_turn(sid, input) {
                    return unexpected();
                }
                if let Some(l) = self.launches.get_mut(&launch_id) {
                    l.wake = None;
                }
                // A new turn from the device, like the bind turn: not mirrored, no tools.
                self.release_waiter(sid);
                self.report_unknown_delivery(sid);
                self.close_approvals(sid, ApprovalResolution::Pc);
                let s = self.sessions.get_mut(sid).expect("rc on");
                s.inflight.clear();
                s.on_turn = true;
                s.check_turn = true;
                s.rec.stop_requested = false;
                s.rec.synced = true;
                s.rec.turn_prompt_id = prompt_id(input);
                self.set_turn(sid, TurnState::Running, Some(Origin::Device));
                None
            }
            None => unexpected(),
        }
    }

    fn bind(&mut self, agent: Agent, sid: &str, input: &Value, id: &str) -> Option<Value> {
        let reading = self.hook_sandbox.clone();
        let refusal = if self.is_unsafe(input) {
            Some(
                match agent {
                    Agent::Claude => "the session bypasses permission prompts (bypassPermissions)",
                    Agent::Codex => "the session never asks for approval",
                }
                .to_owned(),
            )
        } else {
            match self.codex_verdict(
                agent,
                sid,
                s_str(input, "transcript_path"),
                reading.as_ref(),
            ) {
                Ok(()) => None,
                Err(Unsafe::Unsandboxed(why)) => Some(format!("the session {why}")),
                Err(Unsafe::Unverified) => Some("the session's sandbox can't be verified".into()),
            }
        };
        if let Some(why) = refusal {
            self.fail_launch(id, why.clone(), true);
            return block(format!("rca: launch refused: {why}."));
        }
        self.connect(
            agent,
            sid,
            input,
            reading,
            Origin::Device,
            Surface::Launched,
        );
        let l = self.launches.get_mut(id).expect("checked");
        l.rec.state = LaunchState::Bound;
        l.rec.session_id = Some(sid.to_owned());
        if agent == Agent::Claude && l.rec.short_id.is_none() {
            l.rec.short_id = sid
                .split_once(':')
                .map(|(_, uuid)| uuid.chars().take(8).collect());
        }
        let rec = l.rec.clone();
        let s = self.sessions.get_mut(sid).expect("connected");
        s.check_turn = true;
        s.launch = Some(LaunchRef {
            id: id.to_owned(),
            attach_hint: attach_hint(&rec),
        });
        self.dirty.insert(sid.to_owned());
        self.launch_changed(id);
        tracing::info!(sid, launch = %id, "launch bound");
        if !rec.prompt.trim().is_empty() {
            let p = PromptRec {
                command_id: rec.command_id.clone(),
                session_id: sid.to_owned(),
                device_id: rec.device_name.clone(),
                text: rec.prompt.clone(),
                attachments: Vec::new(),
                sent_at: rec.sent_at,
                received_at: now_ms(),
                state: PromptRowState::Queued,
            };
            let s = self.sessions.get_mut(sid).expect("connected");
            s.queue.push_back(p.clone());
            let position = s.queue.len();
            self.ops.push(StoreOp::Prompt(p));
            self.emit(
                sid,
                EventBody::PromptState {
                    command_id: rec.command_id.clone(),
                    state: PromptState::Queued,
                    reason: None,
                    position: Some(position),
                },
            );
        }
        None
    }

    /// Launch `id` failed; `stop` stops what was started.
    fn fail_launch(&mut self, id: &str, reason: String, stop: bool) {
        let Some(l) = self.launches.get_mut(id) else {
            return;
        };
        if l.rec.state != LaunchState::Starting {
            return;
        }
        l.rec.state = LaunchState::Failed;
        l.rec.reason = Some(reason.clone());
        let (agent, short_id) = (l.rec.agent, l.rec.short_id.clone());
        tracing::info!(launch = %id, reason, "launch failed");
        self.launch_changed(id);
        if stop {
            self.act(Action::Stop {
                id: id.to_owned(),
                agent,
                short_id,
            });
        }
    }

    /// Codex: wakes launched session `sid` when it has something queued (or `force`), no
    /// `Stop` hook waits, its `exec` has exited and no wake is in flight. Returns whether it
    /// sent one.
    pub(super) fn maybe_wake(&mut self, sid: &str, force: bool) -> bool {
        let Some(s) = self.sessions.get(sid) else {
            return false;
        };
        if !self.rc_is_on(sid)
            || s.waiter.is_some()
            || (!force && (s.queue.is_empty() || s.turn_active()))
        {
            return false;
        }
        let cwd = s.rec.cwd.clone();
        let Some(launch_id) = s.launch.as_ref().map(|l| l.id.clone()) else {
            return false;
        };
        let Some(l) = self.launches.get_mut(&launch_id) else {
            return false;
        };
        if l.rec.agent != Agent::Codex
            || l.rec.state != LaunchState::Bound
            || l.exec_running
            || l.wake.is_some()
        {
            return false;
        }
        let Some(thread) = sid.strip_prefix("codex:").map(str::to_owned) else {
            return false;
        };
        let wake = launch::new_id();
        l.wake = Some(wake.clone());
        tracing::info!(sid, "waking the Codex session");
        self.act(Action::Wake {
            id: launch_id,
            wake,
            thread,
            cwd,
        });
        true
    }

    fn wake_withdrawn(&mut self, id: &str, wake: &str, why: &str) {
        let Some(l) = self.launches.get_mut(id) else {
            return;
        };
        if l.wake.as_deref() != Some(wake) {
            return;
        }
        l.wake = None;
        let Some(sid) = l.rec.session_id.clone() else {
            return;
        };
        tracing::warn!(sid, why, "a wake was withdrawn");
        self.emit(
            &sid,
            EventBody::Notice {
                level: NoticeLevel::Warn,
                code: "launch.wake_failed".into(),
                text: format!(
                    "Codex didn't resume this session ({why}). Queued instructions stay \
                     queued; the next one tries again."
                ),
            },
        );
    }

    // ------------------------------------------------------------ runner reports

    pub fn launch_started(&mut self, id: &str, short_id: Option<String>, pid: Option<i64>) {
        let Some(l) = self.launches.get_mut(id) else {
            return;
        };
        if pid.is_some() {
            l.exec_running = true;
            l.rec.exec_pid = pid;
        }
        if l.rec.short_id.is_none() {
            l.rec.short_id = short_id;
        }
        let (state, agent, short) = (l.rec.state, l.rec.agent, l.rec.short_id.clone());
        let rec = l.rec.clone();
        self.ops.push(StoreOp::Launch(Box::new(rec)));
        // Ended or failed while the command ran: stop what it started.
        if matches!(
            state,
            LaunchState::Cancelled | LaunchState::Failed | LaunchState::Ended
        ) {
            self.act(Action::Stop {
                id: id.to_owned(),
                agent,
                short_id: short,
            });
        }
        self.commit();
    }

    pub fn launch_start_failed(&mut self, id: &str, reason: String) {
        let reason = self.redactor.text(&reason);
        self.fail_launch(id, reason, false);
        self.commit();
    }

    pub fn launch_exec_exited(&mut self, id: &str, reason: Option<String>) {
        let Some(l) = self.launches.get_mut(id) else {
            return;
        };
        l.exec_running = false;
        l.rec.exec_pid = None;
        let (state, sid) = (l.rec.state, l.rec.session_id.clone());
        let rec = l.rec.clone();
        self.ops.push(StoreOp::Launch(Box::new(rec)));
        match state {
            LaunchState::Starting => {
                let why = reason
                    .unwrap_or_else(|| "codex exec ended before the launch was confirmed".into());
                let why = self.redactor.text(&why);
                self.fail_launch(id, why, false);
            }
            LaunchState::Bound => {
                if let Some(sid) = sid {
                    self.maybe_wake(&sid, false);
                }
            }
            _ => {}
        }
        self.commit();
    }

    pub fn launch_bind_timeout(&mut self, id: &str) {
        self.fail_launch(id, "not confirmed in time".into(), true);
        self.commit();
    }

    pub fn launch_wake_failed(&mut self, id: &str, wake: &str, reason: String) {
        let reason = self.redactor.text(&reason);
        self.wake_withdrawn(id, wake, &reason);
        self.commit();
    }

    pub fn launch_wake_timeout(&mut self, id: &str, wake: &str) {
        self.wake_withdrawn(id, wake, "it didn't start a turn within 2 minutes");
        self.commit();
    }
}

/// Reports the runner's results to the engine.
pub struct Reporter(pub Arc<Mutex<Engine>>);

impl Reporter {
    fn with(&self, f: impl FnOnce(&mut Engine)) {
        let mut e = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !e.stopped {
            f(&mut e);
        }
    }
}

impl launch::Report for Reporter {
    fn started(&self, id: &str, short_id: Option<String>, pid: Option<i64>) {
        self.with(|e| e.launch_started(id, short_id, pid));
    }
    fn start_failed(&self, id: &str, reason: String) {
        self.with(|e| e.launch_start_failed(id, reason));
    }
    fn exec_exited(&self, id: &str, reason: Option<String>) {
        self.with(|e| e.launch_exec_exited(id, reason));
    }
    fn bind_timeout(&self, id: &str) {
        self.with(|e| e.launch_bind_timeout(id));
    }
    fn wake_failed(&self, id: &str, wake: &str, reason: String) {
        self.with(|e| e.launch_wake_failed(id, wake, reason));
    }
    fn wake_timeout(&self, id: &str, wake: &str) {
        self.with(|e| e.launch_wake_timeout(id, wake));
    }
}
