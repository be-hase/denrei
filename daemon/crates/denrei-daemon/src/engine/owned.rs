//! Claude Code sessions the daemon runs itself (docs/spec/02-agent-adapters.md#claude-code-1):
//! a launch from a device runs its conversation in a `claude -p` process of the daemon's,
//! which `crate::owned` drives and reports back through the methods here. The conversation
//! is in one place at a time: the daemon's process (`Held::Daemon`, and `Releasing` while
//! that process ends), nowhere (`Released`: the next instruction starts the process again),
//! or the Mac (`Mac`: instructions wait until the Mac is done with it).

use denrei_proto::{LaunchSettings, LaunchState, Text};

use super::*;
use crate::owned::mac::{Closing, Doing, MacHold, Place, Seen};
use crate::owned::{OwnedAction, Spawn};

/// Where an owned conversation is (`LaunchRef::held`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Held {
    /// The daemon's process runs it, or is starting.
    Daemon,
    /// The daemon lets go of it: its process is ending (`Launch::releasing_to` says where
    /// the conversation goes once it is gone). Not yet safe to open elsewhere.
    Releasing,
    /// No process runs it: the next instruction starts one.
    Released,
    /// It is open at the Mac, in a process that isn't the daemon's.
    Mac,
    /// A process the daemon ran before it was restarted may still run it, and the daemon
    /// couldn't end it (or couldn't tell it is still that process). Nothing is started for
    /// it, and nothing opens it at the Mac, until that process is gone.
    Leftover,
}

/// Opened at the Mac this soon after it was closed there for a device, the user is told: a
/// wrapper that starts Claude Code again, say.
const REOPENED_WITHIN: Duration = Duration::from_secs(10);

impl Held {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Daemon => "daemon",
            Self::Releasing => "releasing",
            Self::Released => "released",
            Self::Mac => "mac",
            Self::Leftover => "leftover",
        }
    }
}

/// What the Mac-side watcher compares for each owned conversation (`owned_watch_list`).
#[derive(Debug, Clone)]
pub struct Watched {
    pub sid: String,
    pub conversation: String,
    /// The daemon's own process for it, which doesn't count as open at the Mac.
    pub pid: Option<u32>,
    /// The engine has it open at the Mac (held `Mac`, or opened there during a turn or
    /// while its process ends).
    pub at_mac: bool,
    /// Who the engine has it with there.
    pub mac: Option<MacHold>,
    /// Not looked for since a restart (`owned_scanned`).
    pub unscanned: bool,
}

/// The hint that continues an owned conversation at the Mac.
pub(super) fn resume_hint(sid: &str) -> Option<String> {
    let uuid = sid.strip_prefix("claude:")?;
    Some(format!("claude --resume {uuid}"))
}

/// How often a conversation opened to be read is tried to be read from its start.
pub(super) const MAX_UNREAD_TRIES: u8 = 20;

impl Engine {
    /// Hands the engine the queue of the owned processes' driver (`crate::owned`).
    pub fn set_owned_driver(&mut self, tx: mpsc::UnboundedSender<OwnedAction>) {
        self.owned_tx = Some(tx);
        self.send_owned_actions();
    }

    /// The daemon stops: the driver's queue closes, and with it the processes.
    pub fn stop_owned_driver(&mut self) {
        self.tell_work_over();
        self.owned_tx = None;
    }

    pub(super) fn send_owned_actions(&mut self) {
        let Some(tx) = &self.owned_tx else {
            return;
        };
        for a in self.owned_actions.drain(..) {
            let _ = tx.send(a);
        }
    }

    /// The driver's actions so far (tests).
    #[cfg(test)]
    pub fn take_owned_actions(&mut self) -> Vec<OwnedAction> {
        std::mem::take(&mut self.owned_actions)
    }

    /// The launch of owned session `sid`, bound to it.
    pub(super) fn owned_launch(&self, sid: &str) -> Option<&launches::Launch> {
        let id = &self.sessions.get(sid)?.launch.as_ref()?.id;
        self.launches.get(id).filter(|l| {
            l.rec.owned
                && l.rec.state == LaunchState::Bound
                && l.rec.session_id.as_deref() == Some(sid)
        })
    }

    pub(super) fn owned_launch_mut(&mut self, sid: &str) -> Option<&mut launches::Launch> {
        let id = self.sessions.get(sid)?.launch.as_ref()?.id.clone();
        self.launches.get_mut(&id).filter(|l| {
            l.rec.owned
                && l.rec.state == LaunchState::Bound
                && l.rec.session_id.as_deref() == Some(sid)
        })
    }

    /// Owned session `sid`'s launch, bound or since ended, while the session still shows
    /// it: where its conversation is is followed for as long as a device may be shown it.
    pub(super) fn owned_place_mut(&mut self, sid: &str) -> Option<&mut launches::Launch> {
        let id = self.sessions.get(sid)?.launch.as_ref()?.id.clone();
        self.launches.get_mut(&id).filter(|l| {
            l.rec.owned
                && matches!(l.rec.state, LaunchState::Bound | LaunchState::Ended)
                && l.rec.session_id.as_deref() == Some(sid)
        })
    }

    /// Whether session `sid` is one the daemon runs (its launch is bound and owned).
    pub(super) fn is_owned(&self, sid: &str) -> bool {
        self.owned_launch(sid).is_some()
    }

    /// Whether owned session `sid`'s conversation is open at the Mac, or goes there once
    /// the daemon's process is gone.
    pub(super) fn owned_at_mac(&self, sid: &str) -> bool {
        self.owned_launch(sid).is_some_and(|l| {
            l.held == Held::Mac || (l.held == Held::Releasing && l.releasing_to == Held::Mac)
        })
    }

    /// Whether instructions to owned session `sid` wait for its conversation to be closed
    /// at the Mac: it is open there, is opened there during the daemon's turn, or goes there
    /// once the daemon's process is gone. They are delivered once the daemon opens it again
    /// (`owned_mac`).
    pub(super) fn owned_waits_for_mac(&self, sid: &str) -> bool {
        self.owned_launch(sid).is_some_and(|l| {
            l.held == Held::Mac
                || l.mac_open
                || (l.held == Held::Releasing && l.releasing_to == Held::Mac)
        })
    }

    /// Whether an instruction queued for owned session `sid` now waits for the Mac: until
    /// the conversation is closed there, or a terminal's hand-off ends (`mac_handoff_holds`).
    pub(super) fn owned_queued_for_mac(&self, sid: &str) -> bool {
        self.owned_waits_for_mac(sid) || self.mac_handoff_holds(sid)
    }

    /// What a device is told of an instruction queued for owned session `sid` that waits for
    /// the Mac (`owned_queued_for_mac`).
    pub(super) fn queued_for_mac_text(&self, sid: &str) -> Text {
        match self.owned_launch(sid).and_then(|l| l.mac.as_ref()) {
            Some(h) if h.place == Place::ClaudeApp => Text::queued_for_claude_app(),
            _ => Text::queued_at_mac(),
        }
    }

    /// Whether the conversation of owned session `sid` hasn't begun yet: Claude Code has no
    /// transcript of it, or no turn ran in the Codex thread, so nothing can resume it.
    pub(super) fn owned_unbegun(&self, sid: &str) -> bool {
        self.owned_launch(sid).is_some_and(|l| {
            let begun = match l.rec.agent {
                Agent::Codex => l.rec.turn_ran,
                _ => l.rec.owned_started,
            };
            !begun && l.rec.resume.is_none()
        })
    }

    /// Where owned session `sid`'s conversation is.
    pub(super) fn held(&self, sid: &str) -> Option<Held> {
        self.owned_launch(sid).map(|l| l.held)
    }

    /// `launch.start` of Claude Code: launch `lid` (stored, starting) is bound at once to
    /// the session of its conversation, a new one or the one it resumes, its instruction is
    /// queued there, and its process starts. `title`: the session's name. `resumed`: the
    /// transcript of the conversation it resumes, as the command's reads found it. `hold`:
    /// what at the Mac has that conversation. With `take` it is a terminal, which is closed for it
    /// first (`session_take_over`); else it keeps it, and the session shows what goes on there.
    pub(super) fn owned_launch_start(
        &mut self,
        lid: &str,
        title: Option<String>,
        resumed: Option<&std::path::Path>,
        hold: Option<MacHold>,
        take: Option<&denrei_proto::TakeOver>,
    ) {
        let rec = self.launches[lid].rec.clone();
        let conversation = rec.resume.clone().unwrap_or_else(new_conversation);
        let sid = format!("claude:{conversation}");
        // A worktree's directory is known once Claude Code runs in it (`owned_init`).
        let transcript = match &rec.resume {
            Some(_) => resumed.and_then(|p| p.to_str().map(str::to_owned)),
            None if rec.worktree => None,
            None => crate::launch::history::claude_transcript_path(&self.locations, &rec.cwd, &sid),
        };
        // Where the session's mirroring of the conversation stopped, if it has one.
        let mirrored = self.sessions.get(&sid).and_then(|s| {
            let path = s.rec.transcript_path.clone()?;
            Some((path, s.rec.transcript_offset, s.rec.transcript_file.clone()))
        });
        self.connect(Agent::Claude, &sid, &rec.cwd, transcript.clone());
        // A resumed conversation is mirrored on from where the session's mirroring of it
        // stopped: what was written since is caught up as the process starts
        // (`catch_up_wanted`). One the session didn't mirror is caught up from its start, and
        // until then mirrored from its end, wherever that is when it is next read.
        let (offset, file, from_start) = match (&rec.resume, &transcript) {
            (Some(_), Some(p)) => match mirrored {
                // (one still to be read from its start, as its last launch ended or the daemon
                // stopped, still is)
                Some((was, offset, file)) if was == *p && offset != transcript::FROM_THE_END => {
                    (offset, file, false)
                }
                _ => (transcript::FROM_THE_END, None, true),
            },
            _ => (0, None, false),
        };
        let l = self.launches.get_mut(lid).expect("stored");
        l.catch_up_start = from_start;
        l.rec.state = LaunchState::Bound;
        l.rec.session_id = Some(sid.clone());
        let at_mac = hold.is_some();
        if at_mac {
            l.held = Held::Mac;
            l.mac = hold;
            l.opens_once_free = take.is_some();
        }
        let r = launches::launch_ref(&l.rec, l.held);
        let s = self.sessions.get_mut(&sid).expect("connected");
        s.rec.transcript_offset = offset;
        s.rec.transcript_file = file;
        s.rec.surface = Surface::Launched;
        if rec.resume.is_none() || s.own_title().is_none() {
            s.rec.title = title;
        }
        s.launch = Some(r);
        let epoch = s.rec.rc_epoch;
        self.dirty.insert(sid.clone());
        self.launches.get_mut(lid).expect("stored").bind_epoch = epoch;
        tracing::info!(sid, launch = %lid, "launch bound");
        self.queue_launch_prompt(lid);
        match take.filter(|_| at_mac) {
            Some(t) => {
                let by = (rec.device_name.clone(), rec.device_id.clone());
                self.take_over(&sid, t, by);
            }
            None if at_mac => {}
            None => self.owned_open(&sid),
        }
        // Said bound once its process is starting (held by the daemon, so with no command
        // for the Mac), or as it is if none starts.
        if self
            .launches
            .get(lid)
            .is_some_and(|l| l.held != Held::Daemon)
        {
            self.launch_changed(lid);
        }
    }

    /// Starts the process of owned session `sid` (it is released): what is queued is
    /// delivered once it runs.
    pub(super) fn owned_open(&mut self, sid: &str) {
        let Some(s) = self.sessions.get(sid) else {
            return;
        };
        let cwd = s.rec.cwd.clone();
        let title = s.rec.title.clone();
        let allow_unsafe = self.cfg.allow_unsafe_modes;
        let Some(l) = self.owned_launch(sid) else {
            return;
        };
        if !matches!(l.held, Held::Released | Held::Releasing) || self.mac_handoff_holds(sid) {
            return;
        }
        // Started in the mode the launch has. With none, Claude Code starts in `manual`, and
        // gets the terminal's before its first instruction (`Starting`). One no longer allowed
        // (`attach.allow_unsafe_modes` turned off since) starts nothing.
        let settings = l.rec.settings.clone();
        if settings.mode.as_deref() == Some(crate::launch::settings::UNSAFE_MODE) && !allow_unsafe {
            let dropped = self.discard_queue(sid, Text::mode_not_allowed());
            self.note_undelivered(sid, &dropped);
            self.commit();
            return;
        }
        let agent = l.rec.agent;
        self.owned_last_run += 1;
        let run = self.owned_last_run;
        let l = self.owned_launch_mut(sid).expect("checked");
        // Codex: a thread `launch.start` resumes is checked to run no turn until the daemon
        // has once opened it (stored: a refused open, or a restart, doesn't change that).
        let check_idle = agent == Agent::Codex && !l.rec.owned_started && l.rec.resume.is_some();
        l.held = Held::Daemon;
        l.run = run;
        // It starts with the settings as saved.
        l.setting_answered = l.setting_sent;
        if l.first_run == 0 {
            l.first_run = run;
        }
        l.release_after_turn = false;
        l.mac_open = false;
        l.mac = None;
        l.elsewhere = None;
        l.opens_once_free = false;
        // A conversation Claude Code has begun is resumed, never started anew under its id:
        // if it can't be resumed, the process says so.
        // A bound Codex session's thread exists already.
        let started = l.rec.owned_started || l.rec.resume.is_some() || agent == Agent::Codex;
        let spawn = Spawn {
            agent,
            sid: sid.to_owned(),
            launch: l.rec.id.clone(),
            run,
            conversation: sid.split_once(':').map_or("", |(_, c)| c).to_owned(),
            cwd,
            // The worktree is made by the first start only: later ones run in it.
            worktree: l.rec.worktree && !started,
            resume: started,
            copy_of: None,
            name: title.filter(|_| !started),
            settings,
            allow_unsafe,
            check_idle,
            dir: l.rec.dir.clone(),
            ran: l.rec.turn_ran || l.rec.resume.is_some(),
            known: l.rec.codex_unread(),
            sent: l.rec.codex_sent.clone(),
            work: l.rec.codex_work.clone(),
            turn: l.rec.codex_turn.clone().map(|(id, _, owner)| (id, owner)),
            ending: false,
        };
        let lid = l.rec.id.clone();
        self.launch_changed(&lid);
        tracing::info!(
            sid,
            run = spawn.run,
            resume = spawn.resume,
            agent = agent.as_str(),
            "starting the agent"
        );
        self.owned_actions.push(OwnedAction::Open(spawn));
    }

