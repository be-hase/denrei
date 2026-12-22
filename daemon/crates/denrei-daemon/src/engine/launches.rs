//! Launches from devices (docs/spec/02-agent-adapters.md#launching-sessions-from-a-device):
//! `launch.candidates`, `launch.start` and `session.end`, binding a launch by the marker of
//! its first prompt, Codex and Claude Code wakes, and restart recovery. The agents' commands
//! themselves run in `launch::Runner`, which reports back through `Reporter`.

use std::sync::{Arc, Mutex};

use denrei_proto::Text;
use denrei_proto::{LaunchInfo, LaunchRef, LaunchSettings, LaunchState};

use super::*;
use crate::launch::{self, Action, Leftover, Marker, agents::Activity, settings};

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
    /// Claude Code: the restart with new settings under way (in memory; `rec.restarting`
    /// tells a restart of the daemon that one was).
    pub restart: Option<Restart>,
    /// Codex: the wake that switches the thread to `rec.settings`, until its `exec` exits.
    pub settings_wake: Option<String>,
    /// Codex: `/compact` under way, by its token (`rec.restarting`, with the reason
    /// `compact`, tells devices and a restart of the daemon). No wake is sent meanwhile.
    pub codex_compact: Option<String>,
    /// Codex: the turn (`turn_gen`) the settings wake started, once its marker came.
    pub settings_turn: Option<i64>,
    /// Codex: `rec.mode_unknown` from before the settings wake's mode was sent, put back
    /// if Codex didn't take it.
    pub mode_unknown_was: Option<bool>,
    /// Claude Code: a restart withdrawn (rc off) before its `claude --bg --resume` was
    /// known to have run: what it resumes is stopped once it reports. `rec.stop_pending`
    /// keeps that across a restart of the daemon; `withdrawn_stop` says only this set it.
    pub withdrawn: Option<String>,
    pub withdrawn_stop: bool,
    /// Claude Code: bound back after a restart. Until its check turn ends, a `SessionEnd`
    /// is taken as the stopped process's, which can come late.
    pub rebound: bool,
    /// Claude Code: bound back, until a later hook shows its check turn ran (the hook client
    /// may not have got the daemon's answer, and blocked the prompt): by the restart's
    /// token, with when and the turn it started. Its timer settles a turn that never ran.
    pub rebound_watch: Option<Woke>,
    /// Claude Code: a wake from before a restart of the daemon had let `claude stop` run
    /// (`rec.waking`). Until the session re-syncs, the old process's `SessionEnd` doesn't
    /// close it, and the resumed process's marked prompt (with the stored secret) binds it
    /// back. A wake tried again meanwhile keeps both.
    pub wake_left: bool,
    /// Claude Code: a wake bound the session back, and no `Stop` hook has shown yet that it
    /// waits (an instruction it waited for).
    pub wake_unproven: bool,
    /// Claude Code: after a wake, its check turn never showed running, or a `Stop` hook's
    /// process went away before its wait ended, with nothing delivered: another wake would
    /// restart the session in vain. Until a `Stop` hook waits for an instruction and gets
    /// it (in memory).
    pub wake_fruitless: bool,
    /// Claude Code: the latest check of whether this ended launch's process is gone, by its
    /// token, until it has its evidence (in memory).
    pub gone_check: Option<String>,
    /// Claude Code: the check that found the process gone, by its token: the session, still
    /// open, is closed after a grace period unless a hook of it comes first. A later check
    /// replaces it only once that one has evidence of its own (in memory).
    pub gone_proven: Option<String>,
    /// Claude Code: the runner's tasks for it that may still run `claude stop` with its
    /// short id (a stop, a restart or wake, a check of an ended launch), counted as they are
    /// handed to the runner and until each reports it is over (in memory).
    pub claude_runs: u32,
}

/// A Claude Code session restarting: with new settings, with its own to wake it, or with its
/// own to compact it.
pub(super) struct Restart {
    /// Names this restart in the runner's reports.
    pub(super) token: String,
    /// What it restarts with: the launch's settings once it is bound back.
    pub(super) settings: LaunchSettings,
    /// `claude --bg --resume` resumed the session.
    pub(super) resumed: bool,
    /// A wake (docs/spec/02-agent-adapters.md#waking-a-claude-session): the settings
    /// stay, and devices aren't shown it as restarting. Until its stop is let run, a hook
    /// of the session or a stop of its turn withdraws it, and a restart of the daemon
    /// forgets it.
    pub(super) wake: bool,
    /// The engine let `claude stop` run (`restart_may_stop`).
    pub(super) stopping: bool,
    /// A `claude stop` of this restart runs, or ran and stopped the process: the session's
    /// end is that stop's. A stop that failed, to be tried again, clears it.
    pub(super) own_stop: bool,
    /// A `SessionEnd` came while `own_stop` held, and was taken for that stop's. If the
    /// restart then fails without having stopped the process, it was the session's real
    /// end, and is handled as one.
    pub(super) end_held: bool,
    /// The session's turn generation when it began: a turn since stops it.
    pub(super) turn_gen: i64,
    /// `/compact` (`session.command`), with its instructions: between the stop and the
    /// resume, `claude -p --resume <id> "/compact …"` compacts the conversation.
    pub(super) compact: Option<String>,
    /// The `-p` step of `/compact` runs: the restart's timer waits for it.
    pub(super) compacting: bool,
    /// When the `-p` step of `/compact` ended: the restart's 2 minutes start then.
    pub(super) compacted_at: Option<i64>,
}

/// How often the restart's timer looks again while `/compact`'s `-p` step runs.
const COMPACT_RECHECK: std::time::Duration = std::time::Duration::from_secs(30);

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
        reason: rec.reason.as_ref().map(|r| r.english().to_owned()),
        detail: rec.reason.as_ref().and_then(|r| r.detail().cloned()),
        attach_hint: attach_hint(rec),
        command_id: Some(rec.command_id.clone()),
        settings: rec.settings.clone(),
    }
}

/// What a launched session's summary says of its launch.
fn launch_ref(rec: &LaunchRec) -> LaunchRef {
    LaunchRef {
        id: rec.id.clone(),
        attach_hint: attach_hint(rec),
        settings: rec.settings.clone(),
        restarting: rec.restarting,
        restart_reason: rec.restart_reason.clone().filter(|_| rec.restarting),
    }
}

