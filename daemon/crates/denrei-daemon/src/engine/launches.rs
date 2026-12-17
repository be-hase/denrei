//! Launches from devices (docs/spec/02-agent-adapters.md#launching-sessions-from-a-device):
//! `launch.candidates`, `launch.start` and `session.end`, binding a launch by the marker of
//! its first prompt, Codex wakes, and restart recovery. The agents' commands themselves run
//! in `launch::Runner`, which reports back through `Reporter`.

use std::sync::{Arc, Mutex};

use denrei_proto::{LaunchInfo, LaunchRef, LaunchState};

use super::*;
use crate::launch::{self, Action, Leftover, Marker};

pub(super) struct Launch {
    pub rec: LaunchRec,
    /// Codex: its `exec` runs, or is about to (`phase = exec`).
    pub exec_running: bool,
    /// Codex: the wake in flight.
    pub wake: Option<String>,
    /// The device's prompt was queued in the bound session. A Claude launch's is queued
    /// once `claude --bg`'s short id shows the bound session is the one it started.
    pub prompt_queued: bool,
    /// Its device was revoked before the prompt was queued: nothing is queued for it (in
    /// memory; a restart fails a launch still waiting to be confirmed).
    pub prompt_dropped: bool,
    /// The rc epoch the launch was bound in: its prompt is queued only in that one.
    pub bind_epoch: i64,
    /// Codex: the wake whose turn was let run, until a later hook shows the turn went on.
    pub woke: Option<Woke>,
    /// Codex: an `exec` of it may have outlived a restart, and only the restart's cleanup
    /// (or another like it) can end it.
    pub leftover: bool,
    /// An End is waiting on the stop: a failure to stop is shown.
    pub end_asked: bool,
    /// The repository's Git directory for its directory, read at `launch.start` (a Codex
    /// worktree launch binds in a worktree of it). Not kept across a restart, which fails
    /// launches still starting.
    pub git_dir: Option<std::path::PathBuf>,
    /// The last try to stop what it started failed: an End tries again.
    pub stop_failed: bool,
    /// Devices were told a stop failed (or may have been, before a restart): its success
    /// is told too (`launch.stopped`).
    pub failure_shown: bool,
}

/// A wake whose turn the daemon let run.
pub(super) struct Woke {
    pub(super) wake: String,
    pub(super) at: i64,
    pub(super) turn_gen: i64,
}

/// The output that lets a marked prompt run ([`LAUNCH_CONFIRMED`]).
fn confirm() -> Option<Value> {
    Some(json!({ LAUNCH_CONFIRMED: true }))
}

/// Whether Claude session `sid` is the one `claude --bg` named by `short` id.
fn claude_matches(sid: &str, short: &str) -> bool {
    sid.strip_prefix("claude:")
        .is_some_and(|uuid| uuid.starts_with(short))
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
        command_id: Some(rec.command_id.clone()),
    }
}