    /// Lets owned session `sid`'s process go (`to`: where the conversation is then). What
    /// waits for it (its `Stop` waiter) ends; an interrupt goes first when `interrupt`.
    pub(super) fn owned_close(&mut self, sid: &str, to: Held, interrupt: bool) {
        let Some(l) = self.owned_launch_mut(sid) else {
            return;
        };
        let was = l.held;
        // A conversation known to be open at the Mac stays the Mac's, whatever the daemon's
        // reason to let go: it is never free while a process the daemon doesn't run has it.
        let to = if l.mac_open
            || was == Held::Mac
            || (was == Held::Releasing && l.releasing_to == Held::Mac)
        {
            Held::Mac
        } else {
            to
        };
        // The process goes first: until it is gone, the conversation isn't free.
        l.held = if matches!(was, Held::Daemon | Held::Releasing) {
            l.releasing_to = to;
            Held::Releasing
        } else {
            to
        };
        l.release_after_turn = false;
        l.mac_open = false;
        let (lid, run, now) = (l.rec.id.clone(), l.run, l.held);
        if was == Held::Daemon {
            let runs = self.work_titles(sid);
            if to == Held::Mac && !runs.is_empty() {
                // Over in the same step, so that a restart doesn't tell of it again.
                self.tasks_over(sid);
                let what = self.clip(&runs.join(", "), 400);
                self.owned_notice(
                    sid,
                    "background.stopped",
                    Text::background_stopped_for_mac(&what),
                );
            }
            self.release_waiter(sid);
            self.owned_actions.push(OwnedAction::Close {
                sid: sid.to_owned(),
                run,
                interrupt,
            });
            tracing::info!(sid, to = to.as_str(), "letting the conversation go");
        }
        if was != now {
            self.launch_changed(&lid);
        }
    }

    /// A launch's session ends or goes rc off: its process goes.
    pub(super) fn owned_stop(&mut self, lid: &str) {
        let Some(l) = self.launches.get_mut(lid) else {
            return;
        };
        if !l.rec.owned {
            return;
        }
        let was = l.held;
        // A process that runs is let go of first: until it is gone, the conversation isn't
        // free (`owned_exited`).
        // Where the conversation is stays as it is: one open at the Mac stays the Mac's (no
        // command) until the watcher sees it closed there.
        match was {
            Held::Daemon => {
                l.held = Held::Releasing;
                l.releasing_to = if l.mac_open {
                    Held::Mac
                } else {
                    Held::Released
                };
            }
            Held::Releasing | Held::Leftover | Held::Released | Held::Mac => {}
        }
        l.release_after_turn = false;
        l.mac_open = false;
        l.close_when_idle = None;
        // A new Codex thread's run has no session yet: it goes by its launch's key, whatever
        // state the launch was just given (a cancel sets it first).
        let key = l.rec.session_id.clone().or_else(|| {
            (l.rec.agent == Agent::Codex).then(|| super::owned_codex::unbound_key(lid))
        });
        if matches!(was, Held::Daemon | Held::Releasing)
            && let Some(sid) = key
        {
            let run = l.run;
            // Codex: one whose End was confirmed has nothing left to interrupt.
            let interrupt = l.rec.agent == Agent::Claude || l.rec.codex_unread();
            self.owned_actions.push(OwnedAction::Close {
                sid,
                run,
                interrupt,
            });
        }
    }

    /// The driver started run `run` of session `sid`'s process (`pid`). Returns what the
    /// process does first: wait for an instruction, or take the one queued.
    pub fn owned_started(&mut self, sid: &str, run: u64, pid: Option<u32>) -> HookReply {
        let current = self
            .owned_launch(sid)
            .is_some_and(|l| l.run == run && l.held == Held::Daemon);
        if !current {
            return HookReply::Done(None);
        }
        if let Some(l) = self.owned_launch_mut(sid) {
            l.pid = pid;
            l.ready_run = run;
            // Started: the check right before found no other process with it open.
            l.unscanned = false;
            let lid = l.rec.id.clone();
            self.launch_changed(&lid);
        }
        let reply = self.owned_wait(sid);
        self.commit();
        reply
    }

    /// The transcript of owned session `sid` whose cursor waits to be settled at its end
    /// (`crate::owned::settle_end`), while run `run` is current.
    pub fn end_wanted(&self, sid: &str, run: u64) -> Option<String> {
        self.owned_launch(sid).filter(|l| l.run == run)?;
        let s = self.sessions.get(sid)?;
        (s.rec.transcript_offset == transcript::FROM_THE_END)
            .then(|| s.rec.transcript_path.clone())
            .flatten()
    }

    /// The end of owned session `sid`'s transcript `path` was read (`end_wanted`): the
    /// cursor goes there, unless something else moved it meanwhile.
    pub fn end_found(&mut self, sid: &str, run: u64, path: &str, end: u64, mark: String) {
        if self.end_wanted(sid, run).as_deref() != Some(path) {
            return;
        }
        if let Some(s) = self.sessions.get_mut(sid) {
            s.rec.transcript_offset = end;
            s.rec.transcript_file = Some(mark);
            self.dirty.insert(sid.to_owned());
        }
        self.commit();
    }

    /// `exchanges` without those whose prompt is an instruction delivered to the agent that
    /// the cursor hadn't passed (each met once, then forgotten).
    fn drop_echoes(
        &mut self,
        sid: &str,
        exchanges: Vec<transcript::Exchange>,
    ) -> Vec<transcript::Exchange> {
        let Some(s) = self.sessions.get_mut(sid) else {
            return exchanges;
        };
        exchanges
            .into_iter()
            .filter(|x| {
                let key = transcript::prompt_key(&x.prompt);
                match s.rec.transcript_echoes.iter().position(|k| *k == key) {
                    Some(i) => {
                        s.rec.transcript_echoes.remove(i);
                        false
                    }
                    None => true,
                }
            })
            .collect()
    }

    /// The read that catches owned session `sid` up as run `run` opens its conversation
    /// again: what its transcript (`path`, or the session's) has that the session didn't
    /// mirror, from where mirroring stopped. None while the run isn't current, or the
    /// session shows a turn: what follows the offset is that turn's, which is followed.
    pub fn catch_up_wanted(
        &self,
        sid: &str,
        run: u64,
        path: Option<&str>,
    ) -> Option<transcript::CatchUpWant> {
        self.owned_launch(sid)
            .filter(|l| l.run == run && l.held == Held::Daemon)?;
        self.unmirrored_wanted(sid, path, false, false)
    }

    /// The read that follows Codex session `sid`, whose thread another Codex has or had until
    /// now, by its rollout (`path`), and the launch's run as it is made. `over`: nothing has the
    /// thread any more. None while the daemon has the thread itself.
    pub fn follow_wanted(
        &self,
        sid: &str,
        path: Option<&str>,
        over: bool,
    ) -> Option<(u64, transcript::CatchUpWant)> {
        let l = self
            .owned_launch(sid)
            .filter(|l| l.held == Held::Released && l.rec.state == LaunchState::Bound)?;
        Some((l.run, self.unmirrored_wanted(sid, path, true, over)?))
    }

    /// The reads that show what was said so far in conversations opened while something at the Mac
    /// has them (`launch.start` with `read`, or closed there only once it is done), each with its
    /// session and run. From then on they are followed as any that is open there (`mac_followed`).
    /// One closed there before it was read is still read, unless the daemon opens it, which reads it
    /// itself; and a read that finds nothing is made again, a few times.
    pub fn at_mac_unread(&self) -> Vec<(String, u64, transcript::CatchUpWant)> {
        self.sessions
            .keys()
            .filter_map(|sid| {
                let l = self.owned_launch(sid).filter(|l| {
                    matches!(l.held, Held::Mac | Held::Released)
                        && l.rec.agent == Agent::Claude
                        && l.rec.state == LaunchState::Bound
                        && l.catch_up_start
                        && l.unread_tries < MAX_UNREAD_TRIES
                })?;
                let want = self.unmirrored_wanted(sid, None, false, false)?;
                Some((
                    sid.clone(),
                    l.run,
                    transcript::CatchUpWant {
                        at_mac: true,
                        ..want
                    },
                ))
            })
            .collect()
    }

    fn unmirrored_wanted(
        &self,
        sid: &str,
        path: Option<&str>,
        follow: bool,
        over: bool,
    ) -> Option<transcript::CatchUpWant> {
        let l = self.owned_launch(sid)?;
        let s = self.sessions.get(sid)?;
        if s.turn_active() || s.rec.turn == TurnState::Stopping || !s.rec.rc {
            return None;
        }
        let path = path
            .map(str::to_owned)
            .or_else(|| s.rec.transcript_path.clone())?;
        // Another transcript than the session's is one it never mirrored.
        let from = (!l.catch_up_start && s.rec.transcript_path.as_deref() == Some(path.as_str()))
            .then(|| (s.rec.transcript_offset, s.rec.transcript_file.clone()));
        let continues = s.rec.transcript_reply_at.is_some()
            && from.as_ref().map(|(o, _)| *o) == s.rec.transcript_reply_at;
        Some(transcript::CatchUpWant {
            path,
            conversation: s.rec.agent_session_id.clone(),
            from,
            seen: (s.rec.transcript_path.clone(), s.rec.transcript_offset),
            continues,
            follow,
            moved_to: None,
            over,
            left: false,
            at_mac: false,
        })
    }

    /// Applies the catch-up `want` of run `run` read off the lock (`None`: it didn't
    /// finish in time), if it still fits: the run is current, the session shows no turn, and
    /// nothing moved its offset meanwhile. Each exchange is mirrored as a turn of the PC, its
    /// prompt then its text, the last text as the reply; one whose prompt is an instruction
    /// the daemon delivered (`transcript_echoes`) was shown as the device's already. A read
    /// that didn't finish, or was refused, shows nothing and leaves the cursor where it was.
    /// Returns the Codex turns it read that ended, once applied.
    pub fn caught_up(
        &mut self,
        sid: &str,
        run: u64,
        want: transcript::CatchUpWant,
        read: Option<transcript::CaughtUp>,
    ) -> Vec<String> {
        let held: &[Held] = if want.at_mac {
            &[Held::Mac, Held::Released]
        } else if want.follow {
            &[Held::Released]
        } else {
            &[Held::Daemon]
        };
        let fits = self
            .owned_launch(sid)
            .is_some_and(|l| l.run == run && held.contains(&l.held))
            && self.sessions.get(sid).is_some_and(|s| {
                !s.turn_active()
                    && s.rec.turn != TurnState::Stopping
                    && (s.rec.transcript_path.clone(), s.rec.transcript_offset) == want.seen
            });
        if !fits {
            return Vec::new();
        }
        let found = matches!(read, Some(transcript::CaughtUp::Read { .. }));
        if let Some(l) = self.owned_launch_mut(sid) {
            if want.at_mac && !found {
                // Not followed from its end, which would pass over all of it.
                l.unread_tries += 1;
                if l.unread_tries == MAX_UNREAD_TRIES {
                    let why = Text::history_unreadable();
                    let level = NoticeLevel::Warn;
                    self.emit(sid, EventBody::notice(level, "session.unread", why, None));
                    self.commit();
                }
            } else {
                l.catch_up_start = false;
            }
        }
        let (rest, rest_failed, exchanges, left_out, cut, end, mark, ended, open, tools) =
            match read {
                Some(transcript::CaughtUp::Read {
                    rest,
                    rest_failed,
                    exchanges,
                    left_out,
                    cut,
                    lost,
                    ended,
                    end,
                    mark,
                    open,
                    tools,
                }) => {
                    // An offset past the file reads it from its end, as meant.
                    let from_the_end = want
                        .from
                        .as_ref()
                        .is_some_and(|(o, _)| *o == transcript::FROM_THE_END);
                    if lost && !from_the_end {
                        tracing::warn!(
                            sid,
                            "the transcript isn't as it was where mirroring stopped; going on from its end"
                        );
                    }
                    (
                        rest,
                        rest_failed,
                        exchanges,
                        left_out,
                        cut,
                        end,
                        mark,
                        ended,
                        open,
                        tools,
                    )
                }
                Some(transcript::CaughtUp::Refused) => {
                    tracing::warn!(sid, path = %want.path, "not catching up: the transcript isn't known to be the conversation's");
                    return Vec::new();
                }
                None => {
                    tracing::warn!(
                        sid,
                        "reading what the transcript has that wasn't mirrored timed out"
                    );
                    return Vec::new();
                }
            };
        // One of these may have come from another model.
        if !(exchanges.is_empty() && rest.is_empty())
            && let Some(l) = self.owned_launch_mut(sid)
        {
            l.model_reads = MAX_UNREAD_TRIES;
        }
        let latest = exchanges.last().cloned();
        let exchanges = self.drop_echoes(sid, exchanges);
        // The tools are the last one's, if it is shown here.
        let tools = match exchanges.last() == latest.as_ref() {
            true => tools,
            false => Vec::new(),
        };
        if let Some(s) = self.sessions.get_mut(sid) {
            s.mac_echo = false;
        }
        if let Some(l) = self
            .owned_launch_mut(sid)
            .filter(|_| !want.follow && !want.at_mac)
        {
            l.caught_up_run = run;
        }
        // What works at the Mac hasn't given its reply yet.
        let working = want.at_mac
            && !(exchanges.is_empty() && rest.is_empty())
            && self
                .owned_launch(sid)
                .and_then(|l| l.mac.as_ref())
                .is_some_and(|h| matches!(h.doing, Doing::Busy | Doing::Waiting));
        let open = open.max(usize::from(working));
        if !exchanges.is_empty() || left_out > 0 || cut {
            tracing::info!(
                sid,
                shown = exchanges.len(),
                left_out,
                cut,
                "caught up with the transcript"
            );
        }
        if cut {
            self.emit(
                sid,
                EventBody::notice(
                    NoticeLevel::Info,
                    "session.caught_up",
                    Text::earlier_turns_left_out(),
                    None,
                ),
            );
        } else if left_out > 0 {
            self.emit(
                sid,
                EventBody::notice(
                    NoticeLevel::Info,
                    "session.caught_up",
                    Text::turns_left_out(left_out),
                    None,
                ),
            );
        }
        // The rest of a reply whose prompt was mirrored while the conversation was open at
        // the Mac, then the exchanges after it.
        let rest = (!rest.is_empty()).then_some((None, rest, rest_failed));
        let shown = exchanges.into_iter().map(|x| {
            let prompt = Some(x.prompt).filter(|p| !p.is_empty());
            (prompt, x.texts, x.failed)
        });
        self.mirror_exchanges(sid, rest.into_iter().chain(shown), open, tools);
        if let Some(s) = self.sessions.get_mut(sid) {
            s.rec.transcript_path = Some(want.path);
            s.rec.transcript_offset = end;
            s.rec.transcript_file = Some(mark);
            // Read to its end: what wasn't met there was passed before.
            s.rec.transcript_echoes.clear();
            // The rest of an open turn goes on from here.
            s.rec.transcript_reply_at = (open > 0).then_some(end);
            s.tail_hold = None;
            s.tail_gone = false;
            s.mac_echo = false;
            self.dirty.insert(sid.to_owned());
        }
        self.commit();
        ended
    }

