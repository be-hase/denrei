//! Launches from devices (docs/spec/02-agent-adapters.md#launching-sessions-from-a-device):
//! `launch.candidates`, `launch.start` and `session.end`, binding a launch by the marker of
//! its first prompt, Codex and Claude Code wakes, and restart recovery. The agents' commands
//! themselves run in `launch::Runner`, which reports back through `Reporter`.

use std::sync::{Arc, Mutex};

use denrei_proto::Text;
use denrei_proto::{LaunchInfo, LaunchRef, LaunchSettings, LaunchState};

use super::*;
use crate::launch::{self, Action, Leftover, Marker, settings};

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
    /// Claude Code, owned (`rec.owned`): where the conversation is (in memory: a restart
    /// of the daemon releases it).
    pub held: super::Held,
    /// The latest process started for it, numbered (`crate::owned::Spawn::run`).
    pub run: u64,
    /// The number of the first process started for it: those from `first_run` to `run` are
    /// its own.
    pub first_run: u64,
    /// While `held` is `Releasing`: where the conversation goes once the process is gone
    /// (`Released`, or `Mac` when it was opened there meanwhile).
    pub releasing_to: super::Held,
    /// A device asked for the release (`session.release`): it is told when it is done.
    pub release_asked: bool,
    /// The last run whose process started (answered `initialize`): a turn the session
    /// shows is that run's, so it is the current run's only when this is `run`.
    pub ready_run: u64,
    /// Its process's pid, while it runs.
    pub pid: Option<u32>,
    /// Claude Code, owned: the number of the latest settings change asked of its processes,
    /// the latest that changed each setting (`crate::owned::Setting::index`), and whether
    /// Claude Code refused that one (a change it took after is what it runs with then).
    pub settings_seq: u64,
    pub setting_seqs: [u64; 3],
    pub setting_refused: [bool; 3],
    /// Claude Code, owned: by setting, the latest change asked of the current process, and
    /// the latest it answered; while one is unanswered, what the process reports of the
    /// setting may be from before it.
    pub setting_sent: [u64; 3],
    /// Claude Code, owned, loaded at a restart: where its conversation is isn't known yet
    /// (a terminal may have it open), so it isn't shown free until the watcher (or the check
    /// before a start) has looked.
    pub unscanned: bool,
    /// Claude Code, owned: the run whose process `rec.exec_pid` is, gone once it reports its
    /// end, whatever runs after it.
    pub exec_run: u64,
    pub setting_answered: [u64; 3],
    /// Claude Code, owned: the instructions taken for its processes and not yet known to be
    /// written to their input, each delivered once it is (a later one may be taken first),
    /// by the run they were given to: kept until that run's driver has accounted for its
    /// writes, even once the next run has started.
    pub unacked: std::collections::HashMap<String, u64>,
    /// `session.release` asked during a turn: the process goes when it ends.
    pub release_after_turn: bool,
    /// Opened at the Mac during a turn: the process goes when it ends.
    pub mac_open: bool,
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