/// The `exec` of Codex launch `rec` as it was started, if all of it is known.
fn leftover_of(rec: &LaunchRec) -> Option<Leftover> {
    Some(Leftover {
        id: rec.id.clone(),
        secret: launch::Secret(rec.secret.clone()),
        exec: launch::ExecIdentity {
            pid: rec.exec_pid?,
            start: rec.exec_start.clone()?,
            exe: rec.exec_path.clone()?,
        },
    })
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
    /// The actions for the runner so far, without the timer cleanups (`Forget`).
    #[cfg(test)]
    pub fn take_launch_actions(&mut self) -> Vec<Action> {
        let mut all = std::mem::take(&mut self.launch_actions);
        all.retain(|a| !matches!(a, Action::Forget { .. }));
        all
    }

    pub fn launch_locations(&self) -> launch::Locations {
        self.locations.clone()
    }

    pub fn set_launch_locations(&mut self, loc: launch::Locations) {
        self.locations = loc;
    }

    /// `launch.candidates`: the query and cursor of the page it asks for.
    pub fn launch_page_wanted(cmd: &Command) -> Option<(Option<String>, Option<String>)> {
        match &cmd.op {
            CommandOp::LaunchCandidates { query, cursor, .. } => {
                Some((query.clone(), cursor.clone()))
            }
            _ => None,
        }
    }

    /// What `cmd` needs read off the lock: the agent, and the path `launch.start` names.
    pub fn launch_reads_wanted(cmd: &Command) -> Option<(Agent, Option<String>)> {
        match &cmd.op {
            CommandOp::LaunchCandidates { agent, .. } => Some((*agent, None)),
            CommandOp::LaunchStart { agent, path, .. } => Some((*agent, Some(path.clone()))),
            _ => None,
        }
    }

    /// Whether local clients (not paired devices) may use launch commands.
    pub fn local_launches_allowed(&self) -> bool {
        self.cfg.dev_local_clients
    }

    /// Hands over what the next launch command read off the lock.
    pub fn set_launch_reads(&mut self, reads: Option<launch::Reads>) {
        self.launch_reads = reads;
    }

    fn act(&mut self, a: Action) {
        self.launch_actions.push(a);
    }

    /// Stops what launch `id` started, and keeps that to do until the runner reports it
    /// done (a restart tries again).
    fn stop_launch(&mut self, id: &str) {
        let Some(l) = self.launches.get_mut(id) else {
            return;
        };
        // One from before a restart: only a cleanup like the restart's can end its `exec`.
        if l.leftover
            && let Some(left) = leftover_of(&l.rec)
        {
            l.rec.stop_pending = true;
            l.stop_failed = false;
            self.act(Action::KillLeftovers {
                launches: vec![left],
                then: Vec::new(),
            });
            return;
        }
        // A Codex launch's only process is its `exec`: once that is gone, nothing is left.
        if l.rec.agent == Agent::Codex && !l.exec_running {
            return;
        }
        l.rec.stop_pending = true;
        l.stop_failed = false;
        let (agent, short_id) = (l.rec.agent, l.rec.short_id.clone());
        self.act(Action::Stop {
            id: id.to_owned(),
            agent,
            short_id,
        });
    }

    /// Stores launch `id` and tells devices.
    fn launch_changed(&mut self, id: &str) {
        let Some(l) = self.launches.get_mut(id) else {
            return;
        };
        l.rec.updated_at = now_ms();
        // The instruction isn't kept once it can't be queued any more.
        if !matches!(l.rec.state, LaunchState::Starting | LaunchState::Bound) {
            l.rec.prompt.clear();
        }
        let rec = l.rec.clone();
        self.ops.push(StoreOp::Launch(Box::new(rec.clone())));
        self.emit("", EventBody::LaunchUpdated(info(&rec)));
        // Over: its timers (bind, wakes) end, unless a wake's turn not shown running is
        // still to be settled by its timer.
        let watched = self.launches.get(id).is_some_and(|l| l.woke.is_some());
        if !matches!(rec.state, LaunchState::Starting | LaunchState::Bound) && !watched {
            self.act(Action::Forget { id: id.to_owned() });
        }
    }

    /// Launches that count toward `maxLaunched`.
    fn counting(&self) -> usize {
        self.launches.values().filter(|l| self.counts(l)).count()
    }

    /// Whether launch `l` counts toward `maxLaunched`: starting, or bound with rc on.
    fn counts(&self, l: &Launch) -> bool {
        match l.rec.state {
            LaunchState::Starting => true,
            LaunchState::Bound => l
                .rec
                .session_id
                .as_deref()
                .is_some_and(|sid| self.rc_is_on(sid)),
            _ => false,
        }
    }

    /// The launches that count toward the limit, so at most `maxLaunched` (50).
    pub(super) fn welcome_launches(&self) -> Vec<LaunchInfo> {
        let mut v: Vec<&Launch> = self.launches.values().filter(|l| self.counts(l)).collect();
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
        for rec in self.store.load_launches()? {
            let id = rec.id.clone();
            let rec_stop_pending = rec.stop_pending;
            self.launches.insert(
                id,
                Launch {
                    rec,
                    exec_running: false,
                    wake: None,
                    prompt_queued: true,
                    prompt_dropped: false,
                    bind_epoch: 0,
                    woke: None,
                    leftover: false,
                    end_asked: false,
                    stop_failed: false,
                    failure_shown: rec_stop_pending,
                    git_dir: None,
                },
            );
        }
        let mut leftovers = Vec::new();
        let ids: Vec<String> = self.launches.keys().cloned().collect();
        for id in &ids {
            let l = self.launches.get_mut(id).expect("listed");
            let rec = l.rec.clone();
            // Codex: an `exec` that ran at the restart may have outlived the daemon. One
            // known to have exited is skipped, and so is one not known well enough to be
            // told from other processes (it bound before the runner stored it).
            if rec.agent == Agent::Codex
                && let Some(left) = leftover_of(&rec)
            {
                l.rec.stop_pending = true;
                l.leftover = true;
                leftovers.push(left);
            } else if rec.agent == Agent::Codex && rec.exec_pid.is_some() {
                tracing::warn!(launch = %id, "an exec from before the restart can't be checked; left alone");
                l.rec.exec_pid = None;
                l.rec.stop_pending = false;
            }
            let orphaned = rec.state == LaunchState::Bound
                && !rec
                    .session_id
                    .as_ref()
                    .is_some_and(|sid| self.sessions.contains_key(sid));
            match rec.state {
                // Its session was purged before the launch was ended (a crash between).
                LaunchState::Bound if orphaned => {
                    l.rec.state = LaunchState::Ended;
                    l.rec.reason = Some("its session was closed".into());
                    self.launch_changed(id);
                }
                LaunchState::Starting => {
                    l.rec.state = LaunchState::Failed;
                    l.rec.reason = Some("the denrei daemon restarted".into());
                    if rec.agent == Agent::Claude {
                        l.rec.stop_pending = rec.short_id.is_some();
                    }
                    self.launch_changed(id);
                }
                // Bound before `claude --bg` named its session: it can't be confirmed now.
                LaunchState::Bound if rec.agent == Agent::Claude && rec.short_id.is_none() => {
                    l.rec.state = LaunchState::Failed;
                    l.rec.reason = Some("the denrei daemon restarted".into());
                    self.launch_changed(id);
                    // Unless rc was turned on again at the PC since.
                    if let Some(sid) = &rec.session_id
                        && self
                            .sessions
                            .get(sid)
                            .is_some_and(|s| s.rec.rc_epoch_at <= rec.updated_at)
                    {
                        self.rc_off(sid, Origin::Pc, "the launch couldn't be confirmed");
                    }
                }
                LaunchState::Bound => {
                    if let Some(sid) = &rec.session_id
                        && let Some(s) = self.sessions.get_mut(sid)
                    {
                        s.launch = Some(LaunchRef {
                            id: rec.id.clone(),
                            attach_hint: attach_hint(&rec),
                        });
                        // A later rc on at the PC is a new epoch, which a leftover's end
                        // leaves alone.
                        l.bind_epoch = s.rec.rc_epoch;
                    }
                }
                // Ended, with what it started still to stop: an End of its session tries
                // again.
                _ if l.rec.stop_pending => {
                    if let Some(sid) = &rec.session_id
                        && let Some(s) = self.sessions.get_mut(sid)
                        && s.launch.is_none()
                    {
                        s.launch = Some(LaunchRef {
                            id: rec.id.clone(),
                            attach_hint: attach_hint(&rec),
                        });
                    }
                }
                _ => {}
            }
            let l = self.launches.get_mut(id).expect("listed");
            // Claude: nothing known to stop (ended before `--bg` answered).
            if l.rec.agent == Agent::Claude && l.rec.short_id.is_none() {
                l.rec.stop_pending = false;
            }
            let rec = l.rec.clone();
            if rec.agent == Agent::Claude && rec.stop_pending && rec.short_id.is_some() {
                self.act(Action::Stop {
                    id: id.clone(),
                    agent: Agent::Claude,
                    short_id: rec.short_id.clone(),
                });
            }
            self.ops.push(StoreOp::Launch(Box::new(rec)));
        }
        // Their Stop hooks stopped waiting with the daemon: a wake re-syncs them, once what
        // the launches left is gone (an old `exec` may still hold the thread).
        let woken: Vec<String> = self
            .launches
            .values()
            .filter(|l| l.rec.state == LaunchState::Bound && l.rec.agent == Agent::Codex)
            .filter_map(|l| l.rec.session_id.clone())
            .collect();
        let before = self.launch_actions.len();
        for sid in woken {
            self.maybe_wake(&sid, true);
        }
        let then: Vec<Action> = self.launch_actions.drain(before..).collect();
        // An `exec` that ran at the restart may still be there: until it's gone its hooks
        // are an exec's (its `Stop` returns at once, its `SessionEnd` keeps the session).
        for l in self.launches.values_mut() {
            if l.leftover {
                l.exec_running = true;
            }
        }
        if leftovers.is_empty() {
            self.launch_actions.extend(then);
        } else {
            self.act(Action::KillLeftovers {
                launches: leftovers,
                then,
            });
        }
        Ok(())
    }

    /// Session `sid` is purged: a launch bound to it ends, so it can't act on a session
    /// made again later with the same id.
    pub(super) fn launch_session_purged(&mut self, sid: &str) {
        let ids: Vec<String> = self
            .launches
            .values()
            .filter(|l| {
                l.rec.state == LaunchState::Bound && l.rec.session_id.as_deref() == Some(sid)
            })
            .map(|l| l.rec.id.clone())
            .collect();
        for id in ids {
            let l = self.launches.get_mut(&id).expect("listed");
            l.rec.state = LaunchState::Ended;
            l.rec.reason = Some("its session was closed".into());
            l.wake = None;
            self.launch_changed(&id);
        }
    }

    /// Session `sid` went rc off: a wake in flight no longer applies.
    pub(super) fn launch_rc_off(&mut self, sid: &str) {
        let Some(id) = self
            .sessions
            .get(sid)
            .and_then(|s| s.launch.as_ref())
            .map(|l| l.id.clone())
        else {
            return;
        };
        // A wake's turn not yet shown running stays under its timeout (`woke`).
        if let Some(l) = self.launches.get_mut(&id) {
            l.wake = None;
        }
    }

    /// A hook of session `sid` shows its turn went on: a wake's turn ran.
    pub(super) fn wake_progressed(&mut self, sid: &str) {
        let Some(id) = self
            .sessions
            .get(sid)
            .and_then(|s| s.launch.as_ref())
            .map(|l| l.id.clone())
        else {
            return;
        };
        if let Some(l) = self.launches.get_mut(&id) {
            l.woke = None;
        }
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
                let Some(reads) = reads.filter(|r| r.agent == *agent && r.candidates.is_some())
                else {
                    return err(
                        id,
                        "unavailable",
                        "reading the agent's history took too long",
                    );
                };
                // Made off the lock as a rule.
                let reads = match reads.page {
                    Some(_) => reads,
                    None => reads.paged(query.as_deref(), cursor.as_deref()),
                };
                let Some((page, next)) = reads.page.flatten() else {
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
        // The same command again, after its stored result expired: the same answer.
        if let Some(l) = self.launches.values().find(|l| l.rec.command_id == id) {
            let mut r = CommandResult::ok(id, Some("starting".to_owned()));
            r.data = Some(json!({"launch": l.rec.id}));
            return r;
        }
        let Some(reads) = reads.filter(|r| r.agent == agent) else {
            return err(
                id,
                "unavailable",
                "reading the agent's history took too long",
            );
        };
        // Candidates are real paths: the one named is checked where it leads.
        let resolved = reads.resolved.clone();
        let Some(candidate) = resolved
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .and_then(|real| {
                reads
                    .candidates
                    .as_ref()
                    .and_then(|c| c.iter().find(|c| &c.path == real))
            })
        else {
            return err(id, "not_found", "not a directory this agent was used in");
        };
        if worktree && !candidate.git {
            return err(id, "bad_request", "a worktree needs a Git directory");
        }
        let owner = Self::owner_of(device, device_id);
        if let Err(r) = self.check_attachments(id, &owner, attachments, None) {
            return r;
        }
        if self.sent_too_long_ago(cmd.sent_at) {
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
        let cwd = candidate.path.clone();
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
            exec_start: None,
            exec_path: None,
            stop_pending: false,
            secret: launch::new_secret(),
            attachments: attachments.to_vec(),
            created_at: now,
            updated_at: now,
        };
        self.launches.insert(
            launch_id.clone(),
            Launch {
                rec,
                // Codex: in the exec phase from the start, so a `Stop` that comes before
                // the runner reports the `exec` returns at once too.
                exec_running: agent == Agent::Codex,
                wake: None,
                prompt_queued: false,
                prompt_dropped: false,
                bind_epoch: 0,
                woke: None,
                leftover: false,
                end_asked: false,
                stop_failed: false,
                failure_shown: false,
                git_dir: reads.git_dir.clone(),
            },
        );
        self.bind_attachments(attachments, None, Some(&launch_id));
        self.launch_changed(&launch_id);
        let secret = launch::Secret(self.launches[&launch_id].rec.secret.clone());
        self.act(Action::Start {
            id: launch_id.clone(),
            secret,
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
        let state = self.launches[&launch_id].rec.state;
        if matches!(state, LaunchState::Starting | LaunchState::Bound) {
            self.launches
                .get_mut(&launch_id)
                .expect("checked")
                .end_asked = true;
        }
        match state {
            LaunchState::Starting => {
                let l = self.launches.get_mut(&launch_id).expect("checked");
                l.rec.state = LaunchState::Cancelled;
                l.rec.reason = Some(format!("ended from {device}"));
                self.stop_launch(&launch_id);
                self.launch_changed(&launch_id);
                CommandResult::ok(id, Some("cancelled".to_owned()))
            }
            LaunchState::Bound => {
                let sid = self.launches[&launch_id]
                    .rec
                    .session_id
                    .clone()
                    .unwrap_or_default();
                let its_own = self.sessions.get(&sid).is_some_and(|s| {
                    s.launch.as_ref().map(|l| l.id.as_str()) == Some(launch_id.as_str())
                });
                if !its_own {
                    // Its session is gone (or is another one now): only the launch ends.
                    let l = self.launches.get_mut(&launch_id).expect("checked");
                    l.rec.state = LaunchState::Ended;
                    l.wake = None;
                    self.stop_launch(&launch_id);
                    self.launch_changed(&launch_id);
                    return CommandResult::ok(id, Some("ended".to_owned()));
                }
                // Not yet confirmed as the session it started (also once rc was turned on
                // again at the PC): the launch is cancelled, and the session, maybe another
                // one, only leaves it (rc off only in the epoch the launch bound it in).
                let unconfirmed = {
                    let l = &self.launches[&launch_id].rec;
                    l.agent == Agent::Claude && l.short_id.is_none()
                };
                if unconfirmed {
                    self.unbind(&launch_id, &format!("the launch was ended from {device}"));
                    let l = self.launches.get_mut(&launch_id).expect("checked");
                    l.rec.state = LaunchState::Cancelled;
                    l.rec.reason = Some(format!("ended from {device}"));
                    self.stop_launch(&launch_id);
                    self.launch_changed(&launch_id);
                    return CommandResult::ok(id, Some("cancelled".to_owned()));
                }
                if self.sessions.get(&sid).is_some_and(|s| s.turn_active()) {
                    let _ = self.stop_turn(device, &sid, id);
                }
                self.rc_off(&sid, Origin::Device, &format!("ended from {device}"));
                let l = self.launches.get_mut(&launch_id).expect("checked");
                l.rec.state = LaunchState::Ended;
                l.wake = None;
                self.stop_launch(&launch_id);
                self.launch_changed(&launch_id);
                CommandResult::ok(id, Some("ended".to_owned()))
            }
            // What it started isn't stopped yet (an earlier try failed): try again.
            _ if self.launches[&launch_id].rec.stop_pending
                && self.launches[&launch_id].stop_failed =>
            {
                self.launches
                    .get_mut(&launch_id)
                    .expect("checked")
                    .end_asked = true;
                self.stop_launch(&launch_id);
                CommandResult::ok(id, Some("stopping".to_owned()))
            }
            _ => CommandResult::ok(id, Some("already ended".to_owned())),
        }
    }

    // ------------------------------------------------------------ hooks

    /// Whether a session in `cwd` (a hook's) runs where launch `id` started: its directory,
    /// or for a worktree launch a worktree of it (Claude Code's under
    /// `<dir>/.claude/worktrees/`, Codex's of the same repository). What the file system
    /// says is read off the lock (`set_hook_bind_dir`), or here when it wasn't.
    fn in_launch_dir(&mut self, id: &str, cwd: Option<&str>) -> bool {
        let Some(cwd) = cwd else {
            return false;
        };
        let read = self
            .hook_bind_dir
            .take()
            .filter(|b| b.given == cwd)
            .unwrap_or_else(|| launch::bind_dir(cwd));
        let Some(l) = self.launches.get(id) else {
            return false;
        };
        let Some(real) = read.real else {
            return false;
        };
        let dir = std::path::Path::new(&l.rec.cwd);
        if real == dir {
            return true;
        }
        if !l.rec.worktree {
            return false;
        }
        match l.rec.agent {
            Agent::Claude => real
                .strip_prefix(dir.join(".claude/worktrees"))
                .is_ok_and(|rest| rest.components().next().is_some()),
            Agent::Codex => read.git.is_some() && read.git == l.git_dir,
        }
    }

    /// A hook whose prompt may bind a launch: the `cwd` to read off the lock for it.
    pub fn bind_read_wanted(event: &str, input: &Value) -> Option<String> {
        if event != "UserPromptSubmit" {
            return None;
        }
        let prompt = s_str(input, "prompt")?;
        matches!(launch::marker(prompt), Some(Some(Marker::Launch(_))))
            .then(|| s_str(input, "cwd").map(str::to_owned))
            .flatten()
    }

    /// Hands over what `bind_read_wanted` asked to read, for the next hook.
    pub fn set_hook_bind_dir(&mut self, read: Option<launch::BindDir>) {
        self.hook_bind_dir = read;
    }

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
            || block("denrei: this launch confirmation isn't expected (expired or already used).");
        match marker {
            Some(Marker::Launch(secret)) => {
                // Every launch's secret is compared, each in full.
                let mut found = None;
                for (lid, l) in &self.launches {
                    if !l.rec.secret.is_empty() && launch::same_secret(&l.rec.secret, &secret) {
                        found = Some(lid.clone());
                    }
                }
                let Some(id) = found else {
                    tracing::info!(sid, "blocked a launch prompt of no launch");
                    return unexpected();
                };
                // Claude: once `claude --bg` named its session, only that one.
                let fits = self.launches.get(&id).is_some_and(|l| {
                    l.rec.state == LaunchState::Starting
                        && l.rec.agent == agent
                        && (agent != Agent::Claude
                            || l.rec
                                .short_id
                                .as_deref()
                                .is_none_or(|s| claude_matches(sid, s)))
                }) && !self.sessions.contains_key(sid);
                if !fits {
                    tracing::info!(sid, launch = %id, "blocked an unexpected launch prompt");
                    return unexpected();
                }
                // The session runs where the launch was started (or in a worktree of it).
                if !self.in_launch_dir(&id, s_str(input, "cwd")) {
                    tracing::warn!(sid, launch = %id, "blocked a launch prompt from another directory");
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
                let turn_gen = self.sessions.get(sid).map_or(0, |s| s.rec.turn_gen);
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
                s.rec.check_turn = true;
                s.rec.stop_requested = false;
                s.rec.synced = true;
                s.rec.turn_prompt_id = prompt_id(input);
                self.set_turn(sid, TurnState::Running, Some(Origin::Device));
                // Until a later hook shows it ran, the wake's timeout still covers its turn
                // (the hook client may not have got this answer, and blocked the prompt).
                let turn_gen = self.sessions.get(sid).map_or(turn_gen, |s| s.rec.turn_gen);
                if let Some(l) = self.launches.get_mut(&launch_id) {
                    l.woke = Some(Woke {
                        wake,
                        at: now_ms(),
                        turn_gen,
                    });
                }
                confirm()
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
            return block(format!("denrei: launch refused: {why}."));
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
        let rec = l.rec.clone();
        let s = self.sessions.get_mut(sid).expect("connected");
        let epoch = s.rec.rc_epoch;
        s.rec.check_turn = true;
        // Claude: until `claude --bg` names this session, devices can't send to it.
        s.provisional = agent == Agent::Claude && rec.short_id.is_none();
        s.launch = Some(LaunchRef {
            id: id.to_owned(),
            attach_hint: attach_hint(&rec),
        });
        self.dirty.insert(sid.to_owned());
        self.launches.get_mut(id).expect("checked").bind_epoch = epoch;
        self.launch_changed(id);
        tracing::info!(sid, launch = %id, "launch bound");
        // Claude: the prompt waits until `claude --bg` names this session.
        if agent == Agent::Codex || rec.short_id.is_some() {
            self.queue_launch_prompt(id);
        }
        confirm()
    }

    /// Bound launch `id` turned out not to be its session's: the session leaves the launch,
    /// and goes rc off if it is still in the epoch the launch bound it in.
    fn unbind(&mut self, id: &str, why: &str) {
        let Some(l) = self.launches.get(id) else {
            return;
        };
        let (sid, epoch) = (l.rec.session_id.clone().unwrap_or_default(), l.bind_epoch);
        let Some(s) = self.sessions.get_mut(&sid) else {
            return;
        };
        if s.launch.as_ref().map(|l| l.id.as_str()) != Some(id) {
            return;
        }
        s.launch = None;
        s.provisional = false;
        let same_epoch = s.rec.rc_epoch == epoch;
        self.dirty.insert(sid.clone());
        if same_epoch {
            self.rc_off(&sid, Origin::Pc, why);
        }
    }

    /// Queues the device's prompt of bound launch `id` in its session, once.
    fn queue_launch_prompt(&mut self, id: &str) {
        let Some(l) = self.launches.get_mut(id) else {
            return;
        };
        if l.prompt_queued || l.rec.state != LaunchState::Bound {
            return;
        }
        l.prompt_queued = true;
        let rec = l.rec.clone();
        // Queued (or dropped below): the launch keeps no copy.
        l.rec.prompt.clear();
        self.ops.push(StoreOp::Launch(Box::new(l.rec.clone())));
        let Some(sid) = rec.session_id.as_deref() else {
            return;
        };
        if self.launches[id].prompt_dropped {
            return;
        }
        // Its images now belong to the session too (its `Read` of them is allowed), and go
        // with it, also when the prompt is dropped.
        self.bind_attachments(&rec.attachments, Some(sid), None);
        let bind_epoch = self.launches[id].bind_epoch;
        if !self.rc_is_on(sid) || self.sessions[sid].rec.rc_epoch != bind_epoch {
            return;
        }
        if !rec.prompt.trim().is_empty() || !rec.attachments.is_empty() {
            let p = PromptRec {
                command_id: rec.command_id.clone(),
                session_id: sid.to_owned(),
                device_id: rec.device_name.clone(),
                text: rec.prompt.clone(),
                attachments: rec.attachments.clone(),
                sent_at: rec.sent_at,
                received_at: now_ms(),
                state: PromptRowState::Queued,
                owner: rec.device_id.clone(),
            };
            let s = self.sessions.get_mut(sid).expect("rc on");
            s.queue.push_back(p.clone());
            let position = s.queue.len();
            if let Some(w) = &s.waiter {
                let _ = w.tx.send(WaitSignal::Wake);
            }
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
    }

    /// Takes back what `owner`'s launches haven't done yet: its device was revoked
    /// (docs/spec/06-security.md#revocation). Those still starting are cancelled; a bound
    /// one whose first prompt isn't queued yet (a Claude launch not yet confirmed) loses
    /// that prompt. Bound ones are otherwise left to their sessions.
    pub(super) fn cancel_launches_of(&mut self, owner: &str, reason: &str) {
        let ids: Vec<String> = self
            .launches
            .iter()
            .filter(|(_, l)| l.rec.device_id == owner)
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            let l = self.launches.get_mut(&id).expect("listed");
            match l.rec.state {
                LaunchState::Starting => {
                    l.end_asked = true;
                    l.rec.state = LaunchState::Cancelled;
                    l.rec.reason = Some(reason.to_owned());
                    self.stop_launch(&id);
                    self.launch_changed(&id);
                }
                LaunchState::Bound if !l.prompt_queued && !l.prompt_dropped => {
                    // Nothing is queued once it confirms, and its images aren't handed on.
                    l.prompt_dropped = true;
                    let had = !l.rec.prompt.trim().is_empty() || !l.rec.attachments.is_empty();
                    l.rec.prompt.clear();
                    let (command_id, sid) = (l.rec.command_id.clone(), l.rec.session_id.clone());
                    self.ops.push(StoreOp::Launch(Box::new(l.rec.clone())));
                    if let Some(sid) = sid.filter(|sid| had && self.sessions.contains_key(sid)) {
                        self.emit(
                            &sid,
                            EventBody::PromptState {
                                command_id,
                                state: PromptState::Discarded,
                                reason: Some(reason.to_owned()),
                                position: None,
                            },
                        );
                    }
                }
                _ => {}
            }
        }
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
        if l.rec.agent == Agent::Codex && !stop {
            l.exec_running = false;
        }
        tracing::info!(launch = %id, reason, "launch failed");
        if stop {
            self.stop_launch(id);
        }
        self.launch_changed(id);
    }

    /// Codex: wakes launched session `sid` when it has something queued (or `force`), no
    /// `Stop` hook waits, its `exec` has exited and no wake is in flight. Returns whether it
    /// sent one.
    /// The cleanup after a restart couldn't end session `sid`'s `exec`: tries it again
    /// (whatever the turn's state: the `exec` ending may be what ends it). The wake follows
    /// once the `exec` is gone (`launch_stopped`).
    pub(super) fn retry_cleanup(&mut self, sid: &str) -> bool {
        if let Some(l) = self.launch_of(sid)
            && l.leftover
            && l.stop_failed
            && l.rec.state == LaunchState::Bound
        {
            let id = l.rec.id.clone();
            self.stop_launch(&id);
            return true;
        }
        false
    }

    pub(super) fn maybe_wake(&mut self, sid: &str, force: bool) -> bool {
        if self.retry_cleanup(sid) {
            return false;
        }
        let Some(s) = self.sessions.get(sid) else {
            return false;
        };
        if !self.rc_is_on(sid)
            || s.waiter.is_some()
            || s.rec.turn == TurnState::Stopping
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
                launch: Some(id.to_owned()),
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

    pub fn launch_started(
        &mut self,
        id: &str,
        short_id: Option<String>,
        exec: Option<launch::ExecIdentity>,
    ) {
        let Some(l) = self.launches.get_mut(id) else {
            return;
        };
        if let Some(x) = exec {
            l.rec.exec_pid = Some(x.pid);
            l.rec.exec_start = Some(x.start);
            l.rec.exec_path = Some(x.exe);
        }
        let known = l.rec.short_id.clone();
        if known.is_none() {
            l.rec.short_id = short_id.clone();
        }
        let (state, agent) = (l.rec.state, l.rec.agent);
        let rec = l.rec.clone();
        self.ops.push(StoreOp::Launch(Box::new(rec.clone())));
        match state {
            // Ended or failed while the command ran: stop what it started.
            LaunchState::Cancelled | LaunchState::Failed | LaunchState::Ended => {
                self.stop_launch(id);
            }
            // Claude, bound before `claude --bg` answered: is it the session it started?
            LaunchState::Bound if agent == Agent::Claude && known.is_none() => {
                let sid = rec.session_id.clone().unwrap_or_default();
                match &short_id {
                    Some(short) if claude_matches(&sid, short) => {
                        if let Some(s) = self.sessions.get_mut(&sid) {
                            s.provisional = false;
                        }
                        self.queue_launch_prompt(id);
                    }
                    _ => {
                        tracing::warn!(launch = %id, sid, "a launch was bound to another session");
                        self.unbind(id, "not the session the launch started");
                        let l = self.launches.get_mut(id).expect("checked");
                        l.rec.state = LaunchState::Failed;
                        l.rec.reason = Some("bound to a session it didn't start".into());
                        self.stop_launch(id);
                        self.launch_changed(id);
                    }
                }
            }
            _ => {}
        }
        self.commit();
    }

    /// The agent's command failed. `short_id`: `claude --bg` named the session it started
    /// before it failed, so that session is stopped.
    pub fn launch_start_failed(&mut self, id: &str, reason: String, short_id: Option<String>) {
        let reason = self.redactor.text(&reason);
        if let Some(l) = self.launches.get_mut(id)
            && l.rec.short_id.is_none()
        {
            l.rec.short_id = short_id.clone();
        }
        // Bound, but `claude --bg` failed: its session can't be confirmed.
        if let Some(l) = self.launches.get(id)
            && l.rec.state == LaunchState::Bound
            && !l.prompt_queued
        {
            self.unbind(id, "the launch couldn't be confirmed");
            let l = self.launches.get_mut(id).expect("checked");
            l.rec.state = LaunchState::Failed;
            l.rec.reason = Some(reason);
            self.launch_changed(id);
        } else {
            self.fail_launch(id, reason, false);
        }
        if short_id.is_some() {
            self.stop_launch(id);
            // Its short id and the stop to do, kept for a restart.
            if let Some(l) = self.launches.get(id) {
                self.ops.push(StoreOp::Launch(Box::new(l.rec.clone())));
            }
        } else if let Some(l) = self.launches.get_mut(id)
            && l.rec.stop_pending
        {
            // Nothing was started, so nothing is left to stop.
            l.rec.stop_pending = false;
            self.ops.push(StoreOp::Launch(Box::new(l.rec.clone())));
        }
        self.commit();
    }

    /// Codex: the running `exec` of launch `id` is now `exec` (it replaced itself).
    pub fn launch_exec_settled(&mut self, id: &str, exec: launch::ExecIdentity) {
        let Some(l) = self.launches.get_mut(id) else {
            return;
        };
        if l.rec.exec_pid != Some(exec.pid) {
            return;
        }
        l.rec.exec_start = Some(exec.start);
        l.rec.exec_path = Some(exec.exe);
        self.ops.push(StoreOp::Launch(Box::new(l.rec.clone())));
        self.commit();
    }

    pub fn launch_exec_exited(&mut self, id: &str, reason: Option<String>) {
        let Some(l) = self.launches.get_mut(id) else {
            return;
        };
        l.exec_running = false;
        l.rec.exec_pid = None;
        l.rec.exec_start = None;
        l.rec.exec_path = None;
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
            _ => {
                let Some(sid) = sid else {
                    self.commit();
                    return;
                };
                if self.exec_turn_over(id, &sid) {
                    self.maybe_wake(&sid, false);
                }
            }
        }
        self.commit();
    }

    /// The `exec` of launch `id` is gone: the turn it ran in session `sid`, if still that
    /// one, is over (it exited before its `Stop`, or an End stopped it). Returns whether the
    /// session is still the launch's.
    fn exec_turn_over(&mut self, id: &str, sid: &str) -> bool {
        let Some(l) = self.launches.get(id) else {
            return false;
        };
        let (agent, epoch) = (l.rec.agent, l.bind_epoch);
        let Some(s) = self.sessions.get_mut(sid) else {
            return false;
        };
        if agent != Agent::Codex || s.launch.as_ref().map(|l| l.id.as_str()) != Some(id) {
            return false;
        }
        // A newer rc on at the PC owns the turn now.
        if s.rec.rc && s.rec.rc_epoch != epoch {
            return true;
        }
        self.settle_exec_turn(sid);
        true
    }

    /// Session `sid`'s turn ran in an `exec` that is gone: it is over.
    fn settle_exec_turn(&mut self, sid: &str) {
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        if (s.turn_active() || s.rec.turn == TurnState::Stopping) && s.waiter.is_none() {
            s.rec.stop_requested = false;
            s.on_turn = false;
            s.rec.check_turn = false;
            s.inflight.clear();
            self.dirty.insert(sid.to_owned());
            self.close_approvals(sid, ApprovalResolution::Expired);
            self.set_turn(sid, TurnState::Idle, None);
        }
    }

    /// What launch `id` started was stopped.
    pub fn launch_stopped(&mut self, id: &str) {
        let Some(l) = self.launches.get_mut(id) else {
            return;
        };
        if !l.rec.stop_pending && l.rec.exec_pid.is_none() && !l.leftover {
            return;
        }
        l.exec_running = false;
        l.end_asked = false;
        l.stop_failed = false;
        let told = std::mem::take(&mut l.failure_shown);
        let leftover = std::mem::take(&mut l.leftover);
        let (state, sid, ran) = (
            l.rec.state,
            l.rec.session_id.clone(),
            l.rec.exec_pid.is_some(),
        );
        if l.rec.agent == Agent::Codex
            && let Some(sid) = sid
        {
            match state {
                LaunchState::Starting => {}
                // The cleanup after a restart is done: a turn its `exec` still ran is over,
                // and the session is woken if it is still to be re-synced or has
                // instructions queued (its `Stop` hooks returned at once until now).
                LaunchState::Bound => {
                    let its_own = if ran {
                        self.exec_turn_over(id, &sid)
                    } else {
                        self.sessions
                            .get(&sid)
                            .is_some_and(|s| s.launch.as_ref().map(|l| l.id.as_str()) == Some(id))
                    };
                    if its_own && leftover {
                        let force = self.sessions.get(&sid).is_some_and(|s| !s.rec.synced);
                        self.maybe_wake(&sid, force);
                    }
                }
                // An `exec` that ran at a restart is gone: the turn an End stopped is over.
                // (Without an `exec`, a resident turn's stop is confirmed by Codex.)
                _ => {
                    if ran && self.sessions.get(&sid).is_some_and(|s| !s.rec.rc) {
                        self.settle_exec_turn(&sid);
                    }
                }
            }
        }
        let Some(l) = self.launches.get_mut(id) else {
            return;
        };
        l.rec.stop_pending = false;
        l.rec.exec_pid = None;
        l.rec.exec_start = None;
        l.rec.exec_path = None;
        let rec = l.rec.clone();
        self.ops.push(StoreOp::Launch(Box::new(rec.clone())));
        if told {
            let what = match rec.agent {
                Agent::Claude => "the Claude session",
                Agent::Codex => "the codex exec",
            };
            self.emit(
                &rec.session_id.unwrap_or_default(),
                EventBody::Notice {
                    launch: Some(id.to_owned()),
                    level: NoticeLevel::Info,
                    code: "launch.stopped".into(),
                    text: format!("denrei stopped {what} this launch started."),
                },
            );
        }
        self.commit();
    }

    /// What launch `id` started couldn't be stopped: it stays to do (an End or a restart
    /// tries again), and is shown when an End waits on it or an `exec` was known to run.
    pub fn launch_stop_failed(&mut self, id: &str, reason: String) {
        let Some(l) = self.launches.get_mut(id) else {
            return;
        };
        if !l.rec.stop_pending {
            return;
        }
        l.stop_failed = true;
        let shown = std::mem::take(&mut l.end_asked) || l.rec.exec_pid.is_some();
        let reason = self.redactor.text(&reason);
        tracing::warn!(launch = %id, reason, "a launch's agent couldn't be stopped");
        if shown {
            l.failure_shown = true;
            let what = match l.rec.agent {
                Agent::Claude => "the Claude session",
                Agent::Codex => "the codex exec",
            };
            let sid = l.rec.session_id.clone().unwrap_or_default();
            self.emit(
                &sid,
                EventBody::Notice {
                    launch: Some(id.to_owned()),
                    level: NoticeLevel::Warn,
                    code: "launch.stop_failed".into(),
                    text: format!(
                        "denrei couldn't stop {what} this launch started ({reason}). End tries \
                         again; it can also be ended at the PC."
                    ),
                },
            );
        }
        self.commit();
    }

    /// Whether launch `id` is still to be started.
    pub fn launch_wanted(&self, id: &str) -> bool {
        self.launches
            .get(id)
            .is_some_and(|l| l.rec.state == LaunchState::Starting)
    }

    /// Whether wake `wake` of launch `id` is still in flight.
    pub fn launch_wake_wanted(&self, id: &str, wake: &str) -> bool {
        self.launches
            .get(id)
            .is_some_and(|l| l.wake.as_deref() == Some(wake))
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

    /// The timeout of wake `wake`: it is withdrawn if no turn started, and so is a turn it
    /// started that no later hook showed running. Returns when to check again, while such
    /// a turn is younger than the timeout.
    pub fn launch_wake_timeout(&mut self, id: &str, wake: &str) -> Option<std::time::Duration> {
        let l = self.launches.get_mut(id)?;
        if let Some(w) = l.woke.as_ref().filter(|w| w.wake == wake) {
            let age = now_ms().saturating_sub(w.at).max(0) as u64;
            let limit = launch::WAKE_TIMEOUT.as_millis() as u64;
            if age < limit {
                return Some(std::time::Duration::from_millis(limit - age));
            }
            let turn_gen = w.turn_gen;
            l.woke = None;
            let sid = l.rec.session_id.clone()?;
            if self
                .sessions
                .get(&sid)
                .is_some_and(|s| s.rec.turn_gen == turn_gen)
            {
                // Its turn never showed running: over, so the next instruction wakes again.
                // Should it run after all, it is still a check turn: no tools.
                self.settle_exec_turn(&sid);
                if let Some(s) = self.sessions.get_mut(&sid) {
                    s.rec.check_turn = true;
                }
                tracing::warn!(sid, "a wake's turn didn't run");
                self.emit(
                    &sid,
                    EventBody::Notice {
                        launch: Some(id.to_owned()),
                        level: NoticeLevel::Warn,
                        code: "launch.wake_failed".into(),
                        text: "Codex didn't resume this session (its turn didn't run). Queued \
                               instructions stay queued; the next one tries again."
                            .into(),
                    },
                );
            }
            self.commit();
            return None;
        }
        self.wake_withdrawn(id, wake, "it didn't start a turn within 2 minutes");
        self.commit();
        None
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
    fn wanted(&self, id: &str) -> bool {
        let e = self.0.lock().unwrap_or_else(|e| e.into_inner());
        !e.stopped && e.launch_wanted(id)
    }
    fn wake_wanted(&self, id: &str, wake: &str) -> bool {
        let e = self.0.lock().unwrap_or_else(|e| e.into_inner());
        !e.stopped && e.launch_wake_wanted(id, wake)
    }
    fn stopped(&self, id: &str) {
        self.with(|e| e.launch_stopped(id));
    }
    fn started(&self, id: &str, short_id: Option<String>, exec: Option<launch::ExecIdentity>) {
        self.with(|e| e.launch_started(id, short_id, exec));
    }
    fn exec_settled(&self, id: &str, exec: launch::ExecIdentity) {
        self.with(|e| e.launch_exec_settled(id, exec));
    }
    fn start_failed(&self, id: &str, reason: String, short_id: Option<String>) {
        self.with(|e| e.launch_start_failed(id, reason, short_id));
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
    fn wake_timeout(&self, id: &str, wake: &str) -> Option<std::time::Duration> {
        let mut e = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if e.stopped {
            return None;
        }
        e.launch_wake_timeout(id, wake)
    }
    fn stop_failed(&self, id: &str, reason: String) {
        self.with(|e| e.launch_stop_failed(id, reason));
    }
}