    /// Shows exchanges had elsewhere in session `sid`: each prompt as the PC's, then its text, the
    /// last as the reply, unless the turn failed (the third of each). `open`: how many of the last ones are of a turn that goes on, whose
    /// texts aren't its reply. `tools`: what the last one called, each with how many of its texts
    /// come before it.
    pub(super) fn mirror_exchanges(
        &mut self,
        sid: &str,
        exchanges: impl Iterator<Item = (Option<String>, Vec<String>, bool)>,
        open: usize,
        tools: Vec<(usize, transcript::MacItem)>,
    ) {
        let exchanges: Vec<_> = exchanges.collect();
        let latest = exchanges.len();
        let mut tools = tools.into_iter().peekable();
        let over = exchanges.len().saturating_sub(open);
        for (at, (prompt, texts, failed)) in exchanges.into_iter().enumerate() {
            if let Some(p) = prompt {
                self.mirror_pc_prompt(sid, &p);
            }
            let n = texts.len();
            let last = at + 1 == latest;
            for (i, t) in texts.into_iter().enumerate() {
                while let Some((_, item)) = tools.next_if(|(before, _)| last && *before <= i) {
                    self.mirror_mac_items(sid, vec![item], false);
                }
                let ends = at < over && i + 1 == n;
                let markdown = self.clip(&t, MAX_EVENT_TEXT);
                self.emit(
                    sid,
                    EventBody::MessageAssistant {
                        is_final: ends && !failed,
                        markdown,
                        files: vec![],
                    },
                );
                if ends && let Some(s) = self.sessions.get_mut(sid) {
                    s.last_final = Some(t);
                }
            }
        }
        for (_, item) in tools {
            self.mirror_mac_items(sid, vec![item], false);
        }
        if open == 0 {
            self.mac_calls_over(sid);
        }
    }

    /// The driver started run `run` of session `sid`'s process as `pid`, started at `start`
    /// (as `crate::launch::proc_start` gives it), which is stored: a daemon killed before
    /// the process ends ends it at its next start, if it is still that process.
    pub fn owned_spawned(&mut self, sid: &str, run: u64, pid: Option<u32>, start: Option<String>) {
        let Some(l) = self.owned_launch_mut(sid).filter(|l| l.run == run) else {
            return;
        };
        l.pid = pid;
        l.rec.exec_pid = pid.map(i64::from);
        l.rec.exec_start = start;
        l.exec_run = run;
        let lid = l.rec.id.clone();
        self.launch_changed(&lid);
        self.commit();
    }

    /// Whether run `run` of owned session `sid` is still to start, checked right before it
    /// does (after its catch-up): it is its launch's current run, held by the daemon, and
    /// the conversation isn't kept for a terminal. One let go of, handed to a terminal or
    /// replaced meanwhile doesn't start.
    pub fn owned_start_due(&self, sid: &str, run: u64) -> bool {
        run > 0
            && !self.mac_handoff_holds(sid)
            && self.launches.values().any(|l| {
                l.rec.owned
                    && l.rec.session_id.as_deref() == Some(sid)
                    && l.run == run
                    && l.held == Held::Daemon
            })
    }

    /// Right before run `run` of session `sid` started, another process had the conversation
    /// (`hold`: a terminal at the Mac, say): it is the Mac's, and what is queued waits.
    pub fn owned_open_elsewhere(&mut self, sid: &str, run: u64, hold: MacHold) {
        // The launch the run was of, bound or since ended.
        let Some(l) = self.launches.values_mut().find(|l| {
            l.rec.owned
                && l.rec.session_id.as_deref() == Some(sid)
                && l.run == run
                && run > 0
                && matches!(l.held, Held::Daemon | Held::Releasing)
        }) else {
            return;
        };
        l.mac = Some(hold);
        let again = l.closed.take();
        // Nothing started: what is stored of an earlier run's process (gone before this
        // start was tried) is gone too.
        if l.exec_run != run {
            l.rec.exec_pid = None;
            l.rec.exec_start = None;
            l.pid = None;
        }
        if l.rec.state != LaunchState::Bound {
            // An ended launch's process, started only to go: nothing started, and the
            // conversation is the Mac's.
            l.held = Held::Mac;
            let lid = l.rec.id.clone();
            self.launch_changed(&lid);
            self.commit();
            return;
        }
        // Being let go of already (released before it started): it is the Mac's all the
        // same, and nothing is left to wait for. What was queued waits until it is closed
        // there.
        l.held = Held::Mac;
        l.mac_open = false;
        l.release_after_turn = false;
        let lid = l.rec.id.clone();
        self.release_waiter(sid);
        self.launch_changed(&lid);
        self.tell_reopened(sid, again);
        self.commit();
    }

    /// Whether the current process of owned session `sid` is busy: a turn of its own runs
    /// or stops, or an instruction is being given to it. A turn the session still shows of a
    /// process being let go of, while the next one is still to start, doesn't count: that
    /// one's end isn't waited for.
    pub(super) fn owned_busy(&self, sid: &str) -> bool {
        let current = self.owned_launch(sid).is_some_and(|l| l.ready_run == l.run);
        current
            && self.sessions.get(sid).is_some_and(|s| {
                s.turn_active()
                    || s.rec.turn == TurnState::Stopping
                    || s.waiter.as_ref().is_some_and(|w| w.delivering.is_some())
            })
    }

    /// Whether the interrupt of a stop of turn `turn_gen` is still due: that turn runs, or
    /// stops, in owned session `sid`.
    pub fn owned_interrupt_due(&self, sid: &str, turn_gen: i64) -> bool {
        self.sessions.get(sid).is_some_and(|s| {
            s.rec.turn_gen == turn_gen && (s.turn_active() || s.rec.turn == TurnState::Stopping)
        })
    }

    /// Owned session `sid` is a Codex thread the daemon's driver runs: a stop of it denies
    /// its approvals only once the driver sends the interrupt (`codex_interrupt_sent`).
    pub(super) fn owned_codex_driven(&self, sid: &str) -> bool {
        self.sessions
            .get(sid)
            .is_some_and(|s| s.rec.agent == Agent::Codex)
            && self
                .owned_launch(sid)
                .is_some_and(|l| l.held == Held::Daemon)
    }

    /// The driver of owned Codex session `sid` sends the interrupt of a stop of turn
    /// `turn_gen`: the requests still answerable from devices are denied with it now, as a
    /// stop denies them. A stop it doesn't send leaves them open, waiting for an answer.
    pub fn codex_interrupt_sent(&mut self, sid: &str, turn_gen: i64) {
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        let Some((device, of)) = s.stop_denies.take() else {
            return;
        };
        if of != turn_gen || s.rec.turn_gen != turn_gen || s.rec.turn != TurnState::Stopping {
            return;
        }
        self.deny_for_stop(sid, &device);
        self.commit();
    }

    /// The agent refused the interrupt of a stop of turn `turn_gen`, or its driver didn't
    /// send it: the turn goes on.
    pub fn owned_interrupt_failed(&mut self, sid: &str, turn_gen: i64, why: Text) {
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        if s.rec.turn_gen != turn_gen || s.rec.turn != TurnState::Stopping {
            return;
        }
        // Approvals a stop not sent would have denied stay open.
        s.stop_denies = None;
        tracing::warn!(sid, %why, "the agent didn't take the interrupt");
        let text = match s.rec.agent {
            Agent::Claude => Text::interrupt_failed(&why),
            Agent::Codex => Text::codex_interrupt_failed(&why),
        };
        self.dirty.insert(sid.to_owned());
        self.set_turn(sid, TurnState::Running, None);
        self.refresh_turn(sid);
        self.emit(
            sid,
            EventBody::notice(NoticeLevel::Warn, "turn.stop_failed", text, None),
        );
        self.commit();
    }

    /// Instruction `command_id`, given to owned session `sid`'s process, was written to its
    /// input: delivered.
    pub fn owned_written(&mut self, sid: &str, command_id: &str) {
        // Kept until now: a hook of the turn it started may have come first.
        let current = self
            .owned_place_mut(sid)
            .is_some_and(|l| l.unacked.remove(command_id).is_some());
        if current {
            // Delivered is what it stays: after a restart too, which would report one still
            // marked as maybe not arrived.
            if let Some(s) = self.sessions.get_mut(sid)
                && s.rec.delivery_command_id.as_deref() == Some(command_id)
            {
                s.rec.delivery_command_id = None;
                self.dirty.insert(sid.to_owned());
            }
            self.emit(
                sid,
                EventBody::prompt_state(command_id.to_owned(), PromptState::Delivered, None, None),
            );
            self.commit();
        }
    }

    /// Instruction `command_id` couldn't be written to owned session `sid`'s process (its
    /// input closed first): it may not have arrived.
    pub fn owned_unwritten(&mut self, sid: &str, command_id: &str) {
        let ours = self
            .owned_place_mut(sid)
            .is_some_and(|l| l.unacked.remove(command_id).is_some());
        if !ours {
            return;
        }
        let current = self
            .sessions
            .get(sid)
            .is_some_and(|s| s.rec.delivery_command_id.as_deref() == Some(command_id));
        if current {
            self.report_unknown_delivery(sid);
        } else {
            // One the next has been taken after already.
            self.emit(
                sid,
                EventBody::prompt_state(
                    command_id.to_owned(),
                    PromptState::Unknown,
                    Some(Text::may_not_have_arrived()),
                    None,
                ),
            );
        }
        self.commit();
    }

    /// The instruction offered to run `run` of owned session `sid` was withdrawn before it
    /// was taken (a stop, between the offer and the claim): the process waits again, or
    /// takes what is queued now, while it is still the daemon's current one and idle.
    pub fn owned_rewait(&mut self, sid: &str, run: u64) -> HookReply {
        let current = self
            .owned_launch(sid)
            .is_some_and(|l| l.run == run && l.held == Held::Daemon && l.ready_run == run);
        let idle = self.sessions.get(sid).is_some_and(|s| {
            !s.turn_active() && s.rec.turn != TurnState::Stopping && s.waiter.is_none()
        });
        if !current || !idle {
            return HookReply::Done(None);
        }
        // One kept for a turn that was to end (a release, or the Mac, while the offer stood):
        // no turn comes, so it goes now, as at a turn's end.
        if self.owned_turn_over(sid, Some(run)) {
            self.commit();
            return HookReply::Done(None);
        }
        let r = self.owned_wait(sid);
        self.commit();
        r
    }

    /// Owned session `sid` waits for an instruction, for as long as its process stays (until
    /// `release_after` lets it go), or takes the one queued.
    pub(super) fn owned_wait(&mut self, sid: &str) -> HookReply {
        if !self.rc_is_on(sid) {
            return HookReply::Done(None);
        }
        self.release_waiter(sid);
        let id = self.next_id();
        let (tx, rx) = mpsc::unbounded_channel();
        let Some(s) = self.sessions.get_mut(sid) else {
            return HookReply::Done(None);
        };
        s.waiter = Some(Waiter {
            id,
            tx,
            delivering: None,
        });
        match self.take_for_delivery(sid) {
            Some(d) => HookReply::Deliver(d),
            None => HookReply::StopWait(StopWait {
                sid: sid.to_owned(),
                waiter: id,
                rx,
            }),
        }
    }

    /// A `Stop` of owned session `sid` is being handled: whether its process goes now (a
    /// release asked for, or the conversation opened at the Mac during the turn), in place
    /// of waiting for the next instruction. `run`: the run of the process that reported it;
    /// one let go of already waits for nothing either.
    pub(super) fn owned_turn_over(&mut self, sid: &str, run: Option<u64>) -> bool {
        let Some(l) = self.owned_launch(sid) else {
            return false;
        };
        if l.held != Held::Daemon || run.is_some_and(|r| r != l.run) {
            return true;
        }
        if l.mac_open && self.owned_still_at_mac(sid) {
            // What was queued meanwhile waits until it is closed at the Mac.
            self.owned_close(sid, Held::Mac, false);
            return true;
        }
        if self.owned_launch(sid).is_some_and(|l| l.release_after_turn) {
            self.discard_queue(sid, Text::busy_releasing());
            self.owned_close(sid, Held::Released, false);
            return true;
        }
        false
    }