/// The command that opens the launch's conversation at the Mac. Not given for an owned one
/// while the daemon holds it (`held`): one opened at the Mac then would run beside the
/// daemon's process, so an app that shows the hint as it comes (one that doesn't know
/// `held`) offers nothing until the daemon let go of it.
fn attach_hint(rec: &LaunchRec, held: super::Held) -> Option<String> {
    // Never while it is open at the Mac already: following the command again would fork it.
    if rec.owned && held != super::Held::Released {
        return None;
    }
    let id = rec.session_id.as_deref()?.split_once(':')?.1;
    Some(match rec.agent {
        // Print-mode conversations aren't in `claude --resume`'s picker: named by id.
        Agent::Claude if rec.owned => format!("claude --resume {id}"),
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

fn info(rec: &LaunchRec, held: super::Held) -> LaunchInfo {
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
        attach_hint: attach_hint(rec, held),
        command_id: Some(rec.command_id.clone()),
        settings: rec.settings.clone(),
    }
}

/// What a launched session's summary says of its launch.
pub(super) fn launch_ref(rec: &LaunchRec, held: super::Held) -> LaunchRef {
    LaunchRef {
        id: rec.id.clone(),
        attach_hint: attach_hint(rec, held),
        settings: rec.settings.clone(),
        restarting: rec.restarting,
        restart_reason: rec.restart_reason.clone().filter(|_| rec.restarting),
        held: rec.owned.then(|| held.as_str().to_owned()),
    }
}

impl Launch {
    /// Where its conversation is, as devices are shown it: one not looked for since a
    /// restart isn't shown free (no command for the Mac) until it has been.
    pub(super) fn shown_held(&self) -> super::Held {
        if self.rec.owned && self.unscanned && self.held == super::Held::Released {
            super::Held::Releasing
        } else {
            self.held
        }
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
        settings_wake: None,
        mode_unknown_was: None,
        codex_compact: None,
        settings_turn: None,
        held: super::Held::Released,
        run: 0,
        first_run: 0,
        releasing_to: super::Held::Released,
        release_asked: false,
        ready_run: 0,
        pid: None,
        settings_seq: 0,
        setting_seqs: [0; 3],
        setting_refused: [false; 3],
        setting_sent: [0; 3],
        unscanned: false,
        exec_run: 0,
        setting_answered: [0; 3],
        unacked: Default::default(),
        release_after_turn: false,
        mac_open: false,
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
        self.launch_actions.push(a);
    }

    /// Stops what launch `id` started, and keeps that to do until the runner reports it
    /// done (a restart tries again).
    fn stop_launch(&mut self, id: &str) {
        let Some(l) = self.launches.get_mut(id) else {
            return;
        };
        // Claude Code: the daemon's own process goes.
        if l.rec.owned {
            self.owned_stop(id);
            return;
        }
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
        if l.rec.agent != Agent::Codex {
            return;
        }
        l.rec.stop_pending = true;
        l.stop_failed = false;
        self.act(Action::Stop { id: id.to_owned() });
    }

    /// Stores launch `id` and tells devices.
    pub(super) fn launch_changed(&mut self, id: &str) {
        let Some(l) = self.launches.get_mut(id) else {
            return;
        };
        l.rec.updated_at = now_ms();
        // The instruction isn't kept once it can't be queued any more.
        if !matches!(l.rec.state, LaunchState::Starting | LaunchState::Bound) {
            l.rec.prompt.clear();
        }
        let rec = l.rec.clone();
        let held = l.shown_held();
        let r = launch_ref(&rec, held);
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
        self.emit("", EventBody::LaunchUpdated(info(&rec, held)));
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
                let mut i = info(&l.rec, l.shown_held());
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
        if l.rec.state != LaunchState::Bound {
            return;
        }
        self.owned_stop(&id);
        let l = self.launches.get_mut(&id).expect("checked");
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
            l.unscanned = l.rec.owned;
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
            } else {
                // Claude Code: nothing is left to stop. Its processes ended with the daemon
                // (or ran as background sessions of an earlier version, which are left as
                // they are).
                l.rec.stop_pending = false;
                l.rec.restarting = false;
                l.rec.restart_reason = None;
            }
            let orphaned = rec.state == LaunchState::Bound
                && !rec
                    .session_id
                    .as_ref()
                    .is_some_and(|sid| self.sessions.contains_key(sid));
            match rec.state {
                // Its session was purged before the launch was ended (a crash between).
                LaunchState::Bound if orphaned => {
                    let l = self.launches.get_mut(id).expect("listed");
                    l.rec.state = LaunchState::Ended;
                    l.rec.reason = Some(Text::session_closed());
                    if rec.owned {
                        self.owned_leftover(id);
                    }
                    self.launch_changed(id);
                }
                LaunchState::Starting => {
                    let l = self.launches.get_mut(id).expect("listed");
                    l.rec.state = LaunchState::Failed;
                    l.rec.reason = Some(Text::daemon_restarted());
                    self.launch_changed(id);
                }
                // Claude Code: a conversation the daemon ran goes on at the next instruction.
                LaunchState::Bound if rec.owned => {
                    let r = launch_ref(&rec, self.launches[id].shown_held());
                    if let Some(sid) = &rec.session_id
                        && let Some(s) = self.sessions.get_mut(sid)
                    {
                        s.launch = Some(r);
                        let epoch = s.rec.rc_epoch;
                        self.launches.get_mut(id).expect("listed").bind_epoch = epoch;
                    }
                    self.recover_owned(id);
                }
                // Claude Code: a launch that ran as a `claude --bg` session. The daemon no
                // longer drives it: it ends, and its session goes rc off (its process is left
                // running at the Mac). Resuming the conversation runs it the daemon's way.
                LaunchState::Bound if rec.agent == Agent::Claude => {
                    let l = self.launches.get_mut(id).expect("listed");
                    l.rec.state = LaunchState::Ended;
                    l.rec.reason = Some(Text::ran_in_background());
                    if let Some(sid) = &rec.session_id
                        && let Some(s) = self.sessions.get_mut(sid)
                    {
                        s.launch = Some(launch_ref(&rec, super::Held::Released));
                        s.rec.synced = true;
                        s.rec.check_turn = false;
                    }
                    self.launch_changed(id);
                    if let Some(sid) = &rec.session_id {
                        self.rc_off(sid, Origin::Pc, Text::ran_in_background());
                    }
                }
                LaunchState::Bound => {
                    // Codex: a compaction can't be finished across this restart.
                    let compacting =
                        rec.restarting && rec.restart_reason.as_deref() == Some("compact");
                    let l = self.launches.get_mut(id).expect("listed");
                    l.rec.restarting = false;
                    l.rec.restart_reason = None;
                    let r = launch_ref(&l.rec, l.held);
                    if let Some(sid) = &rec.session_id
                        && let Some(s) = self.sessions.get_mut(sid)
                    {
                        s.launch = Some(r);
                        // A later rc on at the PC is a new epoch, which a leftover's end
                        // leaves alone.
                        l.bind_epoch = s.rec.rc_epoch;
                    }
                    if compacting && let Some(sid) = &rec.session_id {
                        let why = Text::daemon_restarted();
                        self.emit(
                            sid,
                            EventBody::notice(
                                NoticeLevel::Warn,
                                "command.failed",
                                Text::command_failed("compact", &why),
                                Some(id.clone()),
                            ),
                        );
                    }
                }
                // Claude Code: an ended launch whose process may have outlived the daemon (it
                // was killed during an End): ended now, or the conversation stays held.
                _ if rec.owned && rec.exec_pid.is_some() => {
                    self.owned_leftover(id);
                    if let Some(sid) = &rec.session_id
                        && let Some(s) = self.sessions.get_mut(sid)
                        && s.launch.is_none()
                    {
                        s.launch = Some(launch_ref(&rec, self.launches[id].shown_held()));
                    }
                }
                // Ended, with what it started still to stop: an End of its session tries
                // again.
                _ if self.launches[id].rec.stop_pending => {
                    if let Some(sid) = &rec.session_id
                        && let Some(s) = self.sessions.get_mut(sid)
                        && s.launch.is_none()
                    {
                        s.launch = Some(launch_ref(&rec, super::Held::Released));
                    }
                }
                _ => {}
            }
            let rec = self.launches[id].rec.clone();
            self.ops.push(StoreOp::Launch(Box::new(rec)));
        }
        self.owned_hold_for_leftovers();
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
        // A wake's turn not yet shown running stays under its timeout (`woke`).
        let Some(l) = self.launches.get_mut(&id) else {
            return;
        };
        l.wake = None;
        // Codex's compaction goes on at Codex; only the wait for it ends.
        if l.codex_compact.take().is_some() {
            l.rec.restarting = false;
            l.rec.restart_reason = None;
            self.launch_changed(&id);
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
        chosen: LaunchSettings,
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
        if let Some(conv) = resume {
            match self.resume_check(agent, conv, worktree, &reads) {
                Ok(dir) => cwd = dir,
                Err((code, why)) => return err(id, code, why),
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
            restart_reason: None,
            resume: resume.map(str::to_owned),
            owned: agent == Agent::Claude,
            // A resumed conversation has begun already.
            owned_started: resume.is_some(),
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
        // Claude Code: the daemon runs the conversation itself.
        if agent == Agent::Claude {
            // A new conversation is named after its first instruction; a resumed one keeps
            // its name. Masked, then cut: Claude Code reports the name back as the
            // session's title, and a cut inside a secret would leave a start the masker no
            // longer matches.
            let launch_name =
                || launch::history::launch_title(&self.redactor.text(prompt.unwrap_or("")), &cwd);
            let title = match resume {
                None => launch_name(),
                Some(conv) => reads
                    .resume_title
                    .as_deref()
                    .and_then(|t| launch::history::clean_title(&self.redactor.text(t)))
                    .or_else(|| {
                        self.sessions
                            .get(&format!("claude:{conv}"))
                            .and_then(|s| s.rec.title.clone())
                    })
                    .unwrap_or_else(launch_name),
            };
            self.owned_launch_start(&launch_id, title);
            tracing::info!(launch = %launch_id, agent = agent.as_str(), "launch started");
            let mut r = CommandResult::ok(id, Some(Text::starting()));
            r.data = Some(json!({"launch": launch_id}));
            return r;
        }
        let secret = launch::Secret(self.launches[&launch_id].rec.secret.clone());
        self.act(Action::Start {
            id: launch_id.clone(),
            secret,
            agent,
            cwd,
            worktree,
            sandbox_flag: launch::settings::codex_sandbox_flag(
                &chosen,
                reads.sandbox_mode.as_deref(),
            ),
            settings: chosen,
            resume: resume.map(str::to_owned),
        });
        tracing::info!(launch = %launch_id, agent = agent.as_str(), "launch started");
        let mut r = CommandResult::ok(id, Some(Text::starting()));
        r.data = Some(json!({"launch": launch_id}));
        r
    }

    /// Whether launch.start may resume conversation `conv` of `agent`: where it goes on.
    /// Refused while it may run: open in denrei (rc on, a launch of it starting or running,
    /// or its stop still to do), or, for Claude Code, anything `claude agents` lists of it
    /// that may run (a Codex thread is checked on Codex's local app-server as it starts).
    fn resume_check(
        &self,
        agent: Agent,
        conv: &str,
        worktree: bool,
        reads: &launch::Reads,
    ) -> Result<String, (&'static str, Text)> {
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
        if agent == Agent::Claude {
            let Some(Some(out)) = &reads.agents else {
                return Err(("unavailable", Text::history_unreadable()));
            };
            match launch::agents::in_use(out, conv, reads.service_gone) {
                Some(false) => {}
                Some(true) => return Err(("busy", Text::resume_running())),
                None => return Err(("unavailable", Text::history_unreadable())),
            }
        }
        Ok(dir)
    }

    /// Whether conversation `conv` of `agent` is open in denrei: its session is rc on, or a
    /// launch of it (one that resumes it, or one bound to its session, whichever launch the
    /// session now names) is starting or bound, or hasn't finished stopping what it
    /// started. `except`: a launch not counted (the one binding).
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
                        || l.leftover)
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
                let held = self.conversation_held(agent, &p.id, None);
                let elsewhere = agents.as_deref().is_some_and(|out| {
                    launch::agents::in_use(out, &p.id, service_gone) == Some(true)
                });
                // Open in a process the daemon doesn't run: at the Mac.
                let at_mac = self.owned_at_mac(&sid)
                    || (agent == Agent::Claude
                        && elsewhere
                        && !matches!(self.held(&sid), Some(Held::Daemon | Held::Releasing)));
                let running = held || elsewhere;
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
                    at_mac,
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
        if new == l.rec.settings && !l.rec.mode_unknown {
            return CommandResult::ok(id, Some(Text::unchanged()));
        }
        match agent {
            // Applied in place by the process the daemon runs, during a turn too.
            Agent::Claude => self.owned_settings(id, &lid, sid, new),
            Agent::Codex => {
                if let Some(why) = self.launch_busy(&lid, sid, Text::busy_turn()) {
                    return err(id, "busy", why);
                }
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
        if l.codex_compact.is_some() {
            Some(Text::busy_compacting())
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
                let fits = self.launches.get(&id).is_some_and(|l| {
                    l.rec.state == LaunchState::Starting
                        && l.rec.agent == agent
                        && !l.rec.owned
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
        s.launch = Some(launch_ref(&rec, super::Held::Released));
        self.dirty.insert(sid.to_owned());
        self.launches.get_mut(id).expect("checked").bind_epoch = epoch;
        self.launch_changed(id);
        tracing::info!(sid, launch = %id, "launch bound");
        self.queue_launch_prompt(id);
        confirm()
    }

    /// Queues the device's prompt of bound launch `id` in its session, once.
    pub(super) fn queue_launch_prompt(&mut self, id: &str) {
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

    pub fn launch_started(&mut self, id: &str, exec: Option<launch::ExecIdentity>) {
        let Some(l) = self.launches.get_mut(id) else {
            return;
        };
        if let Some(x) = exec {
            l.rec.exec_pid = Some(x.pid);
            l.rec.exec_start = Some(x.start);
            l.rec.exec_path = Some(x.exe);
        }
        let state = l.rec.state;
        self.ops.push(StoreOp::Launch(Box::new(l.rec.clone())));
        // Ended or failed while the command ran: stop what it started.
        if matches!(
            state,
            LaunchState::Cancelled | LaunchState::Failed | LaunchState::Ended
        ) {
            self.stop_launch(id);
        }
        self.commit();
    }

    /// The agent's command failed.
    pub fn launch_start_failed(&mut self, id: &str, reason: Text) {
        let reason = self.masked_text(&reason);
        self.fail_launch(id, reason, false);
        if let Some(l) = self.launches.get_mut(id)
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
            self.act(Action::Stop { id: id.to_owned() });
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
            self.act(Action::Stop { id: id.to_owned() });
        }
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
    fn started(&self, id: &str, exec: Option<launch::ExecIdentity>) {
        self.with(|e| e.launch_started(id, exec));
    }
    fn exec_settled(&self, id: &str, exec: launch::ExecIdentity) {
        self.with(|e| e.launch_exec_settled(id, exec));
    }
    fn start_failed(&self, id: &str, reason: Text) {
        self.with(|e| e.launch_start_failed(id, reason));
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
}
