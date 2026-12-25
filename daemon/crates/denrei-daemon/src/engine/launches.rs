//! Launches from devices (docs/spec/02-agent-adapters.md#launching-sessions-from-a-device):
//! `launch.candidates`, `launch.start` and `session.end`, binding a launch by the marker of
//! its first prompt, Codex and Claude Code wakes, and restart recovery. The agents' commands
//! themselves run in `launch::Runner`, which reports back through `Reporter`.

use std::sync::{Arc, Mutex};

use denrei_proto::Text;
use denrei_proto::{LaunchInfo, LaunchRef, LaunchSettings, LaunchState};

use super::*;
use crate::launch::writers::Elsewhere;
use crate::launch::{self, Action, settings};
use crate::owned::mac::{Doing, MacHold};

pub(super) struct Launch {
    pub rec: LaunchRec,
    /// The device's prompt was queued in the bound session. A Claude launch's is queued
    /// once `claude --bg`'s short id shows the bound session is the one it started.
    pub prompt_queued: bool,
    /// Its device was revoked before the prompt was queued: nothing is queued for it (in
    /// memory; a restart fails a launch still waiting to be confirmed).
    pub prompt_dropped: bool,
    /// The rc epoch the launch was bound in: its prompt is queued only in that one.
    pub bind_epoch: i64,
    /// The repository's Git directory for its directory, read at `launch.start` (a Codex
    /// worktree launch binds in a worktree of it). Not kept across a restart, which fails
    /// launches still starting.
    pub git_dir: Option<std::path::PathBuf>,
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
    /// Owned, resuming a conversation the session hadn't mirrored (one `launch.start`
    /// resumes that the daemon didn't know, or knew by another transcript): the catch-up as
    /// it opens reads the transcript from its start (in memory: after a restart, from where
    /// mirroring stopped, which is the file's end).
    pub catch_up_start: bool,
    /// How many reads of it from its start found nothing (`Engine::at_mac_unread`).
    pub unread_tries: u8,
    /// Claude Code: the model its last reply came from, as devices are told (in memory).
    pub model: Option<String>,
    /// The effort it runs with, as its process or thread said, and a Codex thread's mode.
    pub effort: Option<String>,
    pub mode: Option<String>,
    /// ...the model, which is to be looked for in the transcript (`Engine::models_wanted`), with how many
    /// reads left for it: after a restart, for a conversation gone on with, and after a catch-up.
    pub model_reads: u8,
    /// The run a catch-up was applied for: where reading goes on is where it stopped.
    pub caught_up_run: u64,
    /// Opened at the Mac during a turn: the process goes when it ends.
    pub mac_open: bool,
    /// Claude Code, owned: who has the conversation at the Mac, while somebody does.
    pub mac: Option<MacHold>,
    /// Claude Code, owned: the terminal that has it is being closed for a device
    /// (`Engine::take_over_now`).
    pub closing: bool,
    /// ...or is to be once it is idle: its name (`MacHold::name`).
    pub close_when_idle: Option<String>,
    /// The device that asked for either, by its name.
    pub close_for: String,
    /// ...and by who it is (`Engine::owner_of`), while it may still have it closed: `None` once
    /// it was revoked (`Engine::withdraw_take_overs_of`).
    pub close_by: Option<String>,
    /// The one closed last, by its name, and when: opened there again right after, devices are
    /// told.
    pub closed: Option<(String, Instant)>,
    /// Claude Code, owned: what its last process knew of the conversation as it ended, until
    /// somebody else says something in it (`crate::owned::look_back`; in memory).
    pub knew: Option<transcript::Knows>,
    /// It resumes a conversation a terminal has, and hasn't opened it yet: opened once the
    /// terminal is closed, also with nothing queued.
    pub opens_once_free: bool,
    /// Codex: another Codex than the one denrei shares has the thread, as last looked for or as
    /// Codex said. Nothing can be sent to it meanwhile.
    pub elsewhere: Option<Elsewhere>,
    /// Codex: the thread is archived, as was seen while the daemon hadn't it open.
    pub archived: bool,
    /// Codex: the thread it is started as a copy of.
    pub copy_of: Option<String>,
    /// Codex, being ended (`LaunchRec::stop_pending`): who asked.
    pub end_by: Origin,
    /// Codex: devices were told that ending it failed, or it was still to do at a restart:
    /// they are told once it worked.
    pub end_owed: bool,
}