    /// Whether the conversation of owned session `sid`, seen opened at the Mac during a turn, is
    /// open there still: Claude Code's session records are read again, since what ends with the
    /// daemon's process, a command it left in the background, say, doesn't come back, and the
    /// watcher's look may be older than the turn at the Mac. Closed there since, the daemon keeps
    /// it. Records that can't be read change nothing.
    fn owned_still_at_mac(&mut self, sid: &str) -> bool {
        let Some(conversation) = sid.strip_prefix("claude:") else {
            return true;
        };
        let dir = self.locations.claude.join("sessions");
        let seen = crate::owned::mac::held_elsewhere(&dir, conversation, &self.owned_pids());
        let Some(l) = self.owned_launch_mut(sid) else {
            return true;
        };
        match seen {
            Seen::Free => {
                tracing::info!(sid, "closed at the Mac before the turn ended");
                l.mac_open = false;
                l.mac = None;
                false
            }
            Seen::Held(hold) => {
                l.mac = Some(hold);
                true
            }
            Seen::Unreadable => true,
        }
    }

    /// Run `run` of session `sid`'s process ended. `why`: it ended on its own (not let go),
    /// with this reason.
    pub fn owned_exited(&mut self, sid: &str, run: u64, why: Option<Text>) {
        // Its driver has accounted for its writes (`owned_written`, `owned_unwritten`) first.
        for l in self
            .launches
            .values_mut()
            .filter(|l| l.rec.owned && l.rec.session_id.as_deref() == Some(sid))
        {
            l.unacked.retain(|_, r| *r != run);
        }
        // Its process is gone, on every path below: nothing is known to run under its pid
        // (a resume isn't refused for it, and a restart doesn't look for it).
        let gone: Vec<String> = self
            .launches
            .values_mut()
            .filter(|l| {
                l.rec.owned
                    && l.rec.session_id.as_deref() == Some(sid)
                    && l.exec_run == run
                    && run > 0
                    && l.rec.exec_pid.is_some()
            })
            .map(|l| {
                l.rec.exec_pid = None;
                l.rec.exec_start = None;
                l.pid = None;
                l.rec.id.clone()
            })
            .collect();
        for lid in &gone {
            self.launch_changed(lid);
        }
        if self.tasks.get(sid).is_some_and(|t| t.run() == run) {
            self.tasks_over(sid);
        }
        if !gone.is_empty() {
            self.commit();
        }
        if self
            .owned_launch(sid)
            .is_some_and(|l| l.first_run <= run && run < l.run && run > 0)
        {
            // A run let go of while the next one waited to start: a turn it hadn't ended is
            // over (the next run starts once this one has exited).
            let turn = self
                .sessions
                .get(sid)
                .is_some_and(|s| s.turn_active() || s.rec.turn == TurnState::Stopping);
            if turn {
                self.set_turn(sid, TurnState::Idle, None);
                self.commit();
            }
            return;
        }
        // The launch the run was of, bound or since ended.
        let Some(l) = self.launches.values_mut().find(|l| {
            l.rec.owned && l.rec.session_id.as_deref() == Some(sid) && l.run == run && run > 0
        }) else {
            return;
        };
        l.pid = None;
        l.rec.exec_pid = None;
        l.rec.exec_start = None;
        let lid = l.rec.id.clone();
        let bound = l.rec.state == LaunchState::Bound;
        let held = bound.then_some(l.held);
        let bind_epoch = l.bind_epoch;
        if !bound && l.held == Held::Releasing {
            // An ended launch's process is gone: the conversation is free.
            l.held = l.releasing_to;
            self.owned_check_free(&lid);
            self.launch_changed(&lid);
            self.commit();
        }
        if matches!(held, Some(Held::Released | Held::Mac)) {
            // Told already.
            return;
        }
        if !bound
            && self
                .sessions
                .get(sid)
                .is_none_or(|s| s.rec.rc || s.rec.rc_epoch != bind_epoch)
        {
            // An ended launch's process, gone only after its session was opened again (at
            // the Mac, or by a resume): what the session has now isn't this process's.
            return;
        }
        if held == Some(Held::Daemon) && why.is_none() {
            // Let go by the driver itself: the daemon stops. The next start finds the turn
            // that was under way, if one was, and says it was interrupted (`recover_owned`).
            tracing::info!(sid, "the run ended with the daemon");
            return;
        }
        self.release_waiter(sid);
        self.close_approvals(sid);
        if let Some(s) = self.sessions.get_mut(sid) {
            s.background.clear();
            s.subagents.clear();
            s.agent_work.clear();
            self.dirty.insert(sid.to_owned());
        }
        let turn = self
            .sessions
            .get(sid)
            .is_some_and(|s| s.turn_active() || s.rec.turn == TurnState::Stopping);
        // A turn that nobody stopped, without a result.
        let cut = held == Some(Held::Daemon)
            && self
                .sessions
                .get(sid)
                .is_some_and(|s| s.turn_active() && !s.rec.aside);
        if held == Some(Held::Daemon) {
            // It ended without being let go: what it was given isn't known to be done.
            let why = why.unwrap_or_else(Text::it_failed);
            tracing::warn!(sid, %why, "the run ended on its own");
            // A Codex thread that never opened (its resume refused, say) wasn't lost.
            let opened = self.owned_launch(sid).is_some_and(|l| l.ready_run == run);
            let elsewhere = !opened
                && self
                    .owned_launch(sid)
                    .is_some_and(|l| l.elsewhere.is_some() || l.archived);
            let mut at_mac = false;
            if let Some(l) = self.owned_launch_mut(sid) {
                // Nothing is left to let go of after the turn; a conversation already open
                // at the Mac is the Mac's.
                at_mac = l.mac_open;
                l.held = if at_mac { Held::Mac } else { Held::Released };
                l.release_after_turn = false;
                l.mac_open = false;
                // Looked for again before it is shown free.
                let id = l.rec.id.clone();
                self.owned_check_free(&id);
                at_mac |= self.launches.get(&id).is_some_and(|l| l.held == Held::Mac);
            }
            let codex = self
                .sessions
                .get(sid)
                .is_some_and(|s| s.rec.agent == Agent::Codex);
            // What was queued waits for a conversation open at the Mac to be closed there.
            if !at_mac {
                let reason = if codex {
                    Text::codex_not_started(&why)
                } else {
                    Text::claude_not_started(&why)
                };
                // Another Codex has the thread, or it is archived: its session says so, and
                // the instruction that it wasn't delivered.
                let reason = if elsewhere { why.clone() } else { reason };
                let dropped = self.discard_queue(sid, reason);
                self.note_undelivered(sid, &dropped);
            }
            let notice = if codex && !opened {
                Text::codex_not_started(&why)
            } else if codex {
                Text::codex_exited(&why)
            } else {
                Text::claude_exited(&why)
            };
            if !elsewhere {
                self.emit(
                    sid,
                    EventBody::notice(NoticeLevel::Warn, "session.exited", notice, None),
                );
            }
            if let Some(lid) = self.owned_launch(sid).map(|l| l.rec.id.clone()) {
                self.launch_changed(&lid);
            }
        }
        if held == Some(Held::Releasing) {
            // Gone: the conversation is free, or the Mac's.
            let l = self.launches.get_mut(&lid).expect("found");
            l.held = l.releasing_to;
            tracing::info!(sid, held = l.held.as_str(), "the run let go of");
            self.owned_check_free(&lid);
            // What waited for it to go starts the next process.
            if self.sessions.get(sid).is_some_and(|s| !s.queue.is_empty()) {
                self.owned_queued(sid);
            }
        }
        self.launch_changed(&lid);
        if turn {
            self.set_turn(sid, TurnState::Idle, None);
        }
        // One whose conversation is open at the Mac is the Mac's.
        if cut && self.held(sid) != Some(Held::Mac) {
            self.note_turn_end(sid, TurnEnd::Failed);
        }
        // Codex: an End that came as the run gave up, which its driver took no notice of, goes
        // on in a run of its own.
        if held == Some(Held::Daemon) && self.ending(sid) {
            self.codex_open_to_end(sid);
        }
        self.commit();
    }

    /// Claude Code took back request `key` of owned session `sid` (`control_cancel_request`:
    /// its turn was interrupted, say). There is no terminal to hand it to: it closes.
    pub fn owned_approval_cancelled(&mut self, sid: &str, key: u64) {
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        if let Some(pos) = s.allowing.iter().position(|a| a.key == key) {
            s.allowing.remove(pos);
        }
        let Some(pos) = s.approvals.iter().position(|a| a.key == key) else {
            self.commit();
            return;
        };
        let a = s.approvals.remove(pos);
        if let Some(n) = a.n {
            let rec = Self::approval_rec(sid, &a, "expired");
            self.ops.push(StoreOp::Approval(rec));
            self.emit(
                sid,
                EventBody::ApprovalResolved {
                    n,
                    decision: ApprovalResolution::Expired,
                    by: None,
                },
            );
        }
        self.show_next_approval(sid);
        self.refresh_turn(sid);
        self.commit();
    }

    /// Interrupts the turn of owned session `sid`'s process.
    pub(super) fn owned_interrupt(&mut self, sid: &str) {
        let Some(l) = self.owned_launch(sid) else {
            return;
        };
        if l.held == Held::Daemon {
            let run = l.run;
            let turn_gen = self.sessions.get(sid).map_or(0, |s| s.rec.turn_gen);
            self.owned_actions.push(OwnedAction::Interrupt {
                sid: sid.to_owned(),
                run,
                turn_gen,
            });
        }
    }

    /// Owned session `sid` went rc off: its process goes, and its launch ends.
    pub(super) fn owned_rc_off(&mut self, sid: &str, reason: &Text) {
        let Some(lid) = self.owned_launch(sid).map(|l| l.rec.id.clone()) else {
            return;
        };
        self.owned_stop(&lid);
        let l = self.launches.get_mut(&lid).expect("bound");
        l.rec.state = LaunchState::Ended;
        if l.rec.reason.is_none() {
            l.rec.reason = Some(reason.clone());
        }
        self.launch_changed(&lid);
    }

    /// What run `run` of owned session `sid` has besides its turn changed (`list`: its
    /// `background_tasks`, as a `Stop` hook's): devices are shown it.
    pub fn owned_background(&mut self, sid: &str, run: u64, list: &Value) {
        let current = self
            .owned_launch(sid)
            .is_some_and(|l| l.run == run && l.held == Held::Daemon);
        if !current || !self.rc_is_on(sid) {
            return;
        }
        self.note_tasks(sid, run, list);
        let list = self.running_background(list);
        let s = self.sessions.get_mut(sid).expect("rc on");
        if s.background != list {
            s.background = list;
            self.dirty.insert(sid.to_owned());
        }
        self.commit();
    }

    /// The driver's timer: owned session `sid` has been idle for `release_after`, with
    /// nothing under way in its process, background tasks and schedules included (the driver
    /// alone tells those). It goes if nothing waits for it here: whether it does. The driver
    /// then closes its input at once.
    pub fn owned_idle(&mut self, sid: &str, run: u64) -> bool {
        let Some(l) = self.owned_launch(sid) else {
            return false;
        };
        if l.run != run || l.held != Held::Daemon {
            return false;
        }
        let Some(s) = self.sessions.get(sid) else {
            return false;
        };
        let busy = s.turn_active()
            || s.rec.turn == TurnState::Stopping
            || !s.approvals.is_empty()
            || !s.queue.is_empty()
            || self.side.asks_run(run)
            || s.waiter.as_ref().is_some_and(|w| w.delivering.is_some());
        if busy {
            return false;
        }
        // Devices aren't told: the next instruction starts a process again, and the
        // conversation can be opened at the Mac meanwhile, as when the daemon holds it.
        tracing::info!(sid, "the conversation was idle; letting it go");
        if let Some(l) = self.owned_launch_mut(sid) {
            // Codex: the driver found nothing running in the thread.
            l.rec.codex_nothing_runs();
        }
        self.owned_close(sid, Held::Released, false);
        self.commit();
        true
    }

    /// The processes the daemon runs for its owned launches, as far as it knows them.
    pub fn owned_pids(&self) -> Vec<u32> {
        self.launches
            .values()
            .filter(|l| l.rec.owned)
            .filter_map(|l| l.pid)
            .collect()
    }

    /// The conversations the Mac-side watcher looks for.
    pub fn owned_watch_list(&self) -> Vec<Watched> {
        self.launches
            .values()
            // Bound, or ended while its session still shows it: a device is shown where the
            // conversation is either way.
            .filter(|l| {
                l.rec.owned
                    && (l.rec.state == LaunchState::Bound
                        || (l.rec.state == LaunchState::Ended
                            && l.rec.session_id.as_deref().is_some_and(|sid| {
                                self.sessions
                                    .get(sid)
                                    .and_then(|s| s.launch.as_ref())
                                    .map(|r| r.id.as_str())
                                    == Some(l.rec.id.as_str())
                            })))
            })
            // A process left from before a restart is followed by itself (`owned_stuck`).
            .filter(|l| l.held != Held::Leftover)
            // A process of the daemon's whose pid isn't known yet can't be told apart.
            .filter(|l| !(l.held == Held::Daemon && l.pid.is_none()))
            .filter_map(|l| {
                let sid = l.rec.session_id.clone()?;
                Some(Watched {
                    conversation: sid.strip_prefix("claude:")?.to_owned(),
                    sid,
                    pid: l.pid,
                    at_mac: l.held == Held::Mac
                        || l.mac_open
                        || (l.held == Held::Releasing && l.releasing_to == Held::Mac),
                    mac: l.mac.clone(),
                    unscanned: l.unscanned,
                })
            })
            .collect()
    }