/// A launch as it is first known: started now, or loaded after a restart.
fn new_launch(
    rec: LaunchRec,
    exec_running: bool,
    prompt_queued: bool,
    failure_shown: bool,
) -> Launch {
    Launch {
        rec,
        exec_running,
        wake: None,
        prompt_queued,
        prompt_dropped: false,
        bind_epoch: 0,
        woke: None,
        leftover: false,
        end_asked: false,
        stop_failed: false,
        failure_shown,
        git_dir: None,
        restart: None,
        settings_wake: None,
        mode_unknown_was: None,
        codex_compact: None,
        settings_turn: None,
        withdrawn: None,
        withdrawn_stop: false,
        rebound: false,
        rebound_watch: None,
        wake_left: false,
        wake_unproven: false,
        wake_fruitless: false,
        gone_check: None,
        gone_proven: None,
        claude_runs: 0,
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

fn err(id: &str, code: &str, msg: Text) -> CommandResult {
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
            CommandOp::LaunchStart { agent, path, .. }
            | CommandOp::LaunchHistory { agent, path, .. } => Some((*agent, Some(path.clone()))),
            _ => None,
        }
    }

    /// What `cmd` needs read off the lock besides: the conversation `launch.start` resumes,
    /// and the cursor of the `launch.history` page it asks for.
    pub fn launch_history_wanted(cmd: &Command) -> (Option<String>, Option<Option<String>>) {
        match &cmd.op {
            CommandOp::LaunchStart { resume, .. } => (resume.clone(), None),
            CommandOp::LaunchHistory { cursor, .. } => (None, Some(cursor.clone())),
            _ => (None, None),
        }
    }

    /// The agents' commands, for reads off the lock.
    pub fn launch_bins(&self) -> Option<launch::Bins> {
        self.launch_bins.clone()
    }

    pub fn set_launch_bins(&mut self, bins: launch::Bins) {
        self.launch_bins = Some(bins);
    }

    /// Codex's model catalog, which `launch.models` reads again off the lock.
    pub fn codex_models(&self) -> Arc<launch::models::Catalog> {
        self.codex_models.clone()
    }

    pub fn set_codex_models(&mut self, catalog: Arc<launch::models::Catalog>) {
        self.codex_models = catalog;
    }

    /// Claude Code's models: the config's (`[launch] claude_models`), if it has them; else
    /// none, and `claude_catalog` is read (denrei's own list stands in when it can't be).
    pub fn claude_models(&self) -> Option<Vec<denrei_proto::AgentModel>> {
        self.cfg
            .claude_models_set
            .then(|| self.cfg.claude_models.clone())
    }

    /// Claude Code's model catalog, which `launch.models` reads off the lock.
    pub fn claude_catalog(&self) -> Arc<launch::models::Catalog> {
        self.claude_catalog.clone()
    }

    pub fn set_claude_catalog(&mut self, catalog: Arc<launch::models::Catalog>) {
        self.claude_catalog = catalog;
    }

    /// The agents' slash commands, which `commands.list` reads off the lock.
    pub fn command_lists(&self) -> Arc<launch::slash::Lists> {
        self.command_lists.clone()
    }

    pub fn set_command_lists(&mut self, lists: Arc<launch::slash::Lists>) {
        self.command_lists = lists;
    }

    /// The effort levels the catalog has for `model` of `agent` (Codex only), besides the
    /// fixed list.
    fn catalog_efforts(&self, agent: Agent, model: Option<&str>) -> Vec<String> {
        match agent {
            Agent::Claude => Vec::new(),
            Agent::Codex => self.codex_models.efforts(model),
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

    pub(super) fn act(&mut self, a: Action) {
        // What may run `claude stop` with a launch's short id holds its conversation until
        // the runner says it is over (`launch_claude_run_done`).
        let runs = match &a {
            Action::Stop {
                id,
                agent: Agent::Claude,
                short_id: Some(_),
            }
            | Action::ConfirmGone { id, .. }
            | Action::Restart { id, .. } => Some(id.clone()),
            _ => None,
        };
        if let Some(l) = runs.and_then(|id| self.launches.get_mut(&id)) {
            l.claude_runs += 1;
        }
        self.launch_actions.push(a);
    }

    /// A runner task of launch `id` that `act` counted in `claude_runs` is over.
    pub fn launch_claude_run_done(&mut self, id: &str) {
        if let Some(l) = self.launches.get_mut(id) {
            l.claude_runs = l.claude_runs.saturating_sub(1);
        }
    }

    /// Stops what launch `id` started, and keeps that to do until the runner reports it
    /// done (a restart tries again).
    fn stop_launch(&mut self, id: &str) {
        let Some(l) = self.launches.get_mut(id) else {
            return;
        };
        // A stop asked for now: it is no longer the withdrawn restart's alone.
        l.withdrawn_stop = false;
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
        let r = launch_ref(&rec);
        self.ops.push(StoreOp::Launch(Box::new(rec.clone())));
        // Its session's summary says what it runs with.
        if let Some(sid) = rec.session_id.as_deref()
            && let Some(s) = self.sessions.get_mut(sid)
            && s.launch.as_ref().is_some_and(|r| r.id == rec.id)
            && s.launch.as_ref() != Some(&r)
        {
            s.launch = Some(r);
            self.dirty.insert(sid.to_owned());
        }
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

    /// The session's launch is starting or bound: ending it is `session.end`'s.
    pub(super) fn launch_running(&self, sid: &str) -> bool {
        self.launch_of(sid)
            .is_some_and(|l| matches!(l.rec.state, LaunchState::Starting | LaunchState::Bound))
    }

    /// The session's launch has its process still to stop (End's stop not yet reported).
    pub(super) fn launch_stop_pending(&self, sid: &str) -> bool {
        self.launch_of(sid).is_some_and(|l| l.rec.stop_pending)
    }

    /// Session `sid` was closed from a device: a wake of its launch whose turn was still to
    /// show running is over, and its timeout touches nothing.
    pub(super) fn launch_session_closed(&mut self, sid: &str) {
        let Some(id) = self.launch_of(sid).map(|l| l.rec.id.clone()) else {
            return;
        };
        if let Some(l) = self.launches.get_mut(&id) {
            l.woke = None;
        }
    }

    /// Session `sid` ended (its `SessionEnd`, or as one would close it): a launch still bound
    /// to it is over, since its process ended with it. Nothing is stopped; a stop under way
    /// stays to do. A Claude stop that failed (and isn't being tried again) has nothing
    /// left to stop: the process it was for has ended, so it no longer keeps the session
    /// busy. A resume of the conversation starts a launch of its own.
    pub(super) fn launch_session_ended(&mut self, sid: &str) {
        let Some(id) = self.launch_of(sid).map(|l| l.rec.id.clone()) else {
            return;
        };
        let Some(l) = self.launches.get_mut(&id) else {
            return;
        };
        let cleared = l.rec.agent == Agent::Claude
            && l.rec.stop_pending
            && l.stop_failed
            && l.claude_runs == 0
            && l.restart.is_none();
        if cleared {
            l.rec.stop_pending = false;
            l.stop_failed = false;
        }
        if l.rec.state != LaunchState::Bound {
            if cleared {
                self.launch_changed(&id);
            }
            return;
        }
        l.rec.state = LaunchState::Ended;
        l.rec.reason = Some(Text::session_closed());
        l.wake = None;
        l.woke = None;
        self.launch_changed(&id);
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
            self.launches
                .insert(id, new_launch(rec, false, true, rec_stop_pending));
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
            } else if rec.agent == Agent::Codex {
                // Nothing of it is known to run: no `exec` was known to start (one cancelled
                // while its start was checked, say), or the one known can't be checked.
                if rec.exec_pid.is_some() {
                    tracing::warn!(launch = %id, "an exec from before the restart can't be checked; left alone");
                }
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
                    l.rec.reason = Some(Text::session_closed());
                    self.launch_changed(id);
                }
                LaunchState::Starting => {
                    l.rec.state = LaunchState::Failed;
                    l.rec.reason = Some(Text::daemon_restarted());
                    if rec.agent == Agent::Claude {
                        l.rec.stop_pending = rec.short_id.is_some();
                    }
                    self.launch_changed(id);
                }
                // Bound before `claude --bg` named its session: it can't be confirmed now.
                LaunchState::Bound if rec.agent == Agent::Claude && rec.short_id.is_none() => {
                    l.rec.state = LaunchState::Failed;
                    l.rec.reason = Some(Text::daemon_restarted());
                    self.launch_changed(id);
                    // Unless rc was turned on again at the PC since.
                    if let Some(sid) = &rec.session_id
                        && self
                            .sessions
                            .get(sid)
                            .is_some_and(|s| s.rec.rc_epoch_at <= rec.updated_at)
                    {
                        self.rc_off(sid, Origin::Pc, Text::launch_unconfirmed());
                    }
                }
                LaunchState::Bound => {
                    // A restart (new settings, `/compact`) can't be finished across this one.
                    // Once its stop was let run, what it resumed (if anything) is stopped,
                    // and the session goes rc off; before that, the session runs as it did.
                    let restarted = rec.restarting && rec.restart_stopping;
                    let not_stopped = rec.restarting && !rec.restart_stopping;
                    let compacting = rec.restart_reason.as_deref() == Some("compact");
                    l.rec.restarting = false;
                    l.rec.restart_reason = None;
                    l.rec.restart_stopping = false;
                    if restarted {
                        l.rec.stop_pending = rec.short_id.is_some();
                    }
                    // A wake that had stopped (or was stopping) the process: the session
                    // stays connected, and what it resumed may still bind back.
                    let live = rec.session_id.as_ref().is_some_and(|sid| {
                        self.sessions
                            .get(sid)
                            .is_some_and(|s| s.rec.status == SessionStatus::Active && s.rec.rc)
                    });
                    l.wake_left = rec.waking && !restarted && live && rec.agent == Agent::Claude;
                    l.rec.waking = l.wake_left;
                    let r = launch_ref(&l.rec);
                    if let Some(sid) = &rec.session_id
                        && let Some(s) = self.sessions.get_mut(sid)
                    {
                        s.launch = Some(r);
                        // A later rc on at the PC is a new epoch, which a leftover's end
                        // leaves alone.
                        l.bind_epoch = s.rec.rc_epoch;
                    }
                    if restarted && let Some(sid) = &rec.session_id {
                        self.restart_stopped_notice(
                            id,
                            sid,
                            &Text::daemon_restarted(),
                            false,
                            compacting,
                        );
                        let why = if compacting {
                            Text::resume_failed()
                        } else {
                            Text::restart_failed()
                        };
                        self.rc_off(sid, Origin::Pc, why);
                    }
                    if not_stopped && let Some(sid) = &rec.session_id {
                        let why = Text::daemon_restarted();
                        let (code, text) = if compacting {
                            ("command.failed", Text::command_failed("compact", &why))
                        } else {
                            ("launch.settings_failed", Text::claude_settings_kept(&why))
                        };
                        self.emit(
                            sid,
                            EventBody::notice(NoticeLevel::Warn, code, text, Some(id.clone())),
                        );
                    }
                }
                // Ended, with what it started still to stop: an End of its session tries
                // again.
                _ if l.rec.stop_pending => {
                    if let Some(sid) = &rec.session_id
                        && let Some(s) = self.sessions.get_mut(sid)
                        && s.launch.is_none()
                    {
                        s.launch = Some(launch_ref(&rec));
                    }
                }
                _ => {}
            }
            // Claude: the session of a launch that ended is still open, with no hook since:
            // its process may be gone with no `SessionEnd` (Claude Code retired it). It is
            // checked, and closed if nothing of it runs.
            self.confirm_gone(id);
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
            l.rec.reason = Some(Text::session_closed());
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
        // A wake's turn not yet shown running stays under its timeout (`woke`). A restart
        // with new settings no longer binds the session back.
        let Some(l) = self.launches.get_mut(&id) else {
            return;
        };
        l.wake = None;
        l.rebound_watch = None;
        l.wake_left = false;
        l.wake_unproven = false;
        l.wake_fruitless = false;
        let was_waking = std::mem::take(&mut l.rec.waking);
        // Codex's compaction goes on at Codex; only the wait for it ends.
        if l.codex_compact.take().is_some() {
            l.rec.restarting = false;
            l.rec.restart_reason = None;
            self.launch_changed(&id);
            return;
        }
        let Some(r) = l.restart.take() else {
            if was_waking {
                self.ops.push(StoreOp::Launch(Box::new(l.rec.clone())));
            }
            return;
        };
        l.rec.restarting = false;
        l.rec.restart_reason = None;
        l.rec.restart_stopping = false;
        // What the restart resumed (or still may) isn't the device's to drive any more: it
        // is stopped, now or once the runner reports it. Before its own stop ran, nothing
        // of it runs: the process is left as it is, and the runner's next step is refused.
        if r.resumed {
            self.stop_launch(&id);
        } else if r.own_stop {
            l.withdrawn = Some(r.token);
            l.withdrawn_stop = !l.rec.stop_pending;
            l.rec.stop_pending = true;
        }
        self.launch_changed(&id);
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
            l.rebound_watch = None;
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
                    return err(id, "unavailable", Text::history_slow());
                };
                // Made off the lock as a rule.
                let reads = match reads.page {
                    Some(_) => reads,
                    None => reads.paged(query.as_deref(), cursor.as_deref()),
                };
                let Some((page, next)) = reads.page.flatten() else {
                    return err(id, "bad_request", Text::bad_cursor());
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
                model,
                effort,
                mode,
                resume,
            } => self.launch_start(
                device,
                device_id,
                cmd,
                reads,
                (*agent, path, *worktree, prompt.as_deref(), attachments),
                settings::of(model, effort, mode),
                resume.as_deref(),
            ),
            CommandOp::LaunchHistory { agent, .. } => self.launch_history(id, *agent, reads),
            CommandOp::SessionEnd { s, launch } => {
                self.session_end(device, id, s.as_deref(), launch.as_deref())
            }
            CommandOp::LaunchSettings {
                s,
                model,
                effort,
                mode,
            } => self.launch_settings(cmd, s, settings::of(model, effort, mode)),
            _ => err(id, "bad_request", Text::plain("not a launch command")),
        }
    }

    #[allow(clippy::too_many_arguments)]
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
        mut chosen: LaunchSettings,
        resume: Option<&str>,
    ) -> CommandResult {
        let id = cmd.command_id.as_str();
        // The same command again, after its stored result expired: the same answer.
        if let Some(l) = self.launches.values().find(|l| l.rec.command_id == id) {
            let mut r = CommandResult::ok(id, Some(Text::starting()));
            r.data = Some(json!({"launch": l.rec.id}));
            return r;
        }
        let Some(reads) = reads.filter(|r| r.agent == agent) else {
            return err(id, "unavailable", Text::history_slow());
        };
        // Candidates are real paths: the one named is checked where it leads. A resume may
        // name the agent-made worktree of a candidate its conversation ran in.
        let Some(candidate) = reads.candidate() else {
            return err(id, "not_found", Text::not_a_candidate());
        };
        if worktree && !candidate.git {
            return err(id, "bad_request", Text::worktree_needs_git());
        }
        let mut cwd = candidate.path.clone();
        // Claude Code: a conversation it keeps as a background session goes on with the
        // options it was started with.
        let mut saved_options = false;
        if let Some(conv) = resume {
            match self.resume_check(agent, conv, worktree, &reads) {
                Ok((dir, saved)) => {
                    cwd = dir;
                    saved_options = saved;
                }
                Err((code, why)) => return err(id, code, why),
            }
            if saved_options {
                chosen = self
                    .launches
                    .values()
                    .filter(|l| l.rec.session_id.as_deref() == Some(&format!("claude:{conv}")))
                    .max_by_key(|l| l.rec.created_at)
                    .map(|l| l.rec.settings.clone())
                    .unwrap_or_default();
            }
        }
        let catalog = self.catalog_efforts(agent, chosen.model.as_deref());
        if let Err(why) = settings::check(agent, &chosen, self.cfg.allow_unsafe_modes, &catalog) {
            return err(id, "bad_setting", why);
        }
        let owner = Self::owner_of(device, device_id);
        if let Err(r) = self.check_attachments(id, &owner, attachments, None) {
            return r;
        }
        if self.sent_too_long_ago(cmd.sent_at) {
            return err(id, "stale", Text::stale());
        }
        if self.counting() >= self.cfg.max_launched {
            return err(id, "limit", Text::launches_full(self.cfg.max_launched));
        }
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
            // Codex: `exec` runs with them in its own app-server; the first wake gives them
            // to the thread on the local one too. A resumed thread is given them there
            // before its first turn.
            settings_pending: agent == Agent::Codex && resume.is_none() && !chosen.is_default(),
            // What Codex runs with should its first switch fail: `exec` was given them, and
            // `manual`'s flags for `plan`, which only a wake sets.
            prev_settings: match resume {
                Some(_) => chosen.clone(),
                None => launch::settings::launched_with(agent, &chosen),
            },
            mode_unknown: false,
            settings: chosen.clone(),
            restarting: false,
            waking: false,
            restart_reason: None,
            restart_stopping: false,
            resume: resume.map(str::to_owned),
            created_at: now,
            updated_at: now,
        };
        // Codex: in the exec phase from the start, so a `Stop` that comes before the runner
        // reports the `exec` returns at once too.
        let mut l = new_launch(rec, agent == Agent::Codex, false, false);
        l.git_dir = reads.git_dir.clone();
        self.launches.insert(launch_id.clone(), l);
        self.bind_attachments(attachments, None, Some(&launch_id));
        self.launch_changed(&launch_id);
        let secret = launch::Secret(self.launches[&launch_id].rec.secret.clone());
        // A new conversation is named after its first instruction. A resumed one keeps its
        // name: given again as it is, since Claude Code would otherwise name it after the
        // check prompt; one that keeps its options as a background session takes no flag.
        // Masked, then cut: Claude Code reports the name back as the session's title, and a
        // cut inside a secret would leave a start the masker no longer matches.
        let launch_name =
            || launch::history::launch_title(&self.redactor.text(prompt.unwrap_or("")), &cwd);
        let name = match (agent, resume) {
            (Agent::Claude, None) => Some(launch_name()),
            (Agent::Claude, Some(conv)) if !saved_options => Some(
                reads
                    .resume_title
                    .as_deref()
                    .and_then(|t| launch::history::clean_title(&self.redactor.text(t)))
                    .or_else(|| {
                        self.sessions
                            .get(&format!("claude:{conv}"))
                            .and_then(|s| s.rec.title.clone())
                    })
                    .unwrap_or_else(launch_name),
            ),
            _ => None,
        };
        self.act(Action::Start {
            id: launch_id.clone(),
            secret,
            agent,
            cwd,
            worktree,
            sandbox_flag: agent == Agent::Codex
                && launch::settings::codex_sandbox_flag(&chosen, reads.sandbox_mode.as_deref()),
            settings: chosen,
            resume: resume.map(str::to_owned),
            saved_options,
            name,
        });
        tracing::info!(launch = %launch_id, agent = agent.as_str(), "launch started");
        let mut r = CommandResult::ok(id, Some(Text::starting()));
        r.data = Some(json!({"launch": launch_id}));
        r
    }

    /// Whether launch.start may resume conversation `conv` of `agent`: where it goes on, and
    /// (Claude Code) whether it goes on with the options it keeps as a background session.
    /// Refused while it may run: open in denrei (rc on, a launch of it starting or running,
    /// or its stop still to do), or, for Claude Code, anything `claude agents` lists of it
    /// that may run (a Codex thread is checked on Codex's local app-server as it starts).
    fn resume_check(
        &self,
        agent: Agent,
        conv: &str,
        worktree: bool,
        reads: &launch::Reads,
    ) -> Result<(String, bool), (&'static str, Text)> {
        if !launch::is_uuid(conv) {
            return Err(("bad_request", Text::resume_bad_id()));
        }
        if worktree {
            return Err(("bad_request", Text::resume_no_worktree()));
        }
        let dir = match &reads.resume {
            None => return Err(("unavailable", Text::history_slow())),
            Some(Err(why)) => return Err(("not_found", why.clone())),
            Some(Ok(dir)) => dir.clone(),
        };
        if self.conversation_held(agent, conv, None) {
            return Err(("busy", Text::resume_running()));
        }
        let mut saved = false;
        if agent == Agent::Claude {
            let Some(Some(out)) = &reads.agents else {
                return Err(("unavailable", Text::history_unreadable()));
            };
            match launch::agents::in_use(out, conv, reads.service_gone) {
                Some(false) => {}
                Some(true) => return Err(("busy", Text::resume_running())),
                None => return Err(("unavailable", Text::history_unreadable())),
            }
            saved = launch::agents::is_background(out, conv);
        }
        Ok((dir, saved))
    }

    /// Whether conversation `conv` of `agent` is open in denrei: its session is rc on, or a
    /// launch of it (one that resumes it, or one bound to its session, whichever launch the
    /// session now names) is starting or bound, or hasn't finished stopping what it
    /// started. A cancelled resume's `claude stop` names the conversation's short id, which
    /// a later resume of it has too, so the conversation stays held until that stop is done.
    ///
    /// A runner task that may run `claude stop` with the launch's short id (a stop, a
    /// restart or wake, a check of an ended launch) holds it too until it is over
    /// (`claude_runs`). `except`: a launch not counted (the one binding).
    pub(super) fn conversation_held(&self, agent: Agent, conv: &str, except: Option<&str>) -> bool {
        let sid = format!("{}:{conv}", agent.as_str());
        self.rc_is_on(&sid)
            || self.launches.values().any(|l| {
                Some(l.rec.id.as_str()) != except
                    && l.rec.agent == agent
                    && (l.rec.resume.as_deref() == Some(conv)
                        || l.rec.session_id.as_deref() == Some(sid.as_str()))
                    && (matches!(l.rec.state, LaunchState::Starting | LaunchState::Bound)
                        || l.rec.stop_pending
                        || l.rec.exec_pid.is_some()
                        || l.leftover
                        || l.claude_runs > 0)
            })
    }

    /// `launch.history`: a page of the agent's past conversations in a candidate directory.
    fn launch_history(
        &self,
        id: &str,
        agent: Agent,
        reads: Option<launch::Reads>,
    ) -> CommandResult {
        let Some(reads) = reads.filter(|r| r.agent == agent && r.candidates.is_some()) else {
            return err(id, "unavailable", Text::history_slow());
        };
        let is_candidate = reads
            .resolved
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .is_some_and(|real| {
                reads
                    .candidates
                    .as_ref()
                    .is_some_and(|c| c.iter().any(|c| &c.path == real))
            });
        if !is_candidate {
            return err(id, "not_found", Text::not_a_candidate());
        }
        let (page, next) = match reads.conversations {
            None => return err(id, "unavailable", Text::history_slow()),
            Some(Err(why)) => return err(id, "unavailable", why),
            Some(Ok(None)) => return err(id, "bad_request", Text::bad_cursor()),
            Some(Ok(Some(page))) => page,
        };
        // Claude Code: without its roster, no conversation can be shown as one that doesn't
        // run.
        let service_gone = reads.service_gone;
        let agents = reads.agents.flatten();
        if agent == Agent::Claude && !agents.as_deref().is_some_and(launch::agents::is_roster) {
            return err(id, "unavailable", Text::history_unreadable());
        }
        let conversations = page
            .into_iter()
            .map(|p| {
                let sid = format!("{}:{}", agent.as_str(), p.id);
                let s = self.sessions.get(&sid);
                let running = self.conversation_held(agent, &p.id, None)
                    || agents.as_deref().is_some_and(|out| {
                        launch::agents::in_use(out, &p.id, service_gone) == Some(true)
                    });
                // Masked, as the session's summary is: a title may be made of a prompt.
                let title = s
                    .and_then(|s| s.rec.label.as_deref())
                    .or(p.title.as_deref())
                    .or_else(|| s.and_then(|s| s.rec.title.as_deref()))
                    .and_then(|t| launch::history::clean_title(&self.redactor.text(t)));
                denrei_proto::Conversation {
                    title,
                    session: s.map(|_| sid.clone()),
                    id: p.id,
                    updated_at: p.updated_at,
                    running,
                }
            })
            .collect();
        let data = denrei_proto::LaunchHistory {
            conversations,
            cursor: next,
        };
        let mut r = CommandResult::ok(id, None);
        r.data = serde_json::to_value(data).ok();
        r
    }

    /// `launch.settings`: the new settings of launched session `sid`, while it is idle
    /// (docs/spec/02-agent-adapters.md#settings).
    fn launch_settings(&mut self, cmd: &Command, sid: &str, new: LaunchSettings) -> CommandResult {
        let id = cmd.command_id.as_str();
        let Some(s) = self.sessions.get(sid) else {
            return err(id, "no_session", Text::unknown_session());
        };
        let Some(lid) = s.launch.as_ref().map(|l| l.id.clone()) else {
            return err(id, "not_launched", Text::settings_not_launched());
        };
        let Some(l) = self.launches.get(&lid).filter(|l| {
            l.rec.state == LaunchState::Bound && l.rec.session_id.as_deref() == Some(sid)
        }) else {
            return err(id, "not_launched", Text::settings_not_launched());
        };
        let agent = l.rec.agent;
        let catalog = self.catalog_efforts(agent, new.model.as_deref());
        if let Err(why) = settings::check(agent, &new, self.cfg.allow_unsafe_modes, &catalog) {
            return err(id, "bad_setting", why);
        }
        if agent == Agent::Codex
            && ((new.model.is_none() && l.rec.settings.model.is_some())
                || (new.effort.is_none() && l.rec.settings.effort.is_some())
                || (new.mode.is_none() && l.rec.settings.mode.is_some()))
        {
            return err(id, "bad_setting", Text::codex_no_default());
        }
        if let Err(mut r) = self.check_live(sid, cmd.sent_at) {
            r.command_id = id.to_owned();
            return r;
        }
        let l = &self.launches[&lid];
        // A mode Codex may not have taken is sent again.
        if new == l.rec.settings && l.restart.is_none() && !l.rec.mode_unknown {
            return CommandResult::ok(id, Some(Text::unchanged()));
        }
        if let Some(why) = self.launch_busy(&lid, sid, Text::busy_turn()) {
            return err(id, "busy", why);
        }
        match agent {
            Agent::Claude => self.restart_claude(id, &lid, sid, new),
            Agent::Codex => {
                let l = self.launches.get_mut(&lid).expect("checked");
                // Settings not applied yet are replaced; a failure goes back to the ones
                // Codex took last.
                let old = std::mem::replace(&mut l.rec.settings, new);
                if !l.rec.settings_pending {
                    l.rec.prev_settings = old;
                }
                l.rec.settings_pending = true;
                self.launch_changed(&lid);
                // The next instruction starts a turn, which a wake carrying the settings
                // runs: a `Stop` hook waiting would continue the current one.
                self.release_waiter(sid);
                self.emit(
                    sid,
                    EventBody::notice(
                        NoticeLevel::Info,
                        "launch.settings_changed",
                        Text::codex_settings_changed(),
                        Some(lid.clone()),
                    ),
                );
                tracing::info!(sid, launch = %lid, "launch settings changed");
                CommandResult::ok(id, Some(Text::next_turn()))
            }
        }
    }

    /// Why launched session `sid` (of launch `lid`) can't change now, if it can't: its
    /// settings, or (`/compact`) its conversation. `turn` says a turn runs.
    pub(super) fn launch_busy(&self, lid: &str, sid: &str, turn: Text) -> Option<Text> {
        let (l, s) = (self.launches.get(lid)?, self.sessions.get(sid)?);
        if l.restart.as_ref().is_some_and(|r| r.wake) {
            Some(Text::busy_resuming())
        } else if l.codex_compact.is_some() {
            Some(Text::busy_compacting())
        } else if l.restart.is_some() {
            Some(Text::busy_restart())
        } else if l.rec.stop_pending {
            Some(Text::busy_stop())
        } else if s.turn_active()
            || s.rec.turn == TurnState::Stopping
            || s.rec.stop_requested
            || !s.approvals.is_empty()
            || l.exec_running
        {
            Some(turn)
        } else if s.waiter.as_ref().is_some_and(|w| w.delivering.is_some())
            || (s.waiter.is_some() && !s.queue.is_empty())
            || s.sent.is_some()
        {
            Some(Text::busy_delivery())
        } else if l.wake.is_some() || l.woke.is_some() || l.settings_wake.is_some() {
            Some(Text::busy_wake())
        } else {
            None
        }
    }

    /// Codex `/compact` (`session.command` `command_id`) of launched session `sid`'s thread,
    /// on Codex's local app-server: only while nothing runs in it, no wake or settings
    /// change is under way and nothing waits to be delivered. A `Stop` hook still waiting
    /// holds the turn open at Codex, so it ends with nothing first, as at rc off; what is
    /// sent meanwhile is queued, and delivered by a wake once the compaction has ended.
    pub(super) fn codex_compact(
        &mut self,
        command_id: &str,
        lid: &str,
        sid: &str,
    ) -> CommandResult {
        if let Some(why) = self.launch_busy(lid, sid, Text::busy_running()) {
            return err(command_id, "busy", why);
        }
        if self.sessions.get(sid).is_some_and(|s| !s.queue.is_empty()) {
            return err(command_id, "busy", Text::busy_delivery());
        }
        let Some(thread) = sid.strip_prefix("codex:").map(str::to_owned) else {
            return err(command_id, "not_launched", Text::command_launched_only());
        };
        self.release_waiter(sid);
        let token = launch::new_id();
        let l = self.launches.get_mut(lid).expect("bound");
        l.codex_compact = Some(token.clone());
        l.rec.restarting = true;
        l.rec.restart_reason = Some("compact".into());
        l.rec.restart_stopping = false;
        let cwd = l.rec.cwd.clone();
        self.launch_changed(lid);
        self.act(Action::CodexCompact {
            id: lid.to_owned(),
            token,
            thread,
            cwd,
        });
        tracing::info!(sid, launch = %lid, "compacting a launched Codex session");
        CommandResult::ok(command_id, Some(Text::compacting()))
    }

    /// Whether `/compact` `token` of Codex launch `id` is still under way.
    pub fn codex_compact_wanted(&self, id: &str, token: &str) -> bool {
        self.launches.get(id).is_some_and(|l| {
            l.rec.state == LaunchState::Bound && l.codex_compact.as_deref() == Some(token)
        })
    }

    /// Session `sid` was launched with the permission mode `auto`, Codex's own reviewer
    /// deciding its approvals.
    /// Decided by the mode Codex runs (taken last), not by one still to apply; a mode
    /// whose update may or may not have been taken leaves approvals to the device.
    pub(super) fn codex_auto_review(&self, sid: &str) -> bool {
        self.launch_of(sid).is_some_and(|l| {
            l.rec.agent == Agent::Codex
                && !l.rec.mode_unknown
                && l.rec.prev_settings.mode.as_deref() == Some("auto")
        })
    }

    /// Session `sid`'s launch compacts its Codex thread.
    pub(super) fn codex_compacting(&self, sid: &str) -> bool {
        self.launch_of(sid)
            .is_some_and(|l| l.codex_compact.is_some())
    }

    /// `/compact` `token` of Codex launch `id` ended: devices are told how, and what was
    /// queued meanwhile is delivered by a wake.
    pub fn launch_codex_compacted(&mut self, id: &str, token: &str, result: Result<(), Text>) {
        if !self.codex_compact_wanted(id, token) {
            return;
        }
        let l = self.launches.get_mut(id).expect("wanted");
        l.codex_compact = None;
        l.rec.restarting = false;
        l.rec.restart_reason = None;
        let sid = l.rec.session_id.clone().unwrap_or_default();
        self.launch_changed(id);
        let notice = match result {
            Ok(()) => (
                NoticeLevel::Info,
                "command.compacted",
                Text::compacted_plain(),
            ),
            Err(why) => {
                let why = self.masked_text(&why);
                tracing::warn!(sid, launch = %id, %why, "a Codex compaction failed");
                (
                    NoticeLevel::Warn,
                    "command.failed",
                    Text::command_failed("compact", &why),
                )
            }
        };
        self.emit(
            &sid,
            EventBody::notice(notice.0, notice.1, notice.2, Some(id.to_owned())),
        );
        self.maybe_wake(&sid, false);
        self.commit();
    }

    /// Claude Code: stops the session's process and resumes it with `new`
    /// (docs/spec/02-agent-adapters.md#settings). Instructions sent meanwhile stay queued.
    fn restart_claude(
        &mut self,
        id: &str,
        lid: &str,
        sid: &str,
        new: LaunchSettings,
    ) -> CommandResult {
        if sid.strip_prefix("claude:").is_none() {
            return err(id, "not_launched", Text::settings_not_launched());
        }
        if !self.begin_restart(lid, sid, new, false, None) {
            return err(id, "unsynced", Text::unsynced());
        }
        tracing::info!(sid, launch = %lid, "restarting a launched session with new settings");
        CommandResult::ok(id, Some(Text::restarting()))
    }

    /// Claude Code: stops session `sid`'s process and resumes it with `settings`: new ones,
    /// or for a wake or `/compact` (`compact`, its instructions) its own. Returns false when
    /// the session can't be named to `claude`.
    pub(super) fn begin_restart(
        &mut self,
        lid: &str,
        sid: &str,
        settings: LaunchSettings,
        wake: bool,
        compact: Option<String>,
    ) -> bool {
        let Some(uuid) = sid.strip_prefix("claude:").map(str::to_owned) else {
            return false;
        };
        let Some(s) = self.sessions.get(sid) else {
            return false;
        };
        let (cwd, turn_gen) = (s.rec.cwd.clone(), s.rec.turn_gen);
        let transcript = s
            .rec
            .transcript_path
            .clone()
            .filter(|_| wake || compact.is_some());
        let Some(l) = self.launches.get_mut(lid) else {
            return false;
        };
        let Some(short_id) = l.rec.short_id.clone() else {
            return false;
        };
        let token = launch::new_id();
        // A new secret: the resumed session's marked prompt binds it back. Until then the
        // launch keeps the settings it runs with. A wake left by a restart of the daemon
        // keeps the stored one: what that wake resumed may still bind back with it.
        if !(wake && l.wake_left) {
            l.rec.secret = launch::new_secret();
        }
        // A wake isn't shown as a restart. It is stored once its stop is let run
        // (`rec.waking`): until then a restart of the daemon forgets it.
        l.rec.restarting = !wake;
        l.rec.restart_reason = (!wake).then(|| {
            if compact.is_some() {
                "compact"
            } else {
                "settings"
            }
            .to_owned()
        });
        if !wake {
            l.wake_left = false;
        }
        l.restart = Some(Restart {
            token: token.clone(),
            settings: settings.clone(),
            resumed: false,
            wake,
            stopping: false,
            own_stop: false,
            end_held: false,
            turn_gen,
            compact: compact.clone(),
            compacting: false,
            compacted_at: None,
        });
        let secret = launch::Secret(l.rec.secret.clone());
        if !wake {
            self.launch_changed(lid);
        }
        self.act(Action::Restart {
            id: lid.to_owned(),
            token,
            short_id,
            session_uuid: uuid,
            cwd,
            secret,
            settings,
            wake,
            transcript,
            compact,
        });
        true
    }

    /// Whether launched session `sid` is restarting with new settings: nothing is delivered
    /// to it, and its process's end doesn't close it.
    pub(super) fn restarting(&self, sid: &str) -> bool {
        self.launch_of(sid).is_some_and(|l| l.restart.is_some())
    }

    /// Whether a `SessionEnd` of launched session `sid` is the one of its process stopped
    /// for a restart: while the restart's own `claude stop` runs or after it stopped the
    /// process (before that, or between a failed stop and its next try, the session really
    /// ended, which withdraws the restart), until the check turn after it is bound back ends
    /// (`claude stop` may return before the stopped process's last hook), and after a wake
    /// a restart of the daemon came in the middle of, until the session re-syncs.
    pub(super) fn end_of_restarted(&self, sid: &str) -> bool {
        let s = self.sessions.get(sid);
        self.launch_of(sid).is_some_and(|l| {
            l.restart.as_ref().is_some_and(|r| r.own_stop)
                || (l.wake_left && s.is_some_and(|s| !s.rec.synced))
                || (l.rebound && s.is_some_and(|s| s.rec.check_turn))
        })
    }

    /// Remembers that a `SessionEnd` of launched session `sid` was taken for its restart's
    /// own stop (`end_of_restarted` with `own_stop`), so a restart that fails without having
    /// stopped the process handles it as the session's end.
    pub(super) fn hold_end(&mut self, sid: &str) {
        let Some(id) = self
            .sessions
            .get(sid)
            .and_then(|s| s.launch.as_ref())
            .map(|r| r.id.clone())
        else {
            return;
        };
        if let Some(r) = self.launches.get_mut(&id).and_then(|l| l.restart.as_mut())
            && r.own_stop
        {
            r.end_held = true;
        }
    }

    /// What continues launch `lid`'s Claude session at the Mac.
    fn claude_hint(&self, lid: &str) -> String {
        self.launches
            .get(lid)
            .and_then(|l| attach_hint(&l.rec))
            .unwrap_or_else(|| "claude attach".into())
    }

    /// The notice of a restart (a wake if `wake`, `/compact` if `compact`) that failed once
    /// the session's process was stopped.
    fn restart_stopped_notice(
        &mut self,
        lid: &str,
        sid: &str,
        why: &Text,
        wake: bool,
        compact: bool,
    ) {
        let hint = self.claude_hint(lid);
        let (code, text) = if wake {
            (
                "launch.wake_failed",
                Text::claude_resume_stopped(why, &hint),
            )
        } else if compact {
            ("command.failed", Text::claude_resume_stopped(why, &hint))
        } else {
            (
                "launch.settings_failed",
                Text::claude_settings_stopped(why, &hint),
            )
        };
        self.emit(
            sid,
            EventBody::notice(NoticeLevel::Warn, code, text, Some(lid.to_owned())),
        );
    }

    /// Restart `token` of launch `lid` failed (`why`). `stopped`: the session's process had
    /// been stopped; `resumed`: what `claude --bg` started under its id may run.
    fn fail_restart(&mut self, lid: &str, token: &str, why: Text, stopped: bool, resumed: bool) {
        let Some(l) = self.launches.get_mut(lid) else {
            return;
        };
        let current = l.restart.as_ref().is_some_and(|r| r.token == token);
        if !current {
            if l.withdrawn.as_deref() == Some(token) {
                l.withdrawn = None;
                if resumed {
                    self.stop_launch(lid);
                } else if std::mem::take(&mut l.withdrawn_stop) {
                    // Nothing was resumed: nothing is left to stop.
                    l.rec.stop_pending = false;
                    self.ops.push(StoreOp::Launch(Box::new(l.rec.clone())));
                }
            } else if resumed && l.rec.state != LaunchState::Bound {
                // Ended meanwhile: what it resumed is stopped too.
                self.stop_launch(lid);
            }
            return;
        }
        let r = l.restart.take();
        let end_held = r.as_ref().is_some_and(|r| r.end_held);
        let wake = r.as_ref().is_some_and(|r| r.wake);
        let compact = r.as_ref().is_some_and(|r| r.compact.is_some());
        l.rec.restarting = false;
        l.rec.restart_reason = None;
        l.rec.restart_stopping = false;
        // A wake left by a restart of the daemon still stands: what it resumed may bind back.
        l.rec.waking = l.wake_left;
        let sid = l.rec.session_id.clone().unwrap_or_default();
        tracing::warn!(launch = %lid, %why, stopped, wake, compact, "a restart of a launched session failed");
        self.launch_changed(lid);
        if !stopped {
            let notice = if wake {
                let hint = self.claude_hint(lid);
                ("launch.wake_failed", Text::claude_not_resumed(&why, &hint))
            } else if compact {
                ("command.failed", Text::command_failed("compact", &why))
            } else {
                ("launch.settings_failed", Text::claude_settings_kept(&why))
            };
            self.emit(
                &sid,
                EventBody::notice(NoticeLevel::Warn, notice.0, notice.1, Some(lid.to_owned())),
            );
            // What was queued meanwhile goes to the `Stop` hook still waiting.
            if let Some(w) = self.sessions.get(&sid).and_then(|s| s.waiter.as_ref()) {
                let _ = w.tx.send(WaitSignal::Wake);
            }
            // The end taken for a stop of this restart's that then failed: the process
            // ended by itself, or was stopped at the Mac.
            if end_held && !resumed {
                self.on_session_end(&sid);
            }
            return;
        }
        self.restart_stopped_notice(lid, &sid, &why, wake, compact);
        self.rc_off(
            &sid,
            Origin::Pc,
            if wake || compact {
                Text::resume_failed()
            } else {
                Text::restart_failed()
            },
        );
        if resumed {
            self.stop_launch(lid);
        }
    }

    /// The resumed session's marked prompt: binds it back to its launch, with rc on as it
    /// was and the instructions queued meanwhile delivered after its check turn.
    fn rebind(&mut self, agent: Agent, sid: &str, input: &Value, lid: &str) -> Option<Value> {
        let unexpected =
            || block("denrei: this launch confirmation isn't expected (expired or already used).");
        let fits = self.launches.get(lid).is_some_and(|l| {
            l.rec.state == LaunchState::Bound
                && l.rec.agent == agent
                && agent == Agent::Claude
                && l.rec.session_id.as_deref() == Some(sid)
        }) && self.rc_is_on(sid);
        if !fits {
            tracing::info!(sid, launch = %lid, "blocked an unexpected restart prompt");
            return unexpected();
        }
        if !self.in_launch_dir(lid, s_str(input, "cwd")) {
            tracing::warn!(sid, launch = %lid, "blocked a restart prompt from another directory");
            return unexpected();
        }
        // A wake from before a restart of the daemon has no restart under way, nor a timer.
        let running = self.launches[lid].restart.is_some();
        let token = self.launches[lid]
            .restart
            .as_ref()
            .map(|r| r.token.clone())
            .unwrap_or_else(launch::new_id);
        if self.is_unsafe(input) {
            let why = Text::launch_bypasses();
            if running {
                self.fail_restart(lid, &token, why.clone(), true, true);
            } else {
                let l = self.launches.get_mut(lid).expect("checked");
                l.wake_left = false;
                l.rec.waking = false;
                self.launch_changed(lid);
                self.restart_stopped_notice(lid, sid, &why, true, false);
                self.rc_off(sid, Origin::Pc, Text::resume_failed());
                self.stop_launch(lid);
            }
            return block(format!("denrei: restart refused: {why}."));
        }
        let l = self.launches.get_mut(lid).expect("checked");
        let mut wake = true;
        let mut compact = false;
        if let Some(r) = l.restart.take() {
            l.rec.settings = r.settings;
            wake = r.wake;
            compact = r.compact.is_some();
        }
        l.rec.restarting = false;
        l.rec.restart_reason = None;
        l.rec.restart_stopping = false;
        // A wake stays stored until its check turn ends (`claude_resynced`): a restart of the
        // daemon before then still takes the stopped process's `SessionEnd` as such.
        l.rec.waking = wake && l.rec.waking;
        l.wake_left = false;
        l.rebound = true;
        // A new turn from the device, like the bind turn: not mirrored, no tools.
        self.release_waiter(sid);
        self.report_unknown_delivery(sid);
        self.close_approvals(sid, ApprovalResolution::Expired);
        let transcript_path = s_str(input, "transcript_path").map(str::to_owned);
        let s = self.sessions.get_mut(sid).expect("rc on");
        if transcript_path.is_some() && transcript_path != s.rec.transcript_path {
            s.rec.transcript_path = transcript_path;
            s.rec.transcript_offset = transcript::FROM_THE_END;
            s.tail_hold = None;
            s.tail_gone = false;
        }
        s.inflight.clear();
        s.on_turn = true;
        s.rec.check_turn = true;
        s.rec.stop_requested = false;
        s.rec.synced = true;
        s.rec.turn_prompt_id = prompt_id(input);
        self.set_turn(sid, TurnState::Running, Some(Origin::Device));
        // Until a later hook shows the check turn ran, the restart's timer still watches it.
        let turn_gen = self.sessions.get(sid).map_or(0, |s| s.rec.turn_gen);
        if let Some(l) = self.launches.get_mut(lid) {
            l.rebound_watch = Some(Woke {
                wake: token.clone(),
                at: now_ms(),
                turn_gen,
            });
            l.wake_unproven = wake;
        }
        if !running {
            self.act(Action::WatchRestart {
                id: lid.to_owned(),
                token,
            });
        }
        self.launch_changed(lid);
        // A wake or `/compact` changed nothing the device chose.
        if !wake && !compact {
            self.emit(
                sid,
                EventBody::notice(
                    NoticeLevel::Info,
                    "launch.settings_changed",
                    Text::claude_settings_changed(),
                    Some(lid.to_owned()),
                ),
            );
        }
        tracing::info!(sid, launch = %lid, wake, "a restarted session was bound back");
        confirm()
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
                    return err(id, "no_session", Text::unknown_session());
                };
                match &s.launch {
                    Some(l) => l.id.clone(),
                    None => {
                        return err(id, "not_launched", Text::end_not_launched());
                    }
                }
            }
            (None, Some(l)) => {
                if !self.launches.contains_key(l) {
                    return err(id, "no_session", Text::unknown_launch());
                }
                l.to_owned()
            }
            _ => {
                return err(
                    id,
                    "bad_request",
                    Text::plain("name a session (s) or a launch"),
                );
            }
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
                l.rec.reason = Some(Text::ended_from(device));
                self.stop_launch(&launch_id);
                self.launch_changed(&launch_id);
                CommandResult::ok(id, Some(Text::cancelled()))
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
                    return CommandResult::ok(id, Some(Text::ended()));
                }
                // Not yet confirmed as the session it started (also once rc was turned on
                // again at the PC): the launch is cancelled, and the session, maybe another
                // one, only leaves it (rc off only in the epoch the launch bound it in).
                let unconfirmed = {
                    let l = &self.launches[&launch_id].rec;
                    l.agent == Agent::Claude && l.short_id.is_none()
                };
                if unconfirmed {
                    self.unbind(&launch_id, Text::launch_ended_from(device));
                    let l = self.launches.get_mut(&launch_id).expect("checked");
                    l.rec.state = LaunchState::Cancelled;
                    l.rec.reason = Some(Text::ended_from(device));
                    self.stop_launch(&launch_id);
                    self.launch_changed(&launch_id);
                    return CommandResult::ok(id, Some(Text::cancelled()));
                }
                if self.sessions.get(&sid).is_some_and(|s| s.turn_active()) {
                    let _ = self.stop_turn(device, &sid, id);
                }
                self.rc_off(&sid, Origin::Device, Text::ended_from(device));
                let l = self.launches.get_mut(&launch_id).expect("checked");
                l.rec.state = LaunchState::Ended;
                l.wake = None;
                self.stop_launch(&launch_id);
                self.launch_changed(&launch_id);
                CommandResult::ok(id, Some(Text::ended()))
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
                CommandResult::ok(id, Some(Text::stopping()))
            }
            // Ended, its session still open: checked as after a restart of the daemon, and
            // closed if nothing of it runs.
            _ if self.confirm_gone(&launch_id) => {
                CommandResult::ok(id, Some(Text::already_ended()))
            }
            _ => CommandResult::ok(id, Some(Text::already_ended())),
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
                // A restart's, or a wake's from before a restart of the daemon (until the
                // session re-syncs otherwise).
                let unsynced = self.sessions.get(sid).is_some_and(|s| !s.rec.synced);
                if self
                    .launches
                    .get(&id)
                    .is_some_and(|l| l.restart.is_some() || (l.wake_left && unsynced))
                {
                    return self.rebind(agent, sid, input, &id);
                }
                // Claude: once `claude --bg` named its session, only that one.
                let fits = self.launches.get(&id).is_some_and(|l| {
                    l.rec.state == LaunchState::Starting
                        && l.rec.agent == agent
                        && (agent != Agent::Claude
                            || l.rec
                                .short_id
                                .as_deref()
                                .is_none_or(|s| claude_matches(sid, s)))
                        && match &l.rec.resume {
                            // Only the conversation it resumes, while nothing else has it.
                            Some(conv) => {
                                sid == format!("{}:{conv}", agent.as_str())
                                    && !self.conversation_held(agent, conv, Some(&id))
                            }
                            None => !self.sessions.contains_key(sid),
                        }
                });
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
                    // A wake carrying the settings: its turn runs with them, and so do the
                    // thread's later ones.
                    if l.settings_wake.as_deref() == Some(wake.as_str()) {
                        l.rec.settings_pending = false;
                        l.rec.prev_settings = l.rec.settings.clone();
                        self.ops.push(StoreOp::Launch(Box::new(l.rec.clone())));
                    }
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
                    if l.settings_wake.as_deref() == Some(wake.as_str()) {
                        l.settings_turn = Some(turn_gen);
                    }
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
                    Agent::Claude => Text::launch_bypasses(),
                    Agent::Codex => Text::launch_never_asks(),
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
                Err(Unsafe::Unsandboxed(why)) => Some(Text::session_unsafe(why)),
                Err(Unsafe::Unverified) => Some(Text::launch_sandbox_unverified()),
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
        // Masked before it is cut, as any title devices get.
        let title = launch::history::launch_title(&self.redactor.text(&rec.prompt), &rec.cwd);
        let s = self.sessions.get_mut(sid).expect("connected");
        let epoch = s.rec.rc_epoch;
        s.rec.check_turn = true;
        // A resumed session (one denrei knew, reopened) now runs as launched.
        s.rec.surface = Surface::Launched;
        // A new conversation is named after the launch's first instruction (Claude Code
        // reports the same name in its hooks); a resumed one keeps its own.
        if rec.resume.is_none() || s.rec.title.is_none() {
            s.rec.title = Some(title);
        }
        // Claude: until `claude --bg` names this session, devices can't send to it.
        s.provisional = agent == Agent::Claude && rec.short_id.is_none();
        s.launch = Some(launch_ref(&rec));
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
    fn unbind(&mut self, id: &str, why: Text) {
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
                command: None,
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
                EventBody::prompt_state(
                    rec.command_id.clone(),
                    PromptState::Queued,
                    None,
                    Some(position),
                ),
            );
        }
    }

    /// Takes back what `owner`'s launches haven't done yet: its device was revoked
    /// (docs/spec/06-security.md#revocation). Those still starting are cancelled; a bound
    /// one whose first prompt isn't queued yet (a Claude launch not yet confirmed) loses
    /// that prompt. Bound ones are otherwise left to their sessions.
    pub(super) fn cancel_launches_of(&mut self, owner: &str, reason: Text) {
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
                    l.rec.reason = Some(reason.clone());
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
                            EventBody::prompt_state(
                                command_id,
                                PromptState::Discarded,
                                Some(reason.clone()),
                                None,
                            ),
                        );
                    }
                }
                _ => {}
            }
        }
    }

    /// Launch `id` failed; `stop` stops what was started.
    fn fail_launch(&mut self, id: &str, reason: Text, stop: bool) {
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
        tracing::info!(launch = %id, %reason, "launch failed");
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
            || l.codex_compact.is_some()
        {
            return false;
        }
        let Some(thread) = sid.strip_prefix("codex:").map(str::to_owned) else {
            return false;
        };
        let wake = launch::new_id();
        l.wake = Some(wake.clone());
        // New settings: the wake runs as an `exec` of the launch (its `Stop` returns at
        // once, and the `exec` exits), and the next one delivers what is queued.
        // Not while an `exec` from before a restart may still be there: that one is the
        // launch's `exec` until the cleanup is done (and the restart left nothing queued).
        let settings = (l.rec.settings_pending && !l.leftover).then(|| l.rec.settings.clone());
        if settings.is_some() {
            l.settings_wake = Some(wake.clone());
            l.exec_running = true;
        }
        tracing::info!(
            sid,
            settings = settings.is_some(),
            "waking the Codex session"
        );
        self.act(Action::Wake {
            id: launch_id,
            wake,
            thread,
            cwd,
            settings,
        });
        true
    }

    /// Claude Code: the launch of session `sid` when a wake would let it take instructions
    /// again (docs/spec/02-agent-adapters.md#waking-a-claude-session): the session is active
    /// with rc on, no `Stop` hook waits and no stop is under way, and it is unsynced (a
    /// restart of the daemon), or idle with something queued (no background subagent
    /// keeps the hook from waiting). The launch is bound and confirmed, with no restart
    /// or stop of its own under way (`during`: but for its own wake, not yet stopping),
    /// and no earlier wake showed its `Stop` hooks don't wait.
    /// A wake left by a restart of the daemon may be tried again (nothing may have been
    /// resumed).
    fn claude_wake_fits(&self, sid: &str, during: bool) -> Option<String> {
        let s = self.sessions.get(sid)?;
        if s.rec.status != SessionStatus::Active
            || !s.rec.rc
            || s.provisional
            || s.waiter.is_some()
            || s.rec.turn == TurnState::Stopping
            || s.rec.stop_requested
        {
            return None;
        }
        let stuck = s.rec.turn == TurnState::Idle
            && !s.queue.is_empty()
            && !s.background.iter().any(|t| t.kind == "subagent");
        if s.rec.synced && !stuck {
            return None;
        }
        let l = self.launch_of(sid)?;
        let own = match &l.restart {
            None => !during,
            Some(r) => during && r.wake,
        };
        let fits = own
            && l.rec.agent == Agent::Claude
            && l.rec.state == LaunchState::Bound
            && l.rec.session_id.as_deref() == Some(sid)
            && l.rec.short_id.is_some()
            && l.withdrawn.is_none()
            && !l.rec.stop_pending
            && !l.wake_fruitless;
        fits.then(|| l.rec.id.clone())
    }

    /// Claude Code: whether a wake of session `sid` is under way.
    pub(super) fn claude_waking(&self, sid: &str) -> bool {
        self.launch_of(sid).is_some_and(|l| {
            l.rec.agent == Agent::Claude && l.restart.as_ref().is_some_and(|r| r.wake)
        })
    }

    /// Claude Code: an instruction that would be taken came for session `sid`, which a wake
    /// would let take instructions again: the daemon wakes it, a restart with its own
    /// settings whose stop runs only if the agent is idle right then. Only an instruction
    /// from a device asks for one. Returns whether a wake is under way (asked for now, or
    /// before).
    pub(super) fn wake_claude(&mut self, sid: &str) -> bool {
        if self.claude_waking(sid) {
            return true;
        }
        let Some(lid) = self.claude_wake_fits(sid, false) else {
            return false;
        };
        if !sid.strip_prefix("claude:").is_some_and(launch::is_uuid) {
            return false;
        }
        // The settings it resumes with must still be allowed (unsafe modes may have been
        // turned off since the launch).
        let settings = self.launches[&lid].rec.settings.clone();
        if let Err(why) =
            settings::check(Agent::Claude, &settings, self.cfg.allow_unsafe_modes, &[])
        {
            self.wake_refused(&lid, sid, &why);
            return false;
        }
        tracing::info!(sid, launch = %lid, "waking a Claude session, if it is idle");
        self.begin_restart(&lid, sid, settings, true, None)
    }

    /// Devices are told why session `sid` of launch `lid` wasn't woken.
    fn wake_refused(&mut self, lid: &str, sid: &str, why: &Text) {
        tracing::info!(sid, launch = %lid, %why, "not waking a Claude session");
        let hint = self.claude_hint(lid);
        self.emit(
            sid,
            EventBody::notice(
                NoticeLevel::Warn,
                "launch.wake_failed",
                Text::claude_not_resumed(why, &hint),
                Some(lid.to_owned()),
            ),
        );
    }

    /// A hook of session `sid` came, or its turn was stopped: a wake not yet let stop the
    /// process no longer stands on what was checked, and is withdrawn (the next instruction
    /// asks again).
    pub(super) fn withdraw_claude_wake(&mut self, sid: &str) {
        let Some(id) = self.launch_of(sid).map(|l| l.rec.id.clone()) else {
            return;
        };
        let Some(l) = self.launches.get_mut(&id) else {
            return;
        };
        if l.restart.as_ref().is_some_and(|r| r.wake && !r.stopping) {
            l.restart = None;
            tracing::info!(sid, launch = %id, "a wake was withdrawn before its stop");
        }
    }

    /// A `Stop` hook of launched session `sid` waited for an instruction, and got it: its
    /// hooks wait. (One that delivers what is queued as the turn ends shows nothing of it.)
    pub(super) fn claude_stop_waited(&mut self, sid: &str) {
        if let Some(id) = self.launch_of(sid).map(|l| l.rec.id.clone())
            && let Some(l) = self.launches.get_mut(&id)
        {
            l.wake_unproven = false;
            l.wake_fruitless = false;
        }
    }

    /// The wait of a `Stop` hook of launched session `sid` ended with nothing delivered:
    /// its process went away within a minute (`soon`), or later, or its time ran out. The
    /// first one after a wake that went away soon shows the session's hooks may not wait:
    /// it isn't woken again for nothing. One that waited longer shows they do (Claude Code
    /// ends an idle background session's hook as it retires the session).
    pub(super) fn claude_stop_wait_ended(&mut self, sid: &str, soon: bool) {
        if let Some(id) = self.launch_of(sid).map(|l| l.rec.id.clone())
            && let Some(l) = self.launches.get_mut(&id)
        {
            if !soon {
                l.wake_unproven = false;
                l.wake_fruitless = false;
            } else if std::mem::take(&mut l.wake_unproven) {
                l.wake_fruitless = true;
                tracing::warn!(sid, launch = %id, "after a wake, a Stop hook didn't wait; not waking it again");
            }
        }
    }

    /// Launched session `sid` re-synced at a `Stop` hook: a wake (one from before a restart
    /// of the daemon included) is over, its check turn ended. Not while a wake's stop runs:
    /// that `Stop` is the old process's.
    pub(super) fn claude_resynced(&mut self, sid: &str) {
        if let Some(id) = self.launch_of(sid).map(|l| l.rec.id.clone())
            && let Some(l) = self.launches.get_mut(&id)
            && l.restart.is_none()
            && (l.wake_left || l.rec.waking)
        {
            l.wake_left = false;
            l.rec.waking = false;
            self.ops.push(StoreOp::Launch(Box::new(l.rec.clone())));
        }
    }

    /// The `exec` of settings wake `wake` of launch `id` is over, or never started. `failed`:
    /// why its turn didn't run, if it was still to; the thread then keeps the settings it
    /// had, and what is queued is delivered by a plain wake. Returns whether `wake` was the
    /// launch's settings wake.
    fn settings_wake_over(&mut self, id: &str, wake: &str, failed: Option<Text>) -> bool {
        let Some(l) = self.launches.get_mut(id) else {
            return false;
        };
        if l.settings_wake.as_deref() != Some(wake) {
            return false;
        }
        l.settings_wake = None;
        l.settings_turn = None;
        l.exec_running = false;
        let current = l.wake.as_deref() == Some(wake);
        if current {
            l.wake = None;
        }
        let sid = l.rec.session_id.clone().unwrap_or_default();
        if let Some(why) = failed.filter(|_| current) {
            self.settings_wake_failed(id, &sid, &why);
        }
        // Withdrawn before its `exec` started: nothing is left to stop.
        if self.launches.get(id).is_some_and(|l| l.rec.stop_pending) {
            self.launch_stopped(id);
        }
        self.maybe_wake(&sid, false);
        true
    }

    /// Codex didn't switch to the settings (`why`): the launch shows the ones it had, and
    /// later wakes don't try again.
    /// Settings the thread already took stay: only the wake failed.
    fn settings_wake_failed(&mut self, id: &str, sid: &str, why: &Text) {
        let Some(l) = self.launches.get_mut(id) else {
            return;
        };
        if !l.rec.settings_pending {
            tracing::warn!(sid, %why, "a settings wake's turn didn't run");
            self.emit(
                sid,
                EventBody::notice(
                    NoticeLevel::Warn,
                    "launch.wake_failed",
                    Text::wake_failed(why),
                    Some(id.to_owned()),
                ),
            );
            return;
        }
        l.rec.settings = l.rec.prev_settings.clone();
        l.rec.settings_pending = false;
        tracing::warn!(sid, %why, "Codex didn't switch to the new settings");
        self.launch_changed(id);
        self.emit(
            sid,
            EventBody::notice(
                NoticeLevel::Warn,
                "launch.settings_failed",
                Text::codex_settings_kept(why),
                Some(id.to_owned()),
            ),
        );
    }

    fn wake_withdrawn(&mut self, id: &str, wake: &str, why: &Text) {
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
        tracing::warn!(sid, %why, "a wake was withdrawn");
        self.emit(
            &sid,
            EventBody::notice(
                NoticeLevel::Warn,
                "launch.wake_failed",
                Text::wake_failed(why),
                Some(id.to_owned()),
            ),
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
        let copied = agent == Agent::Claude
            && known.is_none()
            && rec.resume.as_deref().is_some_and(|uuid| {
                short_id
                    .as_deref()
                    .is_some_and(|short| !uuid.starts_with(short))
            });
        match state {
            // Ended or failed while the command ran: stop what it started.
            LaunchState::Cancelled | LaunchState::Failed | LaunchState::Ended => {
                self.stop_launch(id);
            }
            // Claude, resuming: `--bg --resume` started a copy of the conversation (it ran
            // meanwhile), which is stopped.
            LaunchState::Starting if copied => {
                tracing::warn!(launch = %id, "claude --bg --resume started a copy");
                let l = self.launches.get_mut(id).expect("checked");
                l.rec.state = LaunchState::Failed;
                l.rec.reason = Some(Text::bg_copied());
                self.stop_launch(id);
                self.launch_changed(id);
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
                        self.unbind(id, Text::not_launch_session());
                        let l = self.launches.get_mut(id).expect("checked");
                        l.rec.state = LaunchState::Failed;
                        l.rec.reason = Some(Text::bound_elsewhere());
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
    pub fn launch_start_failed(&mut self, id: &str, reason: Text, short_id: Option<String>) {
        let reason = self.masked_text(&reason);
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
            self.unbind(id, Text::launch_unconfirmed());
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

    pub fn launch_exec_exited(&mut self, id: &str, reason: Option<Text>) {
        let Some(l) = self.launches.get_mut(id) else {
            return;
        };
        // A settings wake's `exec`: once it exits, its turn (if any) is over and what is
        // queued gets a plain wake.
        if let Some(wake) = l.settings_wake.clone() {
            let why = reason.unwrap_or_else(Text::exec_ended);
            let why = mask_text(&self.redactor, &why);
            // Only the turn it started is over (none, if its marker never came).
            if let (Some(sid), Some(turn)) = (l.rec.session_id.clone(), l.settings_turn)
                && self
                    .sessions
                    .get(&sid)
                    .is_some_and(|s| s.rec.turn_gen == turn)
            {
                self.exec_turn_over(id, &sid);
            }
            self.settings_wake_over(id, &wake, Some(why));
            self.commit();
            return;
        }
        l.exec_running = false;
        l.rec.exec_pid = None;
        l.rec.exec_start = None;
        l.rec.exec_path = None;
        let (state, sid) = (l.rec.state, l.rec.session_id.clone());
        let rec = l.rec.clone();
        self.ops.push(StoreOp::Launch(Box::new(rec)));
        match state {
            LaunchState::Starting => {
                let why = reason.unwrap_or_else(Text::exec_ended_early);
                let why = self.masked_text(&why);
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
            self.emit(
                &rec.session_id.unwrap_or_default(),
                EventBody::notice(
                    NoticeLevel::Info,
                    "launch.stopped",
                    Text::launch_stopped(rec.agent.as_str()),
                    Some(id.to_owned()),
                ),
            );
        }
        self.commit();
    }

    /// What launch `id` started couldn't be stopped: it stays to do (an End or a restart
    /// tries again), and is shown when an End waits on it or an `exec` was known to run.
    pub fn launch_stop_failed(&mut self, id: &str, reason: Text) {
        let Some(l) = self.launches.get_mut(id) else {
            return;
        };
        if !l.rec.stop_pending {
            return;
        }
        l.stop_failed = true;
        let shown = std::mem::take(&mut l.end_asked) || l.rec.exec_pid.is_some();
        l.failure_shown |= shown;
        let (agent, sid) = (l.rec.agent, l.rec.session_id.clone().unwrap_or_default());
        let reason = self.masked_text(&reason);
        tracing::warn!(launch = %id, %reason, "a launch's agent couldn't be stopped");
        if shown {
            self.emit(
                &sid,
                EventBody::notice(
                    NoticeLevel::Warn,
                    "launch.stop_failed",
                    Text::launch_stop_failed(agent.as_str(), &reason),
                    Some(id.to_owned()),
                ),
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
        self.fail_launch(id, Text::not_confirmed(), true);
        self.commit();
    }

    /// Codex: settings wake `wake` set the launch's settings on the thread. They are the
    /// thread's from now on, whether or not the wake's turn runs.
    pub fn launch_settings_taken(&mut self, id: &str, wake: &str) {
        if let Some(l) = self.launches.get_mut(id)
            && l.settings_wake.as_deref() == Some(wake)
            && l.rec.settings_pending
        {
            l.rec.settings_pending = false;
            l.rec.prev_settings = l.rec.settings.clone();
            l.rec.mode_unknown = false;
            l.mode_unknown_was = None;
            self.ops.push(StoreOp::Launch(Box::new(l.rec.clone())));
        }
        self.commit();
    }

    /// Codex: settings wake `wake` sends its mode to the thread now. Until Codex answers,
    /// the mode it runs is unknown, if it is to change (stored first, so a restart of the
    /// daemon meanwhile knows).
    pub fn launch_mode_sending(&mut self, id: &str, wake: &str) {
        if let Some(l) = self.launches.get_mut(id)
            && l.settings_wake.as_deref() == Some(wake)
        {
            l.mode_unknown_was = Some(l.rec.mode_unknown);
            if l.rec.settings.mode != l.rec.prev_settings.mode && !l.rec.mode_unknown {
                l.rec.mode_unknown = true;
                self.ops.push(StoreOp::Launch(Box::new(l.rec.clone())));
            }
        }
        self.commit();
    }

    /// Codex: the mode of settings wake `wake` wasn't taken: what was known before stands.
    pub fn launch_mode_not_taken(&mut self, id: &str, wake: &str) {
        if let Some(l) = self.launches.get_mut(id)
            && l.settings_wake.as_deref() == Some(wake)
            && let Some(was) = l.mode_unknown_was.take()
            && was != l.rec.mode_unknown
        {
            l.rec.mode_unknown = was;
            self.ops.push(StoreOp::Launch(Box::new(l.rec.clone())));
        }
        self.commit();
    }

    pub fn launch_wake_failed(&mut self, id: &str, wake: &str, reason: Text) {
        let reason = self.masked_text(&reason);
        if !self.settings_wake_over(id, wake, Some(reason.clone())) {
            self.wake_withdrawn(id, wake, &reason);
        }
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
                self.stop_settings_exec(id, wake);
                self.emit(
                    &sid,
                    EventBody::notice(
                        NoticeLevel::Warn,
                        "launch.wake_failed",
                        Text::wake_failed(&Text::turn_not_run()),
                        Some(id.to_owned()),
                    ),
                );
            }
            self.commit();
            return None;
        }
        // A settings wake whose turn didn't start: the thread keeps its settings, and its
        // `exec` is stopped (its exit then sends a plain wake).
        if l.settings_wake.as_deref() == Some(wake) && l.wake.as_deref() == Some(wake) {
            l.wake = None;
            let sid = l.rec.session_id.clone().unwrap_or_default();
            self.settings_wake_failed(id, &sid, &Text::wake_timeout());
            self.act(Action::Stop {
                id: id.to_owned(),
                agent: Agent::Codex,
                short_id: None,
            });
            self.commit();
            return None;
        }
        // A settings wake whose turn ran, but whose `exec` didn't exit after it.
        self.stop_settings_exec(id, wake);
        self.wake_withdrawn(id, wake, &Text::wake_timeout());
        self.commit();
        None
    }

    /// The `exec` of settings wake `wake` of launch `id` is still there when it should be
    /// gone: it is stopped, and its exit then sends a plain wake for what is queued.
    fn stop_settings_exec(&mut self, id: &str, wake: &str) {
        if self
            .launches
            .get(id)
            .is_some_and(|l| l.settings_wake.as_deref() == Some(wake))
        {
            tracing::warn!(launch = %id, "a settings wake's exec didn't exit; stopping it");
            self.act(Action::Stop {
                id: id.to_owned(),
                agent: Agent::Codex,
                short_id: None,
            });
        }
    }

    // ------------------------------------------------------------ ended sessions

    /// The session of ended Claude launch `id`, and its UUID, while the session is still
    /// open with rc off and is the one the launch confirmed (its id starts with the short id
    /// `claude stop` takes), not another launch's (after a restart of the daemon it names
    /// none), with no hook of it since the launch ended.
    fn ended_own_session(&self, id: &str) -> Option<(String, String)> {
        let l = self.launches.get(id)?;
        if l.rec.agent != Agent::Claude
            || matches!(l.rec.state, LaunchState::Starting | LaunchState::Bound)
        {
            return None;
        }
        let sid = l.rec.session_id.clone()?;
        let short = l.rec.short_id.as_deref()?;
        if !claude_matches(&sid, short) {
            return None;
        }
        let uuid = sid.strip_prefix("claude:").filter(|u| launch::is_uuid(u))?;
        let s = self.sessions.get(&sid)?;
        (s.rec.status == SessionStatus::Active
            && !s.rec.rc
            && s.launch.as_ref().is_none_or(|r| r.id == id)
            && s.rec.last_active_at <= l.rec.updated_at)
            .then(|| (sid.clone(), uuid.to_owned()))
    }

    /// Asks the runner to check whether anything of ended Claude launch `id`'s open session
    /// may run (`ConfirmGone`): after a restart of the daemon, or an End of the ended
    /// launch. Not while a stop of it is still to do (that one checks).
    fn confirm_gone(&mut self, id: &str) -> bool {
        if self.launches.get(id).is_none_or(|l| l.rec.stop_pending) {
            return false;
        }
        let Some(short_id) = self.launches[id].rec.short_id.clone() else {
            return false;
        };
        if self.ended_own_session(id).is_none() {
            return false;
        }
        self.act(Action::ConfirmGone {
            id: id.to_owned(),
            short_id,
        });
        true
    }

    /// In one of the runner's places, right before a `claude stop` of ended Claude launch
    /// `id`: whether its session could be closed if the process turns out gone. Returns a
    /// new check's token and the session's UUID; any hook of the session from now on ends
    /// the check (`cancel_gone`). An earlier check that found the process gone still stands
    /// until this one finds it too.
    pub fn launch_gone_check(&mut self, id: &str) -> Option<(String, String)> {
        let (_, uuid) = self.ended_own_session(id)?;
        let token = launch::new_id();
        self.launches.get_mut(id)?.gone_check = Some(token.clone());
        Some((token, uuid))
    }

    /// The session check `token` of launch `id` may close, while the check stands: no hook
    /// of the session since it began, the session still open, rc off and the launch's, and
    /// the check the latest one, or the one that found the process gone.
    fn gone_check_sid(&self, id: &str, token: &str) -> Option<String> {
        let l = self.launches.get(id)?;
        if l.gone_check.as_deref() != Some(token) && l.gone_proven.as_deref() != Some(token) {
            return None;
        }
        self.ended_own_session(id).map(|(sid, _)| sid)
    }

    /// Whether check `token` of launch `id` still stands.
    pub fn launch_gone_check_stands(&self, id: &str, token: &str) -> bool {
        self.gone_check_sid(id, token).is_some()
    }

    /// Check `token` found the process of launch `id` gone (`claude stop` exited 0, or failed
    /// with the background service gone), and nothing of the session that may run: returns
    /// whether the session waits `GONE_GRACE` to be closed (the check still stands; it
    /// replaces an earlier one that found the same). Claude Code retires an idle background
    /// session by itself, with no `SessionEnd`, and a `claude stop` of it then runs no hook
    /// either.
    pub fn launch_claude_gone(&mut self, id: &str, token: &str) -> bool {
        if self.gone_check_sid(id, token).is_none() {
            return false;
        }
        let Some(l) = self.launches.get_mut(id) else {
            return false;
        };
        if l.gone_check.as_deref() == Some(token) {
            l.gone_check = None;
        }
        l.gone_proven = Some(token.to_owned());
        true
    }

    /// The grace of check `token` is over with no `SessionEnd` and no hook, and the runner
    /// found nothing of the session that may run again: the session is closed as its
    /// `SessionEnd` would.
    pub fn launch_claude_gone_settled(&mut self, id: &str, token: &str) {
        if self
            .launches
            .get(id)
            .is_none_or(|l| l.gone_proven.as_deref() != Some(token))
        {
            return;
        }
        let Some(sid) = self.gone_check_sid(id, token) else {
            return;
        };
        if let Some(l) = self.launches.get_mut(id) {
            l.gone_check = None;
            l.gone_proven = None;
        }
        tracing::info!(sid, launch = %id, "closing the session of an ended launch: its process is gone");
        self.on_session_end(&sid);
        self.commit();
    }

    /// A hook of session `sid` came: it may run again, and no check of an ended launch of it
    /// closes it.
    pub(super) fn cancel_gone(&mut self, sid: &str) {
        for l in self.launches.values_mut() {
            if l.rec.session_id.as_deref() == Some(sid) {
                l.gone_check = None;
                l.gone_proven = None;
            }
        }
    }

    // ------------------------------------------------------------ restarts

    /// Whether restart `token` of launch `id` is still under way.
    pub fn launch_restart_wanted(&self, id: &str, token: &str) -> bool {
        self.launches.get(id).is_some_and(|l| {
            l.rec.state == LaunchState::Bound
                && l.restart.as_ref().is_some_and(|r| r.token == token)
        })
    }

    /// A `claude stop` of restart `token` of launch `id` failed and is tried again: until
    /// the next try is let run, the session's end isn't that stop's.
    pub fn launch_restart_stop_retried(&mut self, id: &str, token: &str) {
        if !self.launch_restart_wanted(id, token) {
            return;
        }
        if let Some(r) = self.launches.get_mut(id).and_then(|l| l.restart.as_mut()) {
            r.own_stop = false;
        }
    }

    pub fn launch_restart_stopped(&mut self, id: &str, token: &str) {
        if self.launch_restart_wanted(id, token) {
            tracing::info!(launch = %id, "the session's process stopped for its restart");
        }
    }

    /// `/compact`'s `-p` step is about to run for restart `token` of launch `id`: whether
    /// the restart is still wanted. From now its timer waits for the step.
    pub fn launch_restart_compacting(&mut self, id: &str, token: &str) -> bool {
        if !self.launch_restart_wanted(id, token) {
            return false;
        }
        // Still the launch's session, connected.
        let sid = self.launches[id].rec.session_id.clone().unwrap_or_default();
        let owned = self.sessions.get(&sid).is_some_and(|s| {
            s.rec.status == SessionStatus::Active
                && s.rec.rc
                && s.launch.as_ref().is_some_and(|r| r.id == id)
        });
        if !owned {
            return false;
        }
        if let Some(r) = self.launches.get_mut(id).and_then(|l| l.restart.as_mut()) {
            r.compacting = true;
        }
        true
    }

    /// `/compact`'s `-p` step of restart `token` of launch `id` ended: devices are told how
    /// it went (whatever became of the restart: the conversation was compacted or not). The
    /// restart goes on with the resume either way.
    pub fn launch_restart_compacted(
        &mut self,
        id: &str,
        token: &str,
        result: Result<Option<(u64, u64)>, Text>,
    ) {
        let Some(l) = self.launches.get_mut(id) else {
            return;
        };
        // Withdrawn meanwhile (End, rc off, its timeout): that is what devices were told.
        let Some(r) = l.restart.as_mut().filter(|r| r.token == token) else {
            return;
        };
        r.compacting = false;
        r.compacted_at = Some(now_ms());
        let sid = l.rec.session_id.clone().unwrap_or_default();
        let notice = match result {
            Ok(Some((before, after))) => (
                NoticeLevel::Info,
                "command.compacted",
                Text::compacted(before, after),
            ),
            Ok(None) => (
                NoticeLevel::Info,
                "command.compacted",
                Text::compacted_plain(),
            ),
            Err(why) => {
                let why = self.masked_text(&why);
                tracing::warn!(sid, launch = %id, %why, "compaction failed");
                (
                    NoticeLevel::Warn,
                    "command.failed",
                    Text::command_failed("compact", &why),
                )
            }
        };
        self.emit(
            &sid,
            EventBody::notice(notice.0, notice.1, notice.2, Some(id.to_owned())),
        );
        self.commit();
    }

    /// `claude --bg --resume` resumed the session: its marked prompt binds it back (it may
    /// have already). A launch ended meanwhile stops it.
    pub fn launch_restart_resumed(&mut self, id: &str, token: &str) {
        if self.launch_restart_wanted(id, token) {
            if let Some(r) = self.launches.get_mut(id).and_then(|l| l.restart.as_mut()) {
                r.resumed = true;
            }
        } else if let Some(l) = self.launches.get_mut(id) {
            if l.withdrawn.as_deref() == Some(token) {
                l.withdrawn = None;
                self.stop_launch(id);
            } else if l.rec.state != LaunchState::Bound {
                self.stop_launch(id);
            }
        }
        self.commit();
    }

    pub fn launch_restart_failed(
        &mut self,
        id: &str,
        token: &str,
        reason: Text,
        stopped: bool,
        resumed: bool,
    ) {
        let reason = self.masked_text(&reason);
        self.fail_restart(id, token, reason, stopped, resumed);
        self.commit();
    }

    /// Right before a `claude stop` of restart `token` of launch `id`: whether the session's
    /// process may still be stopped. A wake needs the session to still need it, no turn
    /// since it began, the settings still allowed, and `activity` (what `claude agents`
    /// says now) idle; a restart with new settings, the session still idle. If not, the
    /// restart ends here (a wake no longer needed, quietly; otherwise devices are told why).
    pub fn launch_restart_may_stop(
        &mut self,
        id: &str,
        token: &str,
        activity: Option<Activity>,
    ) -> bool {
        let ok = self.restart_may_stop(id, token, activity);
        self.commit();
        // A wake not stored can't be told after a restart of the daemon.
        ok && !self.store_failed
    }

    fn restart_may_stop(&mut self, id: &str, token: &str, activity: Option<Activity>) -> bool {
        if !self.launch_restart_wanted(id, token) {
            self.fail_restart(id, token, Text::restart_withdrawn(), false, false);
            return false;
        }
        let l = &self.launches[id];
        let Some(r) = l.restart.as_ref() else {
            return false;
        };
        let (wake, compact, turn_gen, settings) =
            (r.wake, r.compact.is_some(), r.turn_gen, r.settings.clone());
        let sid = l.rec.session_id.clone().unwrap_or_default();
        let Some(s) = self.sessions.get(&sid) else {
            self.fail_restart(id, token, Text::restart_withdrawn(), false, false);
            return false;
        };
        let moved = s.rec.turn_gen != turn_gen;
        let stopping = r.stopping;
        let why = if wake {
            // A try after a failed `claude stop`, with a turn since: devices are told.
            if moved && stopping {
                self.fail_restart(id, token, Text::claude_turn_running(), false, false);
                return false;
            }
            if moved || self.claude_wake_fits(&sid, true).as_deref() != Some(id) {
                self.drop_wake(id);
                tracing::info!(sid, launch = %id, "a Claude session no longer needs a wake");
                return false;
            }
            match activity {
                // Stopped: what a restart of the daemon left, or Claude Code retired; the
                // wake resumes it.
                Some(Activity::Idle | Activity::Stopped) => {
                    settings::check(Agent::Claude, &settings, self.cfg.allow_unsafe_modes, &[])
                        .err()
                }
                Some(Activity::Blocked) => Some(Text::claude_may_be_asking()),
                Some(Activity::Busy | Activity::Parked) => Some(Text::claude_turn_running()),
                Some(Activity::AtMac) => Some(Text::claude_open_at_mac()),
                Some(Activity::Unknown(why)) => {
                    tracing::warn!(sid, launch = %id, %why, "can't tell whether a Claude session is idle");
                    Some(Text::claude_state_unknown())
                }
                None => Some(Text::claude_state_unknown()),
            }
        } else if compact {
            // `/compact`: idle as the daemon sees it, with nothing left running in the
            // background, and as Claude Code itself shows it: done, or parked in the `Stop`
            // hook the daemon holds.
            if moved
                || s.turn_active()
                || s.rec.turn == TurnState::Stopping
                || s.rec.stop_requested
                || !s.approvals.is_empty()
            {
                Some(Text::claude_turn_running())
            } else if !s.background.is_empty() {
                Some(Text::claude_background_running())
            } else {
                match activity {
                    Some(Activity::Idle) => None,
                    Some(Activity::Parked) if s.waiter.is_some() => None,
                    // Not by a stop of this restart's (none of them stopped the process,
                    // or it wouldn't be checked again): outside denrei. That one isn't
                    // resumed.
                    Some(Activity::Stopped) => Some(Text::claude_stopped_elsewhere()),
                    Some(Activity::Busy | Activity::Parked) => Some(Text::claude_turn_running()),
                    Some(Activity::Blocked) => Some(Text::claude_may_be_asking()),
                    Some(Activity::AtMac) => Some(Text::claude_open_at_mac()),
                    Some(Activity::Unknown(why)) => {
                        tracing::warn!(sid, launch = %id, %why, "can't tell whether a Claude session is idle");
                        Some(Text::claude_state_unknown())
                    }
                    None => Some(Text::claude_state_unknown()),
                }
                .or_else(|| {
                    settings::check(Agent::Claude, &settings, self.cfg.allow_unsafe_modes, &[])
                        .err()
                })
            }
        } else if moved
            || s.turn_active()
            || s.rec.turn == TurnState::Stopping
            || s.rec.stop_requested
            || !s.approvals.is_empty()
        {
            Some(Text::claude_turn_running())
        } else {
            None
        };
        if let Some(why) = why {
            self.fail_restart(id, token, why, false, false);
            return false;
        }
        let l = self.launches.get_mut(id).expect("wanted");
        if let Some(r) = l.restart.as_mut() {
            r.stopping = true;
            r.own_stop = true;
        }
        // Stored with the new secret: a restart of the daemon from now on keeps the session
        // connected, and lets what is resumed bind back. For new settings or `/compact`, it
        // stops what may have been resumed and sets the session rc off; before this, it
        // leaves the session running.
        if wake {
            l.rec.waking = true;
        } else {
            l.rec.restart_stopping = true;
        }
        self.ops.push(StoreOp::Launch(Box::new(l.rec.clone())));
        tracing::info!(sid, launch = %id, wake, "stopping a Claude session's process to restart it");
        true
    }

    /// The 2 minutes of restart `token` of launch `id` are up, or the watch of the check
    /// turn after it bound the session back. Returns when to check again.
    pub fn launch_restart_timeout(&mut self, id: &str, token: &str) -> Option<std::time::Duration> {
        let next = self.restart_timeout(id, token);
        self.commit();
        next
    }

    fn restart_timeout(&mut self, id: &str, token: &str) -> Option<std::time::Duration> {
        if self.launch_restart_wanted(id, token) {
            let r = self.launches[id].restart.as_ref().expect("wanted");
            // `/compact`'s `-p` step may take long: the 2 minutes start once it is done.
            if r.compacting {
                return Some(COMPACT_RECHECK);
            }
            if let Some(at) = r.compacted_at {
                let age = now_ms().saturating_sub(at).max(0) as u64;
                let limit = launch::BIND_TIMEOUT.as_millis() as u64;
                if age < limit {
                    return Some(std::time::Duration::from_millis(limit - age));
                }
            }
            let (resumed, stopping) = (r.resumed, r.stopping);
            if resumed {
                // The runner is done: what it resumed is stopped now.
                self.fail_restart(id, token, Text::restart_timeout(), true, true);
            } else if !stopping {
                // Its stop never ran: the session is as it was.
                self.fail_restart(id, token, Text::restart_timeout(), false, false);
            } else {
                // The stop or the resume may still run: whatever it resumes is stopped once
                // the runner reports, never before.
                self.withdraw_restart(id, token, Text::restart_timeout());
            }
            return None;
        }
        let l = self.launches.get_mut(id)?;
        let w = l.rebound_watch.as_ref().filter(|w| w.wake == token)?;
        let age = now_ms().saturating_sub(w.at).max(0) as u64;
        let limit = launch::WAKE_TIMEOUT.as_millis() as u64;
        if age < limit {
            return Some(std::time::Duration::from_millis(limit - age));
        }
        let turn_gen = w.turn_gen;
        l.rebound_watch = None;
        let sid = l.rec.session_id.clone()?;
        if self
            .sessions
            .get(&sid)
            .is_some_and(|s| s.rec.turn_gen == turn_gen && s.rec.rc)
        {
            // Its check turn never showed running: over. After a restart with new settings
            // the next instruction wakes the session; after a wake, waking it again would
            // likely be in vain.
            tracing::warn!(sid, launch = %id, "a restarted session's check turn didn't run");
            let l = self.launches.get_mut(id).expect("watched");
            if std::mem::take(&mut l.wake_unproven) {
                l.wake_fruitless = true;
            }
            if std::mem::take(&mut l.rec.waking) {
                self.ops.push(StoreOp::Launch(Box::new(l.rec.clone())));
            }
            self.settle_exec_turn(&sid);
            let hint = self.claude_hint(id);
            self.emit(
                &sid,
                EventBody::notice(
                    NoticeLevel::Warn,
                    "launch.wake_failed",
                    Text::claude_not_resumed(&Text::turn_not_run(), &hint),
                    Some(id.to_owned()),
                ),
            );
        }
        None
    }

    /// The wake of launch `id` is no longer needed: dropped, without a notice. What a wake
    /// left by a restart of the daemon stored stays.
    fn drop_wake(&mut self, id: &str) {
        let Some(l) = self.launches.get_mut(id) else {
            return;
        };
        l.restart = None;
        let left = l.wake_left;
        if std::mem::replace(&mut l.rec.waking, left) != left {
            self.ops.push(StoreOp::Launch(Box::new(l.rec.clone())));
        }
    }

    /// Restart `token` of launch `id` is given up while its stop or resume may still run:
    /// the session goes rc off, and the runner's report of what it resumed (if anything)
    /// stops that.
    fn withdraw_restart(&mut self, id: &str, token: &str, why: Text) {
        let Some(l) = self.launches.get_mut(id) else {
            return;
        };
        let r = l.restart.take();
        let wake = r.as_ref().is_some_and(|r| r.wake);
        let compact = r.as_ref().is_some_and(|r| r.compact.is_some());
        l.rec.restarting = false;
        l.rec.restart_reason = None;
        l.rec.restart_stopping = false;
        l.rec.waking = false;
        l.withdrawn = Some(token.to_owned());
        l.withdrawn_stop = !l.rec.stop_pending;
        l.rec.stop_pending = true;
        let sid = l.rec.session_id.clone().unwrap_or_default();
        tracing::warn!(launch = %id, %why, wake, "a restart of a launched session was given up");
        self.launch_changed(id);
        self.restart_stopped_notice(id, &sid, &why, wake, compact);
        self.rc_off(
            &sid,
            Origin::Pc,
            if wake || compact {
                Text::resume_failed()
            } else {
                Text::restart_failed()
            },
        );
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
    fn claude_run_done(&self, id: &str) {
        self.with(|e| e.launch_claude_run_done(id));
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
    fn start_failed(&self, id: &str, reason: Text, short_id: Option<String>) {
        self.with(|e| e.launch_start_failed(id, reason, short_id));
    }
    fn exec_exited(&self, id: &str, reason: Option<Text>) {
        self.with(|e| e.launch_exec_exited(id, reason));
    }
    fn bind_timeout(&self, id: &str) {
        self.with(|e| e.launch_bind_timeout(id));
    }
    fn wake_failed(&self, id: &str, wake: &str, reason: Text) {
        self.with(|e| e.launch_wake_failed(id, wake, reason));
    }
    fn settings_taken(&self, id: &str, wake: &str) {
        self.with(|e| e.launch_settings_taken(id, wake));
    }
    fn mode_sending(&self, id: &str, wake: &str) {
        self.with(|e| e.launch_mode_sending(id, wake));
    }
    fn mode_not_taken(&self, id: &str, wake: &str) {
        self.with(|e| e.launch_mode_not_taken(id, wake));
    }
    fn wake_timeout(&self, id: &str, wake: &str) -> Option<std::time::Duration> {
        let mut e = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if e.stopped {
            return None;
        }
        e.launch_wake_timeout(id, wake)
    }
    fn stop_failed(&self, id: &str, reason: Text) {
        self.with(|e| e.launch_stop_failed(id, reason));
    }
    fn restart_wanted(&self, id: &str, token: &str) -> bool {
        let e = self.0.lock().unwrap_or_else(|e| e.into_inner());
        !e.stopped && e.launch_restart_wanted(id, token)
    }
    fn restart_stopped(&self, id: &str, token: &str) {
        self.with(|e| e.launch_restart_stopped(id, token));
    }
    fn restart_stop_retried(&self, id: &str, token: &str) {
        self.with(|e| e.launch_restart_stop_retried(id, token));
    }
    fn restart_resumed(&self, id: &str, token: &str) {
        self.with(|e| e.launch_restart_resumed(id, token));
    }
    fn restart_failed(&self, id: &str, token: &str, reason: Text, stopped: bool, resumed: bool) {
        self.with(|e| e.launch_restart_failed(id, token, reason, stopped, resumed));
    }
    fn restart_may_stop(&self, id: &str, token: &str, activity: Option<Activity>) -> bool {
        let mut e = self.0.lock().unwrap_or_else(|e| e.into_inner());
        // A daemon shutting down stops nothing more.
        !e.stopped && e.launch_restart_may_stop(id, token, activity)
    }
    fn restart_timeout(&self, id: &str, token: &str) -> Option<std::time::Duration> {
        let mut e = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if e.stopped {
            return None;
        }
        e.launch_restart_timeout(id, token)
    }
    fn restart_compacting(&self, id: &str, token: &str) -> bool {
        let mut e = self.0.lock().unwrap_or_else(|e| e.into_inner());
        !e.stopped && e.launch_restart_compacting(id, token)
    }
    fn restart_compacted(&self, id: &str, token: &str, result: Result<Option<(u64, u64)>, Text>) {
        self.with(|e| e.launch_restart_compacted(id, token, result));
    }
    fn command_output(
        &self,
        sid: &str,
        command_id: &str,
        name: &str,
        args: &str,
        result: Result<crate::launch::slash::Output, Text>,
    ) {
        self.with(|e| e.command_output(sid, command_id, name, args, result));
    }
    fn codex_compact_wanted(&self, id: &str, token: &str) -> bool {
        let e = self.0.lock().unwrap_or_else(|e| e.into_inner());
        !e.stopped && e.codex_compact_wanted(id, token)
    }
    fn codex_compacted(&self, id: &str, token: &str, result: Result<(), Text>) {
        self.with(|e| e.launch_codex_compacted(id, token, result));
    }
    fn gone_check(&self, id: &str) -> Option<(String, String)> {
        let mut e = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if e.stopped {
            return None;
        }
        e.launch_gone_check(id)
    }
    fn gone_check_stands(&self, id: &str, token: &str) -> bool {
        let e = self.0.lock().unwrap_or_else(|e| e.into_inner());
        !e.stopped && e.launch_gone_check_stands(id, token)
    }
    fn claude_gone(&self, id: &str, token: &str) -> bool {
        let mut e = self.0.lock().unwrap_or_else(|e| e.into_inner());
        !e.stopped && e.launch_claude_gone(id, token)
    }
    fn claude_gone_settled(&self, id: &str, token: &str) {
        self.with(|e| e.launch_claude_gone_settled(id, token));
    }
}