/// The command that opens the launch's conversation at the Mac. Not given for an owned one
/// while the daemon holds it (`held`): one opened at the Mac then would run beside the
/// daemon's process, so an app that shows the hint as it comes (one that doesn't know
/// `held`) offers nothing until the daemon let go of it.
fn attach_hint(rec: &LaunchRec, held: super::Held) -> Option<String> {
    // Never while it is open at the Mac already: following the command again would fork it.
    // A Codex thread is shared with a terminal at the Mac (on Codex's app-server), so its
    // command is always given.
    if rec.owned && rec.agent == Agent::Claude && held != super::Held::Released {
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

/// What a launched session's summary says of who has its conversation at the Mac, while it is
/// held there.
pub(super) fn at_mac(hold: Option<&MacHold>) -> Option<denrei_proto::AtMac> {
    let h = hold?;
    let name = h.name();
    Some(denrei_proto::AtMac {
        place: h.place.as_str().to_owned(),
        state: h.doing.as_str().to_owned(),
        since: h.since,
        take_over: name.is_some(),
        hold: name,
        remote: h.remote,
        scheduled: h.scheduled,
        ..Default::default()
    })
}

/// What a Codex session's summary, or a past conversation, says of the other Codex that has
/// its thread.
pub(super) fn codex_elsewhere(e: &Elsewhere) -> denrei_proto::AtMac {
    let place = if e.app.is_some() {
        "codex_app"
    } else {
        "codex"
    };
    let state = match e.busy {
        Some(true) => "busy",
        Some(false) => "idle",
        None => "unknown",
    };
    denrei_proto::AtMac {
        place: place.to_owned(),
        state: state.to_owned(),
        app: e.app.clone(),
        copy: true,
        ..Default::default()
    }
}

/// The refusal `why` of a take-over: `data` says what has the conversation at the Mac now.
pub(super) fn not_taken_over(
    id: &str,
    code: &str,
    why: Text,
    hold: Option<&MacHold>,
) -> CommandResult {
    let mut r = err(id, code, why);
    r.data = at_mac(hold).map(|mac| json!({"mac": mac}));
    r
}

/// Why a conversation isn't resumed: the code, the text, and what has it at the Mac.
type NotResumed = (&'static str, Text, Option<Box<MacHold>>);

/// Whether the terminal that has a conversation (`hold`) can be closed for a device that saw it
/// as `t` says, if not why.
pub(super) fn take_over_check(
    hold: &MacHold,
    t: &denrei_proto::TakeOver,
) -> Result<(), (&'static str, Text)> {
    match hold.name() {
        _ if hold.doing == Doing::Suspended => Err(("busy", Text::mac_suspended())),
        None => Err(("not_allowed", Text::mac_not_closable())),
        Some(name) if name != t.hold => Err(("busy", Text::mac_changed())),
        Some(_) if hold.doing == Doing::Idle || t.interrupt || t.when_idle => Ok(()),
        Some(_) => Err(("busy", Text::mac_working())),
    }
}

fn info(rec: &LaunchRec, held: super::Held) -> LaunchInfo {
    // One being ended keeps the reason it will have: not told while it is bound.
    let reason = rec
        .reason
        .as_ref()
        .filter(|_| rec.state != LaunchState::Bound);
    LaunchInfo {
        launch: rec.id.clone(),
        agent: rec.agent,
        path: rec.path.clone(),
        worktree: rec.worktree,
        state: rec.state,
        device: rec.device_name.clone(),
        session: rec.session_id.clone(),
        reason: reason.map(|r| r.english().to_owned()),
        detail: reason.and_then(|r| r.detail().cloned()),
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
        // Only a Claude Code conversation is in one place at a time.
        held: (rec.owned && rec.agent == Agent::Claude).then(|| held.as_str().to_owned()),
        mac: None,
        archived: false,
        model: None,
        effort: None,
        mode: None,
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

    /// The other Codex that has the thread, while the daemon hasn't it open itself.
    pub(super) fn elsewhere(&self) -> Option<&Elsewhere> {
        self.elsewhere
            .as_ref()
            .filter(|_| self.held == super::Held::Released)
    }

    /// Codex: the thread is archived, while the daemon hasn't it open itself.
    pub(super) fn archived(&self) -> bool {
        self.archived && self.held == super::Held::Released
    }

    /// What its session's summary says of it.
    pub(super) fn shown_ref(&self) -> LaunchRef {
        let place = self.shown_place();
        // What has it at the Mac has settings of its own.
        let ours = place.mac.is_none() && self.shown_held() != super::Held::Mac;
        LaunchRef {
            model: self.model.clone(),
            effort: self.effort.clone().filter(|_| ours),
            // One chosen is what it runs in.
            mode: (self.rec.settings.mode.clone())
                .or(self.mode.clone())
                .filter(|_| ours),
            ..place
        }
    }

    /// ...but for its model.
    fn shown_place(&self) -> LaunchRef {
        let held = self.shown_held();
        if let Some(e) = self.elsewhere() {
            return LaunchRef {
                mac: Some(Box::new(codex_elsewhere(e))),
                // A terminal can't open it either.
                attach_hint: None,
                ..launch_ref(&self.rec, held)
            };
        }
        if self.archived() {
            return LaunchRef {
                archived: true,
                // Nor does a terminal.
                attach_hint: None,
                ..launch_ref(&self.rec, held)
            };
        }
        let mac = at_mac(self.mac.as_ref().filter(|_| held == super::Held::Mac));
        LaunchRef {
            mac: mac.map(|m| {
                Box::new(denrei_proto::AtMac {
                    when_idle: self.close_when_idle.is_some(),
                    closing: self.closing,
                    ..m
                })
            }),
            ..launch_ref(&self.rec, held)
        }
    }
}

/// A launch as it is first known: started now, or loaded after a restart.
fn new_launch(rec: LaunchRec, prompt_queued: bool) -> Launch {
    Launch {
        rec,
        prompt_queued,
        prompt_dropped: false,
        bind_epoch: 0,
        git_dir: None,
        held: super::Held::Released,
        run: 0,
        first_run: 0,
        releasing_to: super::Held::Released,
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
        catch_up_start: false,
        unread_tries: 0,
        model: None,
        effort: None,
        mode: None,
        model_reads: super::owned::MAX_UNREAD_TRIES,
        caught_up_run: 0,
        mac_open: false,
        mac: None,
        closing: false,
        close_when_idle: None,
        close_for: String::new(),
        close_by: None,
        closed: None,
        knew: None,
        opens_once_free: false,
        elsewhere: None,
        archived: false,
        copy_of: None,
        end_by: Origin::Device,
        end_owed: false,
    }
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

    /// The actions for the runner so far (tests).
    #[cfg(test)]
    pub fn take_launch_actions(&mut self) -> Vec<Action> {
        std::mem::take(&mut self.launch_actions)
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

    /// Stops what launch `id` started: the daemon's own process or thread connection goes.
    /// A launch an earlier version of denrei ran some other way has nothing left to stop.
    fn stop_launch(&mut self, id: &str) {
        let Some(l) = self.launches.get_mut(id) else {
            return;
        };
        if l.rec.owned {
            self.owned_stop(id);
        } else {
            l.rec.stop_pending = false;
        }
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
        let r = l.shown_ref();
        self.ops.push(StoreOp::Launch(Box::new(rec.clone())));
        // Its session's summary says what it runs with.
        if let Some(sid) = rec.session_id.as_deref()
            && let Some(s) = self.sessions.get_mut(sid)
            && s.launch.as_ref().is_some_and(|r| r.id == rec.id)
            && s.launch.as_ref() != Some(&r)
        {
            s.launch = Some(r.clone());
            self.dirty.insert(sid.to_owned());
        }
        let mut told = info(&rec, held);
        if r.mac.is_some() && rec.agent == Agent::Codex {
            told.attach_hint = None;
        }
        self.emit("", EventBody::LaunchUpdated(told));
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
    /// Launch `id` as devices are told of it (tests).
    #[cfg(test)]
    pub fn launch_info(&self, id: &str) -> Option<LaunchInfo> {
        self.launches.get(id).map(|l| info(&l.rec, l.shown_held()))
    }

    /// Who holds launch `id`'s conversation (tests).
    #[cfg(test)]
    pub fn launch_held(&self, id: &str) -> Option<&'static str> {
        self.launches.get(id).map(|l| l.held.as_str())
    }

    pub(super) fn welcome_launches(&self) -> Vec<LaunchInfo> {
        let mut v: Vec<&Launch> = self.launches.values().filter(|l| self.counts(l)).collect();
        v.sort_by_key(|l| l.rec.created_at);
        v.into_iter()
            .map(|l| {
                let mut i = info(&l.rec, l.shown_held());
                if l.elsewhere().is_some() {
                    i.attach_hint = None;
                }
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

    /// docs/spec/03-session-lifecycle.md#daemon-restart, step 4.
    pub(super) fn recover_launches(&mut self) -> anyhow::Result<()> {
        for rec in self.store.load_launches()? {
            let id = rec.id.clone();
            self.launches.insert(id, new_launch(rec, true));
        }
        let ids: Vec<String> = self.launches.keys().cloned().collect();
        let mut settled = Vec::new();
        for id in &ids {
            let l = self.launches.get_mut(id).expect("listed");
            // Where a Claude Code conversation is isn't known until the watcher has looked.
            l.unscanned = l.rec.owned && l.rec.agent == Agent::Claude;
            let rec = l.rec.clone();
            if !rec.owned {
                // Run by an earlier version of denrei (`claude --bg`, `codex exec`): nothing
                // of it is driven any more, so nothing is left to stop. What it started that
                // still runs is left as it is. A `codex exec` may still write its thread
                // without Codex's app-server knowing: known by its pid and start time, it
                // holds the thread until it is gone (`forget_ended_exec`), and is never
                // signalled.
                l.rec.stop_pending = false;
                if rec.agent == Agent::Claude || rec.exec_start.is_none() {
                    l.rec.exec_pid = None;
                    l.rec.exec_start = None;
                    l.rec.exec_path = None;
                }
            }
            l.rec.restarting = false;
            l.rec.restart_reason = None;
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
                // A conversation the daemon ran goes on at the next instruction.
                LaunchState::Bound if rec.owned => {
                    let r = self.launches[id].shown_ref();
                    if let Some(sid) = &rec.session_id
                        && let Some(s) = self.sessions.get_mut(sid)
                    {
                        s.launch = Some(r);
                        let epoch = s.rec.rc_epoch;
                        self.launches.get_mut(id).expect("listed").bind_epoch = epoch;
                    }
                    self.recover_owned(id);
                }
                // A launch an earlier version of denrei ran as a `claude --bg` session or with
                // `codex exec`. The daemon doesn't drive it: it ends, and its session goes rc
                // off. Resuming the conversation runs it the daemon's way.
                LaunchState::Bound => {
                    let why = match rec.agent {
                        Agent::Claude => Text::ran_in_background(),
                        Agent::Codex => Text::ran_with_exec(),
                    };
                    let l = self.launches.get_mut(id).expect("listed");
                    l.rec.state = LaunchState::Ended;
                    l.rec.reason = Some(why.clone());
                    let r = launch_ref(&l.rec, super::Held::Released);
                    if let Some(sid) = &rec.session_id
                        && let Some(s) = self.sessions.get_mut(sid)
                    {
                        s.launch = Some(r);
                        s.rec.synced = true;
                    }
                    self.launch_changed(id);
                    if let Some(sid) = &rec.session_id {
                        self.rc_off(sid, Origin::Pc, why);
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
                        s.launch = Some(self.launches[id].shown_ref());
                    }
                    // One not known well enough to be ended is dealt with already.
                    if let Some(sid) = &rec.session_id {
                        settled.push(sid.clone());
                    }
                }
                _ => {}
            }
            let rec = self.launches[id].rec.clone();
            self.ops.push(StoreOp::Launch(Box::new(rec)));
        }
        self.owned_hold_for_leftovers();
        for sid in settled {
            self.owned_ended_settled(&sid);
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
            self.launch_changed(&id);
        }
    }

    pub(super) fn prune_launches(&mut self, before: i64) {
        // A `codex exec` of an earlier version holds its thread while it may run: its launch
        // is kept until it is known to be gone.
        self.forget_ended_execs(None);
        self.commit();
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
                take_over,
                copy,
                read,
            } => self.launch_start(
                device,
                device_id,
                cmd,
                reads,
                (*agent, path, *worktree, prompt.as_deref(), attachments),
                settings::of(model, effort, mode),
                (resume.as_deref(), take_over.as_ref(), *copy, *read),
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
                keep,
            } => self.launch_settings(cmd, s, settings::of(model, effort, mode), keep),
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
        (resume, take_over, copy, read): (
            Option<&str>,
            Option<&denrei_proto::TakeOver>,
            bool,
            bool,
        ),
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
        if copy && (agent != Agent::Codex || resume.is_none()) {
            let why = Text::plain("only a Codex conversation is copied");
            return err(id, "bad_request", why);
        }
        let written = prompt.is_some_and(|p| !p.trim().is_empty()) || !attachments.is_empty();
        if read && (agent != Agent::Claude || resume.is_none() || written) {
            let why =
                Text::plain("only a Claude Code conversation is opened to be read, with no prompt");
            return err(id, "bad_request", why);
        }
        let mut cwd = candidate.path.clone();
        // What at the Mac has the conversation it resumes, to be closed there for it.
        let mut hold = None;
        if let Some(conv) = resume {
            self.forget_ended_exec(agent, conv);
            match self.resume_check(agent, conv, worktree, &reads, take_over, (copy, read)) {
                Ok((dir, at_mac)) => (cwd, hold) = (dir, at_mac),
                Err((code, why, at_mac)) => {
                    return not_taken_over(id, code, why, at_mac.as_deref());
                }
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
        // The original's session ends as the copy takes its place (`codex_copied`).
        let makes_room = resume
            .filter(|_| copy)
            .is_some_and(|conv| self.copy_replaces(&format!("codex:{conv}")));
        if self.counting() >= self.cfg.max_launched + usize::from(makes_room) {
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
            // Launches have no marker: nothing binds by a secret.
            secret: String::new(),
            attachments: attachments.to_vec(),
            settings_pending: false,
            prev_settings: chosen.clone(),
            mode_unknown: false,
            settings: chosen.clone(),
            restarting: false,
            restart_reason: None,
            // A copy is a conversation of its own.
            resume: resume.filter(|_| !copy).map(str::to_owned),
            // The daemon runs every launched conversation itself.
            owned: true,
            // A resumed Claude Code conversation has begun already. A Codex thread is opened
            // by the daemon only once it has been read idle (`owned_open`).
            owned_started: resume.is_some() && agent == Agent::Claude,
            // The directory as read with the command (a worktree's is made of it), then the one
            // the conversation runs in (`codex_bound`, `owned_runs_in`).
            dir: reads.dir_of(&cwd),
            codex_turn: None,
            codex_sent: None,
            turn_ran: false,
            codex_open: false,
            codex_check: false,
            codex_work: Vec::new(),
            created_at: now,
            updated_at: now,
        };
        let mut l = new_launch(rec, false);
        l.git_dir = reads.git_dir.clone();
        l.copy_of = resume.filter(|_| copy).map(str::to_owned);
        self.launches.insert(launch_id.clone(), l);
        self.bind_attachments(attachments, None, Some(&launch_id));
        self.launch_changed(&launch_id);
        // A new conversation is named after its first instruction (one started without is
        // named after the first it gets, `title_from_prompt`); a resumed one keeps its
        // name. Masked, then cut: the agent reports the name back as the session's title,
        // and a cut inside a secret would leave a start the masker no longer matches.
        let launch_name =
            || launch::history::launch_title(&self.redactor.text(prompt.unwrap_or("")));
        let title = match resume {
            // Named after the original by its driver, which asks Codex for its name.
            Some(_) if copy => None,
            None => launch_name(),
            Some(conv) => reads
                .resume_title
                .as_deref()
                .and_then(|t| launch::history::clean_title(&self.redactor.text(t)))
                .or_else(|| {
                    self.sessions
                        .get(&format!("{}:{conv}", agent.as_str()))
                        .and_then(Session::own_title)
                        .map(str::to_owned)
                })
                .or_else(launch_name),
        };
        match agent {
            Agent::Claude => {
                let transcript = reads.resume_transcript.as_deref();
                let take = take_over.filter(|_| !read);
                self.owned_launch_start(&launch_id, title, transcript, hold, take);
            }
            Agent::Codex => {
                // One another Codex has opens to be read. Codex refuses one opened there since,
                // as the daemon opens it, which comes to the same.
                let by = resume
                    .filter(|_| !copy)
                    .and_then(|conv| reads.elsewhere.get(conv).cloned());
                self.codex_launch_start(&launch_id, title, by);
            }
        }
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
        take_over: Option<&denrei_proto::TakeOver>,
        (copy, read): (bool, bool),
    ) -> Result<(String, Option<MacHold>), NotResumed> {
        let no = |code, why| Err((code, why, None));
        if !launch::is_uuid(conv) {
            return no("bad_request", Text::resume_bad_id());
        }
        if worktree {
            return no("bad_request", Text::resume_no_worktree());
        }
        let dir = match &reads.resume {
            None => return no("unavailable", Text::history_slow()),
            Some(Err(why)) => return no("not_found", why.clone()),
            Some(Ok(dir)) => dir.clone(),
        };
        // A copy leaves the original as it is, whoever has it.
        if !copy && self.conversation_held(agent, conv, None) {
            return no("busy", Text::resume_running());
        }
        if agent == Agent::Claude {
            let Some(Some(roster)) = &reads.agents else {
                return no("unavailable", Text::history_unreadable());
            };
            if roster.in_use(conv) {
                // A terminal at the Mac has it, and nothing else does: closed there for the
                // device, if it asked for that.
                let hold = roster.hold(conv);
                // To be read: whatever has it keeps it.
                if read && let Some(h) = hold {
                    return Ok((dir, Some(h)));
                }
                return match (take_over, hold) {
                    (Some(t), Some(h)) => match take_over_check(&h, t) {
                        Ok(()) if h.process.as_ref().is_some_and(|p| roster.only(conv, p.pid)) => {
                            Ok((dir, Some(h)))
                        }
                        Ok(()) => no("busy", Text::resume_running()),
                        Err((code, why)) => Err((code, why, Some(Box::new(h)))),
                    },
                    _ => no("busy", Text::resume_running()),
                };
            }
        }
        Ok((dir, None))
    }

    /// Right before a resume of Codex thread `conv`: a `codex exec` an earlier version of
    /// denrei ran for it that is gone (no process has its pid and start time) no longer holds
    /// it. One that can't be looked up still does.
    fn forget_ended_exec(&mut self, agent: Agent, conv: &str) {
        if agent == Agent::Codex {
            self.forget_ended_execs(Some(conv));
        }
    }

    /// `forget_ended_exec` for every Codex conversation (`only`: for that one).
    fn forget_ended_execs(&mut self, only: Option<&str>) {
        let sid = only.map(|conv| format!("codex:{conv}"));
        let ids: Vec<String> = self
            .launches
            .values()
            .filter(|l| {
                !l.rec.owned
                    && l.rec.agent == Agent::Codex
                    && l.rec.exec_pid.is_some()
                    && only.is_none_or(|conv| {
                        l.rec.resume.as_deref() == Some(conv)
                            || l.rec.session_id.as_deref() == sid.as_deref()
                    })
            })
            .map(|l| l.rec.id.clone())
            .collect();
        for id in ids {
            let l = self.launches.get_mut(&id).expect("listed");
            let pid = l.rec.exec_pid.and_then(|p| u32::try_from(p).ok());
            let gone = match (pid, l.rec.exec_start.as_deref()) {
                (Some(pid), Some(start)) => match launch::proc_lookup(pid) {
                    launch::Lookup::Gone => true,
                    launch::Lookup::Found { start: s } => s != start,
                    launch::Lookup::Unknown => false,
                },
                _ => true,
            };
            if gone {
                l.rec.exec_pid = None;
                l.rec.exec_start = None;
                l.rec.exec_path = None;
                let rec = l.rec.clone();
                self.ops.push(StoreOp::Launch(Box::new(rec)));
            }
        }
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
                        || l.rec.exec_pid.is_some())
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
        let Some(dir) = reads.candidate().map(|c| c.path.clone()) else {
            return err(id, "not_found", Text::not_a_candidate());
        };
        let (page, next) = match reads.conversations {
            None => return err(id, "unavailable", Text::history_slow()),
            Some(Err(why)) => return err(id, "unavailable", why),
            Some(Ok(None)) => return err(id, "bad_request", Text::bad_cursor()),
            Some(Ok(Some(page))) => page,
        };
        // Claude Code: without its roster, no conversation can be shown as one that doesn't
        // run.
        let roster = reads.agents.flatten();
        if agent == Agent::Claude && roster.is_none() {
            return err(id, "unavailable", Text::history_unreadable());
        }
        // One nothing was said in is left out, unless it may run or denrei has more of it.
        let elsewhere =
            |p: &launch::history::Past| roster.as_ref().is_some_and(|r| r.in_use(&p.id));
        let listed = page
            .into_iter()
            .filter(|p| {
                let sid = format!("{}:{}", agent.as_str(), p.id);
                !p.empty
                    || elsewhere(p)
                    || self.conversation_held(agent, &p.id, None)
                    || self.owned_at_mac(&sid)
                    || self
                        .sessions
                        .get(&sid)
                        .is_some_and(|s| s.rec.turn_gen > 0 || !s.queue.is_empty())
            })
            .collect();
        let (page, next) = launch::history::cut(listed, next);
        let conversations = page
            .into_iter()
            .map(|p| {
                let sid = format!("{}:{}", agent.as_str(), p.id);
                let s = self.sessions.get(&sid);
                let held = self.conversation_held(agent, &p.id, None);
                let codex = reads.elsewhere.get(&p.id);
                let elsewhere = elsewhere(&p) || codex.is_some();
                // Open in a process the daemon doesn't run: at the Mac.
                let at_mac = self.owned_at_mac(&sid)
                    || codex.is_some()
                    || (agent == Agent::Claude
                        && elsewhere
                        && !matches!(self.held(&sid), Some(Held::Daemon | Held::Releasing)));
                let running = held || elsewhere;
                let hold = roster
                    .as_ref()
                    .and_then(|r| r.hold(&p.id))
                    .or_else(|| self.owned_launch(&sid).and_then(|l| l.mac.clone()))
                    .filter(|_| at_mac)
                    // One denrei runs goes on in its session, not from here.
                    .map(|h| MacHold {
                        process: h.process.filter(|_| !held),
                        ..h
                    });
                // Masked, as the session's summary is: a title may be made of a prompt.
                let title = s
                    .and_then(|s| s.rec.label.as_deref())
                    .or(p.title.as_deref())
                    .or_else(|| {
                        s.and_then(Session::own_title)
                            .filter(|t| !launch::history::is_dir_name(t, &dir))
                    })
                    .and_then(|t| launch::history::clean_title(&self.redactor.text(t)));
                denrei_proto::Conversation {
                    title,
                    session: s.map(|_| sid.clone()),
                    id: p.id,
                    updated_at: p.updated_at,
                    running,
                    at_mac,
                    mac: codex.map(codex_elsewhere).or_else(|| {
                        // One denrei has open already goes on in its session.
                        self::at_mac(hold.as_ref())
                            .map(|m| denrei_proto::AtMac { read: !held, ..m })
                    }),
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
    /// (docs/spec/02-agent-adapters.md#settings). Those named in `keep` stay as they are: the
    /// device didn't mean to change them, and may not know yet that another did.
    fn launch_settings(
        &mut self,
        cmd: &Command,
        sid: &str,
        mut new: LaunchSettings,
        keep: &[String],
    ) -> CommandResult {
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
        settings::keep(&mut new, &l.rec.settings, keep);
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
        // Applied in place by the process the daemon runs, during a turn too; a Codex thread
        // takes them with the next turn the daemon starts.
        self.owned_settings(id, &lid, sid, new)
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
                    self.stop_launch(&launch_id);
                    self.launch_changed(&launch_id);
                    return CommandResult::ok(id, Some(Text::ended()));
                }
                if self.codex_end(&sid, Origin::Device, Text::ended_from(device)) {
                    return CommandResult::ok(id, Some(Text::session_ending()));
                }
                if self.sessions.get(&sid).is_some_and(|s| s.turn_active()) {
                    let _ = self.stop_turn(device, &sid, id);
                }
                self.rc_off(&sid, Origin::Device, Text::ended_from(device));
                let l = self.launches.get_mut(&launch_id).expect("checked");
                l.rec.state = LaunchState::Ended;
                self.stop_launch(&launch_id);
                self.launch_changed(&launch_id);
                CommandResult::ok(id, Some(Text::ended()))
            }
            _ => CommandResult::ok(id, Some(Text::already_ended())),
        }
    }

    // ------------------------------------------------------------ prompts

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
            let queued = self.prompt_queued(&p, None, position);
            self.ops.push(StoreOp::Prompt(p));
            self.emit(sid, queued);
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

    // ------------------------------------------------------------ runner reports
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
}