    /// The watcher saw that a process at the Mac has owned session `sid`'s conversation
    /// (`hold`), or that none has any longer.
    pub fn owned_mac(&mut self, sid: &str, hold: Option<MacHold>) {
        let Some(l) = self.owned_place_mut(sid) else {
            return;
        };
        // Seen before it was closed for a device.
        let gone = l.closed.as_ref().map(|(name, _)| name);
        if gone.is_some() && hold.as_ref().and_then(MacHold::name).as_ref() == gone {
            return;
        }
        let open = hold.is_some();
        let changed = l.mac != hold;
        l.mac = hold.clone();
        let (held, mac_open) = (l.held, l.mac_open);
        if open {
            let again = l.closed.take();
            self.tell_reopened(sid, again);
        }
        match (held, open) {
            (Held::Daemon, true) if !mac_open => {
                let busy = self.owned_busy(sid);
                if busy {
                    // The turn goes on; the process goes when it ends.
                    tracing::info!(sid, "opened at the Mac during a turn");
                    if let Some(l) = self.owned_launch_mut(sid) {
                        l.mac_open = true;
                    }
                    let text = match hold {
                        Some(h) if h.place == Place::ClaudeApp => Text::claude_app_answers(),
                        _ => {
                            self.note_opened(sid);
                            Text::opened_at_mac_waits()
                        }
                    };
                    self.emit(
                        sid,
                        EventBody::notice(NoticeLevel::Warn, "session.at_mac", text, None),
                    );
                } else {
                    tracing::info!(sid, "opened at the Mac");
                    self.owned_close(sid, Held::Mac, false);
                }
            }
            (Held::Daemon, false) if mac_open => {
                // Closed at the Mac before the turn ended: the daemon keeps it.
                tracing::info!(sid, "closed at the Mac during a turn");
                if let Some(l) = self.owned_launch_mut(sid) {
                    l.mac_open = false;
                }
            }
            (Held::Releasing, open) => {
                // Its process is still ending: the conversation goes where it now is. What
                // waited for the Mac starts the next process.
                if let Some(l) = self.owned_place_mut(sid) {
                    l.releasing_to = if open { Held::Mac } else { Held::Released };
                }
                if !open && self.sessions.get(sid).is_some_and(|s| !s.queue.is_empty()) {
                    self.owned_queued(sid);
                }
            }
            (Held::Released, true) => {
                if let Some(l) = self.owned_place_mut(sid) {
                    l.held = Held::Mac;
                    let lid = l.rec.id.clone();
                    self.launch_changed(&lid);
                }
                // What waited for a terminal's hand-off waits, as anything queued while it
                // is open at the Mac, until it is closed there; a hand-off kept for a
                // process stays while that process lives, whichever terminal this is.
                self.mac_handoff_seen_open(sid);
            }
            (Held::Mac, false) => {
                self.mac_calls_over(sid);
                // What was written at the Mac and not followed there is caught up when the
                // daemon opens the conversation again (`catch_up_wanted`), which instructions
                // queued meanwhile do now.
                if let Some(l) = self.owned_place_mut(sid) {
                    l.held = Held::Released;
                    l.mac_open = false;
                    let lid = l.rec.id.clone();
                    self.launch_changed(&lid);
                }
                let opens = self.owned_launch(sid).is_some_and(|l| l.opens_once_free);
                if opens || self.sessions.get(sid).is_some_and(|s| !s.queue.is_empty()) {
                    self.owned_queued(sid);
                }
            }
            (Held::Mac, true) if changed => {
                // What it does there changed: devices are shown it.
                if let Some(lid) = self.owned_place_mut(sid).map(|l| l.rec.id.clone()) {
                    self.launch_changed(&lid);
                }
            }
            _ => {}
        }
        self.close_if_idle(sid);
        self.commit();
    }

    /// `session.take_over`: a device goes on with session `sid`'s conversation, which a terminal
    /// at the Mac has open: the terminal's Claude Code is closed, if it is still the one the
    /// device saw (`t.hold`), at once when it is idle or with `interrupt`, or once it is idle
    /// (`when_idle`; `cancel` takes that back). What is queued then goes to the daemon's process,
    /// as when the user closes it there. `by`: the device, by its name and as `owner_of` has it.
    pub(super) fn session_take_over(
        &mut self,
        id: &str,
        sid: &str,
        by: (String, String),
        t: &denrei_proto::TakeOver,
        cancel: bool,
        sent_at: i64,
    ) -> CommandResult {
        if !self.sessions.contains_key(sid) {
            return CommandResult::err(id, "no_session", Text::unknown_session());
        }
        if self.owned_launch(sid).is_none() {
            return CommandResult::err(id, "not_launched", Text::end_not_launched());
        }
        if let Err(mut r) = self.check_live(sid, sent_at) {
            r.command_id = id.to_owned();
            return r;
        }
        let l = self.owned_launch_mut(sid).expect("checked");
        if cancel {
            // It waits still, or its close is on its way, or over: never both.
            if l.close_when_idle.take().is_none() && (l.closing || l.closed.is_some()) {
                return CommandResult::err(id, "busy", Text::take_over_too_late());
            }
            let lid = l.rec.id.clone();
            self.launch_changed(&lid);
            return CommandResult::ok(id, Some(Text::cancelled()));
        }
        if l.held != Held::Mac {
            return CommandResult::ok(id, Some(Text::taken_over()));
        }
        if l.closing {
            return CommandResult::ok(id, Some(Text::taking_over()));
        }
        let hold = l.mac.clone();
        match hold.as_ref().map(|h| launches::take_over_check(h, t)) {
            Some(Ok(())) => {}
            Some(Err((code, why))) => {
                return launches::not_taken_over(id, code, why, hold.as_ref());
            }
            None => return CommandResult::err(id, "not_allowed", Text::mac_not_closable()),
        }
        let now = self.take_over(sid, t, by);
        CommandResult::ok(
            id,
            Some(if now {
                Text::taking_over()
            } else {
                Text::take_over_when_idle()
            }),
        )
    }

    /// Closes the terminal at the Mac that has session `sid`'s conversation, for device `by`:
    /// now (whether it does), or once it is idle.
    fn take_over(
        &mut self,
        sid: &str,
        t: &denrei_proto::TakeOver,
        (device, owner): (String, String),
    ) -> bool {
        let Some(l) = self.owned_launch_mut(sid) else {
            return false;
        };
        l.close_for = device;
        l.close_by = Some(owner);
        let idle = l.mac.as_ref().is_some_and(|h| h.doing == Doing::Idle);
        let now = idle || t.interrupt;
        if now {
            self.close_now(sid, t.hold.clone(), t.interrupt);
        } else {
            l.close_when_idle = Some(t.hold.clone());
            let lid = l.rec.id.clone();
            tracing::info!(
                sid,
                "to be closed at the Mac for a device once it is idle there"
            );
            self.launch_changed(&lid);
        }
        now
    }

    /// Device `owner` was revoked: no terminal at the Mac is closed for it any more. One whose
    /// close is on its way isn't signalled either, unless it was already
    /// (`take_over_stands`).
    pub(super) fn withdraw_take_overs_of(&mut self, owner: &str) {
        let ids: Vec<String> = self
            .launches
            .values_mut()
            .filter(|l| l.close_by.as_deref() == Some(owner))
            .map(|l| {
                l.close_by = None;
                l.close_when_idle = None;
                // A launch that was to go on from the terminal doesn't open by itself.
                l.opens_once_free = false;
                l.rec.id.clone()
            })
            .collect();
        for id in &ids {
            self.launch_changed(id);
        }
    }

    /// Whether the terminal that has the conversation of launch `lid` is still to be closed,
    /// asked right before it is signalled: the device that asked for it is still paired.
    pub fn take_over_stands(&self, lid: &str) -> bool {
        !self.stopped
            && self
                .launches
                .get(lid)
                .is_some_and(|l| l.closing && l.close_by.is_some())
    }

    fn close_now(&mut self, sid: &str, hold: String, interrupt: bool) {
        let Some(l) = self.owned_launch_mut(sid) else {
            return;
        };
        l.closing = true;
        l.close_when_idle = None;
        let lid = l.rec.id.clone();
        tracing::info!(sid, interrupt, "closing it at the Mac for a device");
        self.owned_actions.push(OwnedAction::CloseAtMac {
            launch: lid.clone(),
            sid: sid.to_owned(),
            conversation: sid.split_once(':').map_or("", |(_, c)| c).to_owned(),
            hold,
            interrupt,
        });
        self.launch_changed(&lid);
    }

    /// What a terminal at the Mac does with session `sid`'s conversation changed: one to be
    /// closed once it is idle is, and nothing else ever in its place.
    fn close_if_idle(&mut self, sid: &str) {
        let Some(l) = self.owned_launch_mut(sid) else {
            return;
        };
        let Some(name) = l.close_when_idle.clone() else {
            return;
        };
        let hold = l.mac.as_ref().filter(|_| l.held == Held::Mac);
        match hold {
            Some(h) if h.name().as_ref() == Some(&name) => {
                if h.doing == Doing::Idle {
                    self.close_now(sid, name, false);
                }
            }
            // (suspended for a while, it is still there)
            Some(h) if h.doing == Doing::Suspended => {}
            _ => {
                l.close_when_idle = None;
                let lid = l.rec.id.clone();
                self.launch_changed(&lid);
            }
        }
    }

    /// How closing the terminal at the Mac (`hold`) that had the conversation of launch `lid` went.
    /// Closed, the conversation goes on as when the user closes it there; else devices are told
    /// why it didn't.
    pub fn owned_closed_at_mac(&mut self, lid: &str, hold: &str, how: Closing) {
        let Some(l) = self.launches.get_mut(lid) else {
            return;
        };
        let Some(sid) = l.rec.session_id.clone() else {
            return;
        };
        l.closing = false;
        let device = l.close_for.clone();
        let gone = matches!(
            how,
            Closing::Closed | Closing::ClosedUnread | Closing::Reopened(_)
        );
        if gone {
            l.closed = Some((hold.to_owned(), Instant::now()));
            self.note_continued(&sid, device);
        }
        // Ended meanwhile, and the conversation resumed by another launch: that one's isn't
        // this one's to change.
        if self.owned_place_mut(&sid).is_none_or(|l| l.rec.id != lid) {
            self.commit();
            return;
        }
        let why = match how {
            Closing::Closed | Closing::Free => {
                self.owned_mac(&sid, None);
                None
            }
            // The watcher takes it up once it can read the records.
            Closing::ClosedUnread => None,
            // Nobody is left to tell.
            Closing::Withdrawn => None,
            // (the watcher saw it closed first, and the daemon's process has it since: whatever
            // the Mac has open now is the watcher's to see)
            Closing::Reopened(h) => {
                if self
                    .owned_place_mut(&sid)
                    .is_some_and(|l| l.held == Held::Mac)
                {
                    self.owned_mac(&sid, Some(h));
                }
                None
            }
            Closing::Kept(h) => {
                let why = if h.doing == Doing::Suspended {
                    Text::mac_suspended()
                } else if h.process.is_none() {
                    Text::mac_not_closable()
                } else if h.doing == Doing::Idle {
                    Text::mac_changed()
                } else {
                    Text::mac_working()
                };
                self.owned_mac(&sid, Some(h));
                Some(why)
            }
            Closing::NotEnded => Some(Text::mac_not_ended()),
            Closing::Unreadable => Some(Text::records_unreadable()),
        };
        self.launch_changed(lid);
        if let Some(why) = why {
            tracing::warn!(sid, %why, "not closed at the Mac");
            self.emit(
                &sid,
                EventBody::notice(NoticeLevel::Warn, "session.take_over_failed", why, None),
            );
        }
        self.commit();
    }

    /// Session `sid`'s conversation is open at the Mac: right after it was closed there for a
    /// device (`closed`), devices are told. It isn't closed a second time by itself.
    fn tell_reopened(&mut self, sid: &str, closed: Option<(String, Instant)>) {
        if closed.is_some_and(|(_, at)| at.elapsed() < REOPENED_WITHIN) {
            tracing::info!(
                sid,
                "opened at the Mac again right after it was closed there"
            );
            self.emit(
                sid,
                EventBody::notice(
                    NoticeLevel::Warn,
                    "session.reopened_at_mac",
                    Text::mac_reopened(),
                    None,
                ),
            );
        }
    }

    /// Whether nothing at the Mac is known to have session `sid`'s conversation (tests).
    #[cfg(test)]
    pub fn mac_unseen(&self, sid: &str) -> bool {
        self.owned_launch(sid).is_none_or(|l| l.mac.is_none())
    }

    /// The transcript of owned session `sid`, for the driver of its run `run`.
    pub fn owned_transcript(&self, sid: &str, run: u64) -> Option<String> {
        self.owned_launch(sid).filter(|l| l.run == run)?;
        self.sessions.get(sid)?.rec.transcript_path.clone()
    }

    /// How much of its transcript run `run` of owned session `sid` was caught up with as it
    /// opened, and the mark of that place. `None`: it wasn't.
    pub fn owned_caught_up(&self, sid: &str, run: u64) -> Option<(u64, Option<String>)> {
        self.owned_launch(sid).filter(|l| l.caught_up_run == run)?;
        let s = self.sessions.get(sid)?;
        Some((s.rec.transcript_offset, s.rec.transcript_file.clone()))
    }

    /// Right before the instruction offered to run `run` of owned session `sid` was written,
    /// the driver found that the process can't take it: the Mac has the conversation
    /// (`hold`), or had it since the process last knew all of it, which would have the
    /// process go on without what was said there. The process goes; the instruction stays
    /// queued, and waits for the Mac or starts the next process, which knows it all.
    pub fn owned_replace(&mut self, sid: &str, run: u64, hold: Option<MacHold>) {
        let current = self
            .owned_launch(sid)
            .is_some_and(|l| l.run == run && l.held == Held::Daemon);
        if !current {
            return;
        }
        if let Some(s) = self.sessions.get_mut(sid) {
            s.waiter = None;
        }
        match hold {
            Some(hold) => {
                tracing::info!(sid, run, "taken up at the Mac before a write");
                if let Some(l) = self.owned_launch_mut(sid) {
                    l.mac = Some(hold);
                    let again = l.closed.take();
                    self.tell_reopened(sid, again);
                }
                self.owned_close(sid, Held::Mac, false);
                self.tell_queued_for_mac(sid);
            }
            None => {
                tracing::info!(
                    sid,
                    run,
                    "the Mac went on with the conversation since; starting anew"
                );
                self.owned_close(sid, Held::Released, false);
                self.owned_queued(sid);
            }
        }
        self.commit();
    }

    /// Tells devices of each instruction queued for owned session `sid` that it waits for the
    /// Mac.
    pub(super) fn tell_queued_for_mac(&mut self, sid: &str) {
        let Some(s) = self.sessions.get(sid) else {
            return;
        };
        let ids: Vec<String> = s.queue.iter().map(|p| p.command_id.clone()).collect();
        for (i, id) in ids.into_iter().enumerate() {
            let text = self.queued_for_mac_text(sid);
            self.emit(
                sid,
                EventBody::prompt_state(id, PromptState::Queued, Some(text), Some(i + 1)),
            );
        }
    }

    /// A process at the Mac wrote to owned session `sid`'s conversation beside run `run`
    /// (`since`). What it said that the mirroring of the run's turn passed is shown as the
    /// PC's, and devices are told when both answered at once: the conversation split, and
    /// Claude Code goes on from what was written last.
    pub fn owned_beside(&mut self, sid: &str, run: u64, since: transcript::Since) {
        if self.owned_launch(sid).is_none_or(|l| l.run != run) || !self.rc_is_on(sid) {
            return;
        }
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        let passed = s.rec.transcript_offset;
        s.mac_echo = false;
        let items: Vec<_> = since
            .items
            .into_iter()
            .filter(|(end, _)| *end <= passed)
            .map(|(_, i)| i)
            .collect();
        if !items.is_empty() {
            let open = self.mirror_mac_items(sid, items, false);
            if let Some(s) = self.sessions.get_mut(sid) {
                s.rec.transcript_reply_at = open.then_some(passed);
                self.dirty.insert(sid.to_owned());
            }
        }
        if since.split {
            self.tell_answered_twice(sid);
        }
        self.commit();
    }

    fn tell_answered_twice(&mut self, sid: &str) {
        tracing::warn!(sid, "answered here and at the Mac at the same time");
        self.emit(
            sid,
            EventBody::notice(
                NoticeLevel::Warn,
                "session.answered_twice",
                Text::answered_twice(),
                None,
            ),
        );
    }

    /// Run `run` of owned session `sid`'s process ended, knowing all of the conversation that
    /// `knew` says.
    pub fn owned_knew(&mut self, sid: &str, run: u64, knew: transcript::Knows) {
        if let Some(l) = self.owned_launch_mut(sid)
            && l.first_run <= run
            && run <= l.run
        {
            l.knew = Some(knew);
        }
    }

    /// The transcript of owned session `sid`, and what the daemon's last process of it knew: to
    /// be compared with what was written since (`crate::owned::look_back`). As the next process
    /// starts (`starts`), for the last time.
    pub fn owned_look_back(
        &mut self,
        sid: &str,
        starts: bool,
    ) -> Option<(String, transcript::Knows)> {
        let path = self.sessions.get(sid)?.rec.transcript_path.clone()?;
        let l = self.owned_launch_mut(sid)?;
        let knew = if starts {
            l.knew.take()
        } else {
            l.knew.clone()
        };
        Some((path, knew?))
    }

    /// What was written since is `since`. Once somebody else said something, there is nothing
    /// more to compare: it follows what the daemon's process said, or the conversation split,
    /// which is told.
    pub fn owned_looked_back(&mut self, sid: &str, since: transcript::Since, starts: bool) {
        let Some(l) = self.owned_launch_mut(sid) else {
            return;
        };
        if !starts {
            // (told already, by a look at the same time)
            if l.knew.is_none() {
                return;
            }
            l.knew = (!since.mac).then_some(since.known);
        }
        if since.split {
            self.tell_answered_twice(sid);
        }
        self.commit();
    }

    /// The directory the conversation of owned session `sid` runs in, as it is known.
    pub(super) fn owned_dir(&self, sid: &str) -> Option<crate::launch::DirMark> {
        self.owned_launch(sid)?.rec.dir.clone()
    }

    /// `owned_dir` (tests).
    #[cfg(test)]
    pub fn runs_in(&self, sid: &str) -> Option<crate::launch::DirMark> {
        self.owned_dir(sid)
    }

    /// As with a launch stored before its directory was kept (tests).
    #[cfg(test)]
    pub fn forget_dir(&mut self, sid: &str) {
        if let Some(l) = self.owned_launch_mut(sid) {
            l.rec.dir = None;
        }
    }

    /// Run `run` of owned Claude Code session `sid` runs in directory `dir`: kept, so that a
    /// later process or a fork starts in no other put at its path since. The one known at that
    /// path stands: the process still runs in it if it was replaced meanwhile.
    pub fn owned_runs_in(&mut self, sid: &str, run: u64, dir: crate::launch::DirMark) {
        let Some(l) = self.owned_launch_mut(sid).filter(|l| l.run == run) else {
            return;
        };
        if l.rec.dir.as_ref().is_some_and(|d| d.path == dir.path) {
            return;
        }
        l.rec.dir = Some(dir);
        let lid = l.rec.id.clone();
        self.launch_changed(&lid);
        self.commit();
    }

    /// Claude Code began a turn in owned session `sid` (`system/init`): where it runs, and
    /// its permission mode.
    pub fn owned_init(&mut self, sid: &str, run: u64, cwd: Option<&str>, mode: Option<&str>) {
        if let Some(cwd) = cwd.filter(|c| !c.is_empty()) {
            let path = crate::launch::history::claude_transcript_path(&self.locations, cwd, sid);
            if let Some(s) = self.sessions.get_mut(sid)
                && (s.rec.cwd != cwd || s.rec.transcript_path.is_none())
            {
                s.rec.cwd = cwd.to_owned();
                if s.rec.transcript_path.is_none() || s.rec.transcript_offset == 0 {
                    s.rec.transcript_path = path;
                }
                self.dirty.insert(sid.to_owned());
            }
        }
        if let Some(mode) = mode {
            self.owned_mode(sid, run, mode);
        }
        // Begun: a later process resumes it.
        if let Some(l) = self.owned_launch_mut(sid)
            && !l.rec.owned_started
        {
            l.rec.owned_started = true;
            let lid = l.rec.id.clone();
            self.launch_changed(&lid);
        }
        self.own_turn(sid, run);
        self.commit();
    }

    /// Run `run` of Claude Code reported its permission mode: the launch's settings say so
    /// (an approved plan switches it, for one). A process being let go of, or gone, says
    /// nothing of what the next one runs with.
    pub fn owned_mode(&mut self, sid: &str, run: u64, mode: &str) {
        let Some(l) = self
            .owned_launch_mut(sid)
            .filter(|l| l.run == run && l.held == Held::Daemon)
        else {
            return;
        };
        // A change of it asked and not yet answered: what is reported may be from before it,
        // and the answer says what the process runs with.
        let i = crate::owned::Setting::Mode.index();
        if l.setting_sent[i] > l.setting_answered[i] {
            return;
        }
        let now = match mode {
            // Claude Code's own name for denrei's `manual`.
            "default" => match l.rec.settings.mode.as_deref() {
                None | Some("manual") => return,
                Some(_) => "manual",
            },
            m if crate::launch::settings::CLAUDE_MODES.contains(&m) => m,
            // Unsafe modes are caught by the hooks' check; others aren't named in settings.
            _ => return,
        };
        if l.rec.settings.mode.as_deref() == Some(now) {
            return;
        }
        l.rec.settings.mode = Some(now.to_owned());
        let lid = l.rec.id.clone();
        self.launch_changed(&lid);
        self.commit();
    }

    /// As if a change of the mode were on its way to the process.
    #[cfg(test)]
    pub(crate) fn mode_on_its_way(&mut self, sid: &str) {
        let l = self.owned_launch_mut(sid).unwrap();
        l.settings_seq += 1;
        l.setting_sent[crate::owned::Setting::Mode.index()] = l.settings_seq;
    }

    /// Whether a change of `setting` is still to be taken by run `run`'s process, but for change
    /// `but`, which the driver sees to itself.
    pub fn owned_changing(
        &self,
        sid: &str,
        run: u64,
        setting: crate::owned::Setting,
        but: Option<u64>,
    ) -> bool {
        let i = setting.index();
        self.owned_launch(sid)
            .filter(|l| l.run == run && l.held == Held::Daemon)
            .is_some_and(|l| l.setting_sent[i] > l.setting_answered[i].max(but.unwrap_or(0)))
    }

    /// The last change of `setting` in owned session `sid`.
    pub fn owned_change(&self, sid: &str, setting: crate::owned::Setting) -> u64 {
        self.owned_launch(sid)
            .map_or(0, |l| l.setting_seqs[setting.index()])
    }

    /// Run `run` was started with no mode chosen, and runs in `mode`, the terminal's: the launch
    /// keeps it, so that devices see it and its later processes run in it too.
    /// `seq`: the change of the settings that left it to that, if one did.
    pub fn owned_mode_open(&mut self, sid: &str, run: u64, mode: &str, seq: Option<u64>) {
        let Some(l) = self
            .owned_launch_mut(sid)
            .filter(|l| l.run == run && l.held == Held::Daemon)
        else {
            return;
        };
        let i = crate::owned::Setting::Mode.index();
        l.setting_answered[i] = l.setting_answered[i].max(seq.unwrap_or(0));
        // Another change of it is on its way to the process.
        if l.rec.settings.mode.is_some() {
            return;
        }
        l.rec.settings.mode = Some(mode.to_owned());
        let lid = l.rec.id.clone();
        self.launch_changed(&lid);
        self.commit();
    }

    /// Claude Code named owned session `sid` (`/rename`, or its own title).
    pub fn owned_title(&mut self, sid: &str, title: &str) {
        self.note_title(sid, title);
        self.commit();
    }

    /// The Claude Code sessions whose last reply's model is to be looked for in the transcript:
    /// each with the transcript and the conversation's id.
    pub fn models_wanted(&self) -> Vec<(String, String, String)> {
        self.sessions
            .iter()
            .filter_map(|(sid, s)| {
                self.owned_launch(sid).filter(|l| {
                    l.model_reads > 0
                        && l.rec.agent == Agent::Claude
                        && l.rec.state == LaunchState::Bound
                })?;
                let path = s.rec.transcript_path.clone()?;
                Some((sid.clone(), path, s.rec.agent_session_id.clone()))
            })
            .collect()
    }

    /// Applies a read of `models_wanted`, unless a reply came meanwhile. `None`: it didn't
    /// finish in time, and is made again a few times.
    pub fn model_read(&mut self, sid: &str, read: Option<Option<String>>) {
        let Some(l) = self.owned_launch_mut(sid).filter(|l| l.model_reads > 0) else {
            return;
        };
        match read {
            Some(model) => {
                l.model_reads = 0;
                if let Some(m) = model {
                    self.note_model(sid, m);
                }
            }
            None => l.model_reads -= 1,
        }
        self.commit();
    }

    /// A reply in owned session `sid`'s conversation came from `model`.
    pub(super) fn note_model(&mut self, sid: &str, model: String) {
        let Some(l) = self.owned_launch_mut(sid) else {
            return;
        };
        l.model_reads = 0;
        if l.model.as_ref() == Some(&model) {
            return;
        }
        l.model = Some(model);
        self.show_runs(sid);
    }

    /// Owned session `sid`'s summary says what it runs with.
    fn show_runs(&mut self, sid: &str) {
        let Some(shown) = self.owned_launch(sid).map(|l| l.shown_ref()) else {
            return;
        };
        if let Some(s) = self.sessions.get_mut(sid)
            && s.launch
                .as_ref()
                .is_some_and(|r| r.id == shown.id && *r != shown)
        {
            s.launch = Some(shown);
            self.dirty.insert(sid.to_owned());
        }
    }

    /// Run `run`'s process, or thread, says that it runs with `runs`: what it leaves out isn't
    /// known.
    pub fn owned_runs(&mut self, sid: &str, run: u64, runs: LaunchSettings) {
        let Some(l) = self
            .owned_launch_mut(sid)
            .filter(|l| l.run == run && l.held == Held::Daemon)
        else {
            return;
        };
        l.effort = runs.effort;
        l.mode = runs.mode;
        if runs.model.is_some() {
            l.model = runs.model;
            l.model_reads = 0;
        }
        self.show_runs(sid);
        self.commit();
    }

    /// A reply of run `run`'s process came from `model`.
    pub fn owned_model(&mut self, sid: &str, run: u64, model: String) {
        if self
            .owned_launch(sid)
            .is_some_and(|l| l.run == run && l.held == Held::Daemon)
        {
            self.note_model(sid, model);
            self.commit();
        }
    }

    /// Subagent `agent`'s call `id` in run `run`'s process has no result, nor will have one.
    pub fn owned_call_lost(&mut self, sid: &str, run: u64, agent: &str, id: String) {
        if self
            .owned_launch(sid)
            .is_none_or(|l| l.run != run || l.held != Held::Daemon)
        {
            return;
        }
        self.agent_called(sid, agent, &id);
        if self.rc_is_on(sid) {
            self.mac_call_lost(sid, id);
        }
        self.commit();
    }

    /// Assistant text the process wrote outside the transcript's mirror (an
    /// `AskUserQuestion`'s questions, put as text).
    pub fn owned_text(&mut self, sid: &str, text: &str) {
        if !self.rc_is_on(sid) || text.trim().is_empty() {
            return;
        }
        let markdown = self.clip(&self.redactor.text(text), MAX_EVENT_TEXT);
        self.emit(
            sid,
            EventBody::MessageAssistant {
                is_final: false,
                markdown,
                files: vec![],
            },
        );
        self.commit();
    }

    /// `/compact` compacted owned session `sid`'s conversation, from `before` tokens to
    /// `after`.
    pub fn owned_compacted(&mut self, sid: &str, before: Option<u64>, after: Option<u64>) {
        if !self.rc_is_on(sid) {
            return;
        }
        let text = match (before, after) {
            (Some(b), Some(a)) => Text::compacted(b, a),
            _ => Text::compacted_plain(),
        };
        self.emit(
            sid,
            EventBody::notice(NoticeLevel::Info, "command.compacted", text, None),
        );
        self.commit();
    }

    /// Claude Code went on as a new conversation (`/clear`): the session it was is over.
    pub fn owned_reset(&mut self, sid: &str) {
        tracing::info!(sid, "the conversation was cleared");
        self.owned_over(sid, Text::conversation_cleared());
    }

    /// The conversation of owned session `sid` can't go on (`why`): its launch ends, and
    /// the session is set rc off, so nothing starts it again.
    pub fn owned_over(&mut self, sid: &str, why: Text) {
        let Some(lid) = self.owned_launch(sid).map(|l| l.rec.id.clone()) else {
            return;
        };
        self.owned_stop(&lid);
        let dropped = self.rc_off(sid, Origin::Pc, why.clone());
        self.note_undelivered(sid, &dropped);
        if let Some(l) = self.launches.get_mut(&lid) {
            l.rec.state = LaunchState::Ended;
            l.rec.reason = Some(why);
        }
        self.launch_changed(&lid);
        self.commit();
    }

    /// Claude Code didn't take a setting: the launch's goes back to `back`, the value the
    /// process runs with (`None`: a later change of it is still to be answered).
    pub fn owned_settings_failed(
        &mut self,
        sid: &str,
        run: u64,
        setting: crate::owned::Setting,
        seq: u64,
        back: Option<Option<String>>,
        why: Text,
    ) {
        // Only the current process's word counts: one being let go of, or gone, says
        // nothing of what the next start runs with.
        let Some(l) = self
            .owned_launch_mut(sid)
            .filter(|l| l.run == run && l.held == Held::Daemon)
        else {
            return;
        };
        let i = setting.index();
        l.setting_answered[i] = l.setting_answered[i].max(seq);
        // Only the latest change of the setting goes back: a later one stands.
        if l.setting_seqs[setting.index()] == seq {
            l.setting_refused[setting.index()] = true;
            if let Some(value) = back {
                setting.set(&mut l.rec.settings, value);
            }
        }
        let lid = l.rec.id.clone();
        self.launch_changed(&lid);
        self.emit(
            sid,
            EventBody::notice(
                NoticeLevel::Warn,
                "launch.settings_failed",
                Text::claude_settings_refused(&why),
                Some(lid),
            ),
        );
        self.commit();
    }

    /// Run `run` of owned session `sid` took change `seq` of `setting`, to `value`. The
    /// launch's settings already say so, unless the latest change of it was refused: what
    /// the process took then is what it runs with, and is kept.
    pub fn owned_settings_taken(
        &mut self,
        sid: &str,
        run: u64,
        setting: crate::owned::Setting,
        seq: u64,
        value: Option<String>,
    ) {
        let Some(l) = self
            .owned_launch_mut(sid)
            .filter(|l| l.run == run && l.held == Held::Daemon)
        else {
            return;
        };
        let i = setting.index();
        l.setting_answered[i] = l.setting_answered[i].max(seq);
        // The latest change, or one after which the latest was refused: what the process runs
        // with is what is saved.
        let stands = l.setting_seqs[i] == seq || l.setting_refused[i];
        if !stands || setting.get(&l.rec.settings) == value {
            return;
        }
        setting.set(&mut l.rec.settings, value);
        let lid = l.rec.id.clone();
        self.launch_changed(&lid);
        self.commit();
    }

    /// `launch.settings` of owned session `sid`: in place, between turns or during one.
    pub(super) fn owned_settings(
        &mut self,
        command_id: &str,
        lid: &str,
        sid: &str,
        new: LaunchSettings,
    ) -> CommandResult {
        let Some(l) = self.launches.get_mut(lid) else {
            return CommandResult::err(command_id, "not_launched", Text::settings_not_launched());
        };
        let prev = std::mem::replace(&mut l.rec.settings, new.clone());
        // Numbered, so that the answer to an earlier change of a setting never undoes this
        // one (`owned_settings_failed`).
        l.settings_seq += 1;
        let seq = l.settings_seq;
        for s in crate::owned::Setting::ALL {
            if s.get(&new) != s.get(&prev) {
                l.setting_seqs[s.index()] = seq;
                l.setting_refused[s.index()] = false;
            }
        }
        let (held, run) = (l.held, l.run);
        if held == Held::Daemon {
            for s in crate::owned::Setting::ALL {
                if s.get(&new) != s.get(&prev) {
                    l.setting_sent[s.index()] = seq;
                }
            }
        }
        if held != Held::Mac && new.model != prev.model {
            // The next reply says which one it is.
            (l.model, l.model_reads) = (None, 0);
        }
        if held != Held::Mac {
            if new.model != prev.model || new.effort != prev.effort {
                l.effort = None;
            }
            if new.mode != prev.mode {
                l.mode = None;
            }
        }
        self.launch_changed(lid);
        if held == Held::Daemon {
            self.owned_actions.push(OwnedAction::Settings {
                sid: sid.to_owned(),
                run,
                settings: new,
                prev,
                seq,
            });
        }
        let (notice, result) = match self.launches.get(lid).map(|l| l.rec.agent) {
            Some(Agent::Codex) => (Text::codex_settings_changed(), Text::next_turn()),
            // The Mac's process has settings of its own.
            _ if held == Held::Mac => {
                (Text::claude_settings_later(), Text::claude_settings_later())
            }
            _ => (Text::claude_settings_taken(), Text::claude_settings_taken()),
        };
        self.emit(
            sid,
            EventBody::notice(
                NoticeLevel::Info,
                "launch.settings_changed",
                notice,
                Some(lid.to_owned()),
            ),
        );
        tracing::info!(sid, launch = %lid, "launch settings changed");
        CommandResult::ok(command_id, Some(result))
    }

    /// `session.release`: the daemon lets owned session `sid`'s process go, now if it is
    /// idle, else when its turn ends (or now, `interrupt`ing the turn).
    pub(super) fn session_release(
        &mut self,
        command_id: &str,
        sid: &str,
        interrupt: bool,
        sent_at: i64,
    ) -> CommandResult {
        self.let_go(command_id, sid, interrupt, sent_at, false)
    }

    /// `session_release`, or, for a hand-off to a terminal (`to_terminal`), the same but that
    /// what is queued waits there, as for any conversation open at the Mac.
    pub(super) fn let_go(
        &mut self,
        command_id: &str,
        sid: &str,
        interrupt: bool,
        sent_at: i64,
        to_terminal: bool,
    ) -> CommandResult {
        if !self.sessions.contains_key(sid) {
            return CommandResult::err(command_id, "no_session", Text::unknown_session());
        }
        // As devices are shown it: one not looked for since a restart is answered once the
        // watcher has (`owned_scanned`).
        let Some(held) = self.owned_launch(sid).map(|l| l.shown_held()) else {
            return CommandResult::err(command_id, "not_launched", Text::end_not_launched());
        };
        if let Err(mut r) = self.check_live(sid, sent_at) {
            r.command_id = command_id.to_owned();
            return r;
        }
        // Free as far as the daemon knows: the records are read again before the command is
        // given.
        let held = if held == Held::Released
            && let Some(lid) = self.owned_launch(sid).map(|l| l.rec.id.clone())
        {
            self.owned_check_free(&lid);
            let now = self.launches[&lid].shown_held();
            if now != held {
                self.launch_changed(&lid);
            }
            now
        } else {
            held
        };
        // The command that opens it at the Mac is given only once the daemon's process is
        // gone (in the result, or in the summary then), and never while it is open there
        // already.
        match held {
            Held::Released => {
                let hint = resume_hint(sid).unwrap_or_default();
                let mut r = CommandResult::ok(command_id, Some(Text::released(&hint)));
                r.data = Some(json!({"held": held.as_str(), "attach_hint": hint}));
                return r;
            }
            Held::Mac | Held::Leftover => {
                let text = match held {
                    Held::Mac => Text::open_at_mac(),
                    _ => self.owned_leftover_text(sid),
                };
                let mut r = CommandResult::ok(command_id, Some(text));
                r.data = Some(json!({"held": held.as_str()}));
                return r;
            }
            Held::Daemon | Held::Releasing => {}
        }
        let waiting = |text: Text| {
            let mut r = CommandResult::ok(command_id, Some(text));
            r.data = Some(json!({"held": held.as_str()}));
            r
        };
        if held == Held::Releasing {
            // What was queued for the next process goes, as it would from the process.
            if !to_terminal {
                self.discard_queue(sid, Text::busy_releasing());
            }
            return waiting(Text::releasing());
        }
        let busy = self.owned_busy(sid);
        if !to_terminal {
            self.discard_queue(sid, Text::busy_releasing());
        }
        if busy && !interrupt {
            if let Some(l) = self.owned_launch_mut(sid) {
                l.release_after_turn = true;
            }
            return waiting(Text::release_after_turn());
        }
        // Interrupted as Stop does it, before the process is let go of.
        if self.sessions[sid].turn_active() {
            self.stop_running_turn("denrei", sid);
        }
        self.owned_close(sid, Held::Released, false);
        let mut r = waiting(Text::releasing());
        r.data = Some(json!({"held": Held::Releasing.as_str()}));
        r
    }

    /// Why an instruction to owned session `sid` can't be taken now, if it can't.
    pub(super) fn owned_refusal(&self, command_id: &str, sid: &str) -> Option<CommandResult> {
        let l = self.owned_launch(sid)?;
        if l.rec.stop_pending {
            return Some(CommandResult::err(
                command_id,
                "busy",
                Text::session_ending(),
            ));
        }
        if l.held == Held::Leftover {
            return Some(CommandResult::err(
                command_id,
                "busy",
                self.owned_leftover_text(sid),
            ));
        }
        if let Some(e) = l.elsewhere() {
            let mut r = CommandResult::err(command_id, "busy", Text::codex_open_in_app());
            r.data = Some(json!({"mac": launches::codex_elsewhere(e)}));
            return Some(r);
        }
        if l.archived() {
            return Some(CommandResult::err(
                command_id,
                "busy",
                Text::codex_archived(),
            ));
        }
        if l.release_after_turn {
            return Some(CommandResult::err(
                command_id,
                "busy",
                Text::busy_releasing(),
            ));
        }
        None
    }

    /// An instruction was queued for owned session `sid`: a process that isn't running
    /// starts. Whether one was started.
    pub(super) fn owned_queued(&mut self, sid: &str) -> bool {
        // One whose process is still ending starts again once it is gone. One open at the
        // Mac, or being handed to a terminal, waits for that to end (`owned_mac`,
        // `mac_handoff_ended`).
        if !matches!(self.held(sid), Some(Held::Released | Held::Releasing))
            || self.owned_queued_for_mac(sid)
        {
            return false;
        }
        // A process left from before a restart is dealt with first: the instruction waits
        // for that, and starts a process only if it is gone (`owned_leftovers_settled`).
        if !self.owned_leftover_due(sid) {
            self.owned_open(sid);
        }
        true
    }

    /// Whether a process of conversation `sid` left from before a restart is still to be
    /// dealt with by the driver.
    fn owned_leftover_due(&self, sid: &str) -> bool {
        self.launches.values().any(|l| {
            l.rec.owned
                && l.rec.session_id.as_deref() == Some(sid)
                && l.held == Held::Releasing
                && l.run == 0
                && l.pid.is_some()
        })
    }

    /// `/compact` (`session.command`) of owned session `sid`: queued as an instruction, which
    /// Claude Code's process runs as the command when it is next idle (its
    /// `compact_boundary` then says how far it compacted, `owned_compacted`), and which a
    /// Codex thread runs as `thread/compact/start` in place of a turn.
    pub(super) fn owned_compact(
        &mut self,
        cmd: &Command,
        sid: &str,
        device: &str,
        owner: &str,
        args: &str,
    ) -> CommandResult {
        let id = cmd.command_id.as_str();
        if self.held(sid).is_none() {
            return CommandResult::err(id, "not_launched", Text::command_launched_only());
        }
        if let Some(r) = self.owned_refusal(id, sid) {
            return r;
        }
        let limit = self.cfg.queue_limit;
        let s = self.sessions.get_mut(sid).expect("checked");
        let agent = s.rec.agent;
        if s.queue.len() >= limit {
            return CommandResult::err(id, "queue_full", Text::queue_full(s.queue.len()));
        }
        let command = denrei_proto::PromptCommand {
            name: "compact".to_owned(),
            args: args.to_owned(),
        };
        let p = PromptRec {
            command_id: id.to_owned(),
            session_id: sid.to_owned(),
            device_id: device.to_owned(),
            text: command.text(agent),
            attachments: Vec::new(),
            sent_at: cmd.sent_at,
            received_at: now_ms(),
            state: PromptRowState::Queued,
            owner: owner.to_owned(),
            command: Some(command),
        };
        s.queue.push_back(p.clone());
        let position = s.queue.len();
        let waiting = s.waiter.as_ref().is_some_and(|w| w.delivering.is_none());
        if let Some(w) = &s.waiter {
            let _ = w.tx.send(WaitSignal::Wake);
        }
        self.dirty.insert(sid.to_owned());
        self.ops.push(StoreOp::Prompt(p));
        let at_mac = self
            .owned_queued_for_mac(sid)
            .then(|| self.queued_for_mac_text(sid));
        self.emit(
            sid,
            EventBody::prompt_state(
                id.to_owned(),
                PromptState::Queued,
                at_mac.clone(),
                Some(position),
            ),
        );
        if !waiting {
            self.owned_queued(sid);
        }
        tracing::info!(sid, "compacting an owned session");
        CommandResult::ok(id, Some(at_mac.unwrap_or_else(Text::compacting)))
    }

    /// Daemon restart, for owned launch `lid` (bound or not): a process the previous daemon
    /// ran for it, which a daemon that was killed couldn't end, may still run. One known by
    /// its pid and start time is let go of: it holds the conversation until the driver has
    /// ended it (`owned_leftover_done`), before any start of it. One not known that well
    /// isn't signalled; where the conversation is is checked right before the next start,
    /// as always.
    pub(super) fn owned_leftover(&mut self, lid: &str) {
        let Some(l) = self.launches.get_mut(lid) else {
            return;
        };
        l.held = Held::Released;
        let pid = l.rec.exec_pid.and_then(|p| u32::try_from(p).ok());
        match (pid, l.rec.exec_start.clone()) {
            (Some(pid), Some(start)) => {
                l.held = Held::Releasing;
                l.releasing_to = Held::Released;
                // Its own record isn't the Mac's.
                l.pid = Some(pid);
                self.owned_actions.push(OwnedAction::Leftover {
                    launch: lid.to_owned(),
                    pid,
                    start,
                });
            }
            (pid, _) => {
                if pid.is_some() {
                    tracing::warn!(launch = %lid, "a Claude Code process from before the restart can't be checked; left alone");
                }
                l.rec.exec_pid = None;
                l.rec.exec_start = None;
            }
        }
        self.launch_changed(lid);
    }

    /// Right before launch `lid`'s conversation is shown free (and the command for the Mac
    /// given): Claude Code's session records are read again, as before a start, rather than
    /// trust the watcher's last look. Another process with it open: it is the Mac's. Records
    /// that can't be read: it isn't shown free until the watcher has read them
    /// (`owned_scanned`).
    pub(super) fn owned_check_free(&mut self, lid: &str) {
        let Some(l) = self.launches.get(lid) else {
            return;
        };
        if !(l.rec.owned && l.held == Held::Released && !l.unscanned) {
            return;
        }
        let Some(conversation) = l
            .rec
            .session_id
            .as_deref()
            .and_then(|s| s.strip_prefix("claude:"))
            .map(str::to_owned)
        else {
            return;
        };
        let ours = self.owned_pids();
        // As a request of the Mac's read them off the lock, or read now.
        let seen = match &self.records_seen {
            Some(seen) => crate::owned::mac::held_in(seen.as_deref(), &conversation, &ours),
            None => {
                let dir = self.locations.claude.join("sessions");
                crate::owned::mac::held_elsewhere(&dir, &conversation, &ours)
            }
        };
        let l = self.launches.get_mut(lid).expect("checked");
        match seen {
            Seen::Free => {}
            Seen::Held(hold) => {
                tracing::info!(launch = %lid, "the conversation is open at the Mac");
                l.held = Held::Mac;
                l.mac_open = false;
                l.mac = Some(hold);
            }
            Seen::Unreadable => l.unscanned = true,
        }
    }

    /// The watcher looked for owned session `sid`'s conversation for the first time since a
    /// restart, and found no other process with it open: it is shown where it is.
    pub fn owned_scanned(&mut self, sid: &str) {
        let Some(l) = self.owned_place_mut(sid) else {
            return;
        };
        if !l.unscanned {
            return;
        }
        l.unscanned = false;
        let lid = l.rec.id.clone();
        self.owned_check_free(&lid);
        self.launch_changed(&lid);
        self.commit();
    }

    /// The driver ended process `pid` left from before a restart for launch `lid`, or found
    /// it gone (`gone`), or couldn't end it. One it couldn't end is a process that isn't the
    /// daemon's any more: the conversation is the Mac's while it runs.
    pub fn owned_leftover_done(&mut self, lid: &str, pid: u32, gone: bool) {
        let Some(l) = self.launches.get_mut(lid) else {
            return;
        };
        if gone {
            if l.rec.exec_pid == Some(i64::from(pid)) {
                l.rec.exec_pid = None;
                l.rec.exec_start = None;
            }
        } else if matches!(l.held, Held::Releasing | Held::Leftover) && l.run == 0 {
            // Still there: it stays known by its pid and start time, so the conversation
            // stays held, and the driver looks again (`owned_stuck`).
            l.held = Held::Leftover;
        }
        let sid = l.rec.session_id.clone();
        tracing::info!(launch = %lid, pid, gone, "a Claude Code process from before the restart is dealt with");
        self.launch_changed(lid);
        if let Some(sid) = sid {
            self.owned_leftovers_settled(&sid, pid);
        }
        self.commit();
    }

    /// The launches of conversation `sid` held for a leftover (`pid`, just dealt with) go
    /// where they were going once no leftover of it is still to be dealt with, or stay held
    /// (`Leftover`) while one the driver couldn't end may run. One started again meanwhile
    /// (that start waited for this) is left as it is.
    fn owned_leftovers_settled(&mut self, sid: &str, pid: u32) {
        let ours = |l: &launches::Launch| l.rec.owned && l.rec.session_id.as_deref() == Some(sid);
        for l in self.launches.values_mut().filter(|l| ours(l)) {
            if l.pid == Some(pid) {
                l.pid = None;
            }
        }
        let waiting =
            |l: &launches::Launch| matches!(l.held, Held::Releasing | Held::Leftover) && l.run == 0;
        // A leftover the driver hasn't reported on yet.
        let pending = self.launches.values().any(|l| {
            ours(l) && l.held == Held::Releasing && l.run == 0 && l.rec.exec_pid.is_some()
        });
        if pending {
            return;
        }
        // One it couldn't end holds the conversation for all of them.
        let stuck = self
            .launches
            .values()
            .any(|l| ours(l) && l.held == Held::Leftover && l.rec.exec_pid.is_some());
        let held: Vec<String> = self
            .launches
            .values()
            .filter(|l| ours(l) && waiting(l))
            .map(|l| l.rec.id.clone())
            .collect();
        for id in held {
            let l = self.launches.get_mut(&id).expect("listed");
            l.held = if stuck {
                Held::Leftover
            } else {
                l.releasing_to
            };
            self.owned_check_free(&id);
            self.launch_changed(&id);
        }
        self.owned_ended_settled(sid);
        // What was queued meanwhile waited for this: it starts a process once the leftover
        // is gone, and is dropped with why while one the driver couldn't end may run.
        let queued = self.sessions.get(sid).is_some_and(|s| !s.queue.is_empty());
        if queued {
            match self.held(sid) {
                Some(Held::Leftover) => {
                    let why = self.owned_leftover_text(sid);
                    let dropped = self.discard_queue(sid, why);
                    self.note_undelivered(sid, &dropped);
                }
                // Opened at the Mac meanwhile: it waits until it is closed there.
                Some(Held::Released) => self.owned_open(sid),
                _ => {}
            }
        }
    }

    /// After a restart: session `sid`, ended before it, shows the turn or the stop that was
    /// under way until the process left of it is dealt with. Nothing reports its end: it is
    /// over then (also for one the driver couldn't end, which the launch shows as `Leftover`),
    /// and the session can be closed.
    pub(super) fn owned_ended_settled(&mut self, sid: &str) {
        let due = self.launches.values().any(|l| {
            l.rec.owned && l.rec.session_id.as_deref() == Some(sid) && l.held == Held::Releasing
        });
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        if due || s.rec.rc || s.rec.status != SessionStatus::Active {
            return;
        }
        s.rec.synced = true;
        self.set_turn(sid, TurnState::Idle, None);
    }

    /// The processes left from before a restart that the driver couldn't end, by launch:
    /// it looks again whether each is gone.
    pub fn owned_stuck(&self) -> Vec<(String, u32, String)> {
        self.launches
            .values()
            .filter(|l| l.rec.owned && l.held == Held::Leftover)
            .filter_map(|l| {
                let pid = u32::try_from(l.rec.exec_pid?).ok()?;
                Some((l.rec.id.clone(), pid, l.rec.exec_start.clone()?))
            })
            .collect()
    }

    /// What a device is told of owned session `sid` while a process from before a restart
    /// still holds its conversation.
    fn owned_leftover_text(&self, sid: &str) -> Text {
        let pid = self
            .launches
            .values()
            .filter(|l| l.rec.owned && l.rec.session_id.as_deref() == Some(sid))
            .find_map(|l| l.rec.exec_pid.filter(|_| l.held == Held::Leftover))
            .map(|p| p.to_string())
            .unwrap_or_default();
        Text::leftover_running(&pid)
    }

    /// After a restart: a bound launch whose conversation has a leftover of another (ended)
    /// launch of it isn't free either until that is dealt with.
    pub(super) fn owned_hold_for_leftovers(&mut self) {
        let left: Vec<(String, u32)> = self
            .launches
            .values()
            .filter(|l| l.rec.owned && l.held == Held::Releasing && l.run == 0)
            .filter_map(|l| Some((l.rec.session_id.clone()?, l.pid?)))
            .collect();
        for (sid, pid) in left {
            let ids: Vec<String> = self
                .launches
                .values()
                .filter(|l| {
                    l.rec.owned
                        && l.rec.state == LaunchState::Bound
                        && l.rec.session_id.as_deref() == Some(sid.as_str())
                        && l.held == Held::Released
                        && l.run == 0
                })
                .map(|l| l.rec.id.clone())
                .collect();
            for id in ids {
                let l = self.launches.get_mut(&id).expect("listed");
                l.held = Held::Releasing;
                l.releasing_to = Held::Released;
                // Its record isn't the Mac's.
                l.pid = Some(pid);
                self.launch_changed(&id);
            }
        }
    }

    /// Daemon restart, for bound owned launch `lid`: a turn that was under way was
    /// interrupted, and the conversation goes on at the next instruction (once a process
    /// left from before is gone).
    pub(super) fn recover_owned(&mut self, lid: &str) {
        self.owned_leftover(lid);
        let Some(sid) = self
            .launches
            .get(lid)
            .and_then(|l| l.rec.session_id.clone())
        else {
            return;
        };
        let Some(s) = self.sessions.get_mut(&sid) else {
            return;
        };
        s.rec.synced = true;
        self.dirty.insert(sid.clone());
        if s.rec.agent == Agent::Claude && s.rec.transcript_offset == transcript::FROM_THE_END {
            // The daemon stopped before it had read a conversation it resumed: from its start, still.
            let l = self.launches.get_mut(lid).expect("recovered");
            l.catch_up_start = l.rec.resume.is_some();
        }
        if s.rec.agent == Agent::Codex {
            // A new thread no turn is known to have run in (one may have run at the Mac while
            // the daemon was stopped): Codex is asked at once, by opening it. One it can't
            // open, having no rollout of it, ends its launch then (`owned_over`).
            let l = self.launches.get_mut(lid).expect("recovered");
            let unknown = l.rec.resume.is_none() && !l.rec.turn_ran;
            // Codex unloads a thread no client has open a minute after its last turn, and ends
            // the commands left running in it: one the daemon had open is opened again at
            // once.
            let open = l.rec.codex_open;
            let ending = l.rec.stop_pending;
            l.end_owed = ending;
            // The thread stayed on Codex's app-server, a turn under way included: what was
            // asked on devices went with the daemon, and a turn under way is followed again
            // at once, until it ends.
            let turn = s.rec.turn != TurnState::Idle;
            self.close_approvals(&sid);
            if ending {
                // An End was under way: it goes on.
                self.codex_open_to_end(&sid);
            } else if turn || unknown || open {
                self.owned_open(&sid);
            }
            return;
        }
        if s.rec.turn != TurnState::Idle {
            // One being stopped was over for the user.
            let cut = s.rec.turn != TurnState::Stopping;
            let aside = s.rec.aside;
            self.close_approvals(&sid);
            self.set_turn(&sid, TurnState::Idle, None);
            if aside {
                // It only stood for what a background subagent asked for: no turn was cut,
                // and that the subagent stopped is told by `background_cut`.
                return;
            }
            if cut {
                self.note_turn_end(&sid, TurnEnd::Failed);
            }
            self.emit(
                &sid,
                EventBody::notice(
                    NoticeLevel::Warn,
                    "turn.stopped",
                    Text::turn_interrupted(),
                    None,
                ),
            );
        }
    }
}

/// The id of a new conversation (tests choose it).
fn new_conversation() -> String {
    #[cfg(test)]
    if let Some(id) = NEXT_CONVERSATION.with(|n| n.borrow_mut().take()) {
        return id;
    }
    uuid::Uuid::new_v4().to_string()
}

/// Gives the next new conversation of this thread id `id` (tests).
#[cfg(test)]
pub fn set_next_conversation(id: &str) {
    NEXT_CONVERSATION.with(|n| *n.borrow_mut() = Some(id.to_owned()));
}

#[cfg(test)]
impl Engine {
    pub fn locations(&self) -> crate::launch::Locations {
        self.locations.clone()
    }

    pub fn session_transcript(&self, sid: &str) -> Option<String> {
        self.sessions.get(sid)?.rec.transcript_path.clone()
    }

    pub fn session_approvals(&self, sid: &str) -> usize {
        self.sessions.get(sid).map_or(0, |s| s.approvals.len())
    }

    pub fn session_approval_keys(&self, sid: &str) -> Vec<u64> {
        self.sessions
            .get(sid)
            .map_or_else(Vec::new, |s| s.approvals.iter().map(|a| a.key).collect())
    }

    pub fn stored_codex_work(&self, sid: &str) -> Vec<crate::store::CodexWork> {
        self.owned_launch(sid)
            .map_or_else(Vec::new, |l| l.rec.codex_work.clone())
    }

    pub fn session_turn_gen(&self, sid: &str) -> i64 {
        self.sessions.get(sid).map_or(0, |s| s.rec.turn_gen)
    }
}

#[cfg(test)]
thread_local! {
    /// The id the next new conversation gets.
    pub(super) static NEXT_CONVERSATION: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}
