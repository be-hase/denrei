//! Codex threads the daemon runs for sessions launched from a device
//! (docs/spec/02-agent-adapters.md#codex-1): the thread is on the user's resident Codex
//! app-server, and `crate::owned::codex` is one more client of it, reporting back through
//! the methods here and the owned machinery of `owned.rs`. A new thread has no session until
//! Codex has started it (`codex_bound`); a resumed one is bound at `launch.start`, as a
//! Claude Code conversation is.

use denrei_proto::{LaunchSettings, LaunchState, Text};

use super::owned::Held;
use super::*;
use crate::launch::writers::Elsewhere;
use crate::owned::codex::Unsure;
use crate::owned::{OwnedAction, Spawn};

/// What a thread the driver has just opened does first (`codex_started`).
pub enum CodexStart {
    /// Wait for an instruction, or take the one queued.
    Wait(HookReply),
    /// The session shows a turn that the thread no longer runs (it ended while the daemon
    /// wasn't subscribed): it is over, as at a `Stop`. `known`: Codex's id of that turn, as
    /// stored for it, so a late word of it is past.
    EndTurn { known: Option<String> },
    /// The thread runs a turn: it is followed until it ends. `shown`: the session shows a
    /// turn running already. `known`: Codex's id of that turn and whose it is, as stored
    /// for the turn the session shows (none when it shows none, or the id wasn't known).
    /// `sent`: the id of the instruction sent last, as stored.
    Mirror {
        shown: bool,
        known: Option<(String, String)>,
        sent: Option<String>,
    },
    /// The run is no longer the session's: it goes.
    Gone,
}

/// A turn of the original: what the user wrote (none for images alone), and the replies.
pub type CopiedTurn = (Option<String>, Vec<String>);

/// What a new thread started as a copy of another has of it (`codex_copied`).
pub struct Copied {
    /// The original's thread, and its title.
    pub original: String,
    pub title_of: Option<String>,
    /// The model and effort it ran with last.
    pub model: Option<String>,
    pub effort: Option<String>,
    /// The latest of what was said in it, oldest first, and whether there is more before.
    pub exchanges: Vec<CopiedTurn>,
    pub earlier: bool,
    /// A turn that runs in the original isn't in the copy.
    pub before_turn: bool,
}

/// The session key of a new Codex thread's run until Codex has started the thread.
pub fn unbound_key(lid: &str) -> String {
    format!("launch:{lid}")
}

impl LaunchRec {
    /// Codex: whether something of the session may run in the thread, as far as the daemon
    /// knows: it has the thread open, or let go of it without knowing.
    pub fn codex_unread(&self) -> bool {
        self.codex_open || self.codex_check
    }

    /// Codex: nothing of the session runs in the thread.
    pub(super) fn codex_nothing_runs(&mut self) {
        self.codex_open = false;
        self.codex_check = false;
        self.codex_work.clear();
    }
}

impl Engine {
    /// `launch.start` of Codex. A thread it resumes is bound at once, as a Claude Code
    /// conversation is, and opened. A new thread is started by the driver first, and the
    /// launch binds once Codex has (`codex_bound`). `title`: the session's name. `by`: another
    /// Codex that has the thread it resumes: the session is only read here then, as `writers::watch`
    /// follows it, and what was sent with it goes back to the device.
    pub(super) fn codex_launch_start(
        &mut self,
        lid: &str,
        title: Option<String>,
        by: Option<Elsewhere>,
    ) {
        let rec = self.launches[lid].rec.clone();
        if let Some(thread) = &rec.resume {
            let sid = format!("codex:{thread}");
            // Where the session's mirroring of the thread stopped, if it has one: the
            // catch-up as the thread opens reads on from there (`catch_up_wanted`).
            let mirrored = self.sessions.get(&sid).and_then(|s| {
                let path = s.rec.transcript_path.clone()?;
                Some((path, s.rec.transcript_offset, s.rec.transcript_file.clone()))
            });
            self.connect(Agent::Codex, &sid, &rec.cwd, None);
            if let Some((path, offset, file)) = mirrored
                && let Some(s) = self.sessions.get_mut(&sid)
            {
                s.rec.transcript_path = Some(path);
                s.rec.transcript_offset = offset;
                s.rec.transcript_file = file;
            }
            self.codex_bind(lid, &sid, None, title);
            if by.is_some() {
                let l = self.launches.get_mut(lid).expect("stored");
                l.held = Held::Released;
                l.elsewhere = by;
                self.launch_changed(lid);
                let dropped = self.discard_queue(&sid, Text::codex_open_in_app());
                self.note_undelivered(&sid, &dropped);
                return;
            }
            self.owned_open(&sid);
            if self
                .launches
                .get(lid)
                .is_some_and(|l| l.held != Held::Daemon)
            {
                self.launch_changed(lid);
            }
            return;
        }
        self.owned_last_run += 1;
        let run = self.owned_last_run;
        let allow_unsafe = self.cfg.allow_unsafe_modes;
        let l = self.launches.get_mut(lid).expect("stored");
        l.held = Held::Daemon;
        l.run = run;
        l.first_run = run;
        let copy_of = l.copy_of.clone();
        self.owned_actions.push(OwnedAction::Open(Spawn {
            agent: Agent::Codex,
            sid: unbound_key(lid),
            launch: lid.to_owned(),
            run,
            conversation: String::new(),
            cwd: rec.cwd.clone(),
            worktree: rec.worktree,
            resume: false,
            copy_of,
            name: title,
            settings: rec.settings.clone(),
            allow_unsafe,
            check_idle: false,
            dir: rec.dir.clone(),
            ran: false,
            known: false,
            sent: None,
            work: Vec::new(),
            turn: None,
            ending: false,
        }));
        tracing::info!(launch = %lid, run, "starting a Codex thread");
    }

    /// Binds launch `lid` to Codex session `sid` (connected already): its first instruction
    /// is queued there. `cwd`: where the thread runs, if it isn't the launch's directory (a
    /// worktree).
    fn codex_bind(&mut self, lid: &str, sid: &str, cwd: Option<&str>, title: Option<String>) {
        let resumed = self.launches[lid].rec.resume.is_some();
        let l = self.launches.get_mut(lid).expect("stored");
        l.rec.state = LaunchState::Bound;
        l.rec.session_id = Some(sid.to_owned());
        let r = launches::launch_ref(&l.rec, l.held);
        let s = self.sessions.get_mut(sid).expect("connected");
        s.rec.surface = Surface::Launched;
        if let Some(cwd) = cwd {
            s.rec.cwd = cwd.to_owned();
        }
        if !resumed || s.own_title().is_none() {
            s.rec.title = title;
        }
        s.launch = Some(r);
        let epoch = s.rec.rc_epoch;
        self.dirty.insert(sid.to_owned());
        self.launches.get_mut(lid).expect("stored").bind_epoch = epoch;
        tracing::info!(sid, launch = %lid, "launch bound");
        self.queue_launch_prompt(lid);
    }

    /// Codex started the thread of new launch `lid`'s run `run` (`thread`, in `cwd`): the
    /// launch binds to its session, rc on, with its instruction queued. The session's key, or
    /// `None` when the launch no longer wants it (ended meanwhile): the run then goes.
    /// Whether run `run` of new launch `lid` may start its thread: asked right before
    /// `thread/start`, so a cancel the engine has taken starts nothing.
    pub fn codex_may_start(&self, lid: &str, run: u64) -> bool {
        self.launches.get(lid).is_some_and(|l| {
            l.rec.state == LaunchState::Starting && l.run == run && l.held == Held::Daemon
        })
    }

    /// `dir`: the directory the driver checked the thread runs in (`cwd`), which the launch
    /// keeps.
    pub fn codex_bound(
        &mut self,
        lid: &str,
        run: u64,
        thread: &str,
        cwd: &str,
        dir: crate::launch::DirId,
        title: Option<String>,
    ) -> Option<String> {
        let wanted = self.launches.get(lid).is_some_and(|l| {
            l.rec.state == LaunchState::Starting && l.run == run && l.held == Held::Daemon
        });
        if !wanted {
            return None;
        }
        let sid = format!("codex:{thread}");
        if self.sessions.contains_key(&sid) {
            // A thread id Codex gave before: never another session's.
            tracing::warn!(sid, "Codex started a thread Denrei already has");
            self.codex_launch_failed(lid, run, Some(Text::it_failed()));
            return None;
        }
        self.connect(Agent::Codex, &sid, cwd, None);
        self.launches.get_mut(lid).expect("wanted").rec.dir = Some(crate::launch::DirMark {
            id: dir,
            path: cwd.to_owned(),
        });
        self.launches.get_mut(lid).expect("wanted").rec.codex_open = true;
        self.codex_bind(lid, &sid, Some(cwd), title);
        // The run is the session's from now on: a start for it waits for this one to exit.
        self.owned_actions.push(OwnedAction::Bound {
            from: unbound_key(lid),
            to: sid.clone(),
            run,
        });
        self.launch_changed(lid);
        self.commit();
        Some(sid)
    }

    /// The title of a copy of Codex thread `original`: after the name the user gave its session,
    /// else the one Codex has (`named`), else its session's. And that title of the original.
    /// None when nothing names it: the copy is then named as any new conversation.
    pub fn codex_copy_title(
        &self,
        original: &str,
        named: Option<&str>,
    ) -> Option<(String, String)> {
        let s = self.sessions.get(&format!("codex:{original}"));
        let of = s
            .and_then(|s| s.rec.label.as_deref())
            .or(named)
            .or_else(|| s.and_then(Session::own_title))
            .and_then(|t| crate::launch::history::clean_title(&self.redactor.text(t)))?;
        let taken = |t: &str| {
            self.sessions
                .values()
                .any(|s| s.rec.label.as_deref() == Some(t) || s.rec.title.as_deref() == Some(t))
        };
        Some((crate::launch::history::copy_title(&of, taken), of))
    }

    /// Whether the session of a copied conversation, `sid`, is ended as the copy starts: another
    /// Codex has its thread, so nothing can be done with it here, and nothing of it is under
    /// way. The conversation stays, and can be resumed once it is free.
    pub(super) fn copy_replaces(&self, sid: &str) -> bool {
        self.rc_is_on(sid)
            && !self.side_asking_in(sid)
            && self.owned_launch(sid).is_some_and(|l| {
                l.elsewhere().is_some() && !l.rec.stop_pending && !l.rec.codex_unread()
            })
            && self
                .sessions
                .get(sid)
                .is_some_and(|s| s.rec.turn == TurnState::Idle && s.queue.is_empty())
    }

    /// Run `run` of new Codex session `sid` was started as a copy (`c`): what was said in the
    /// original is shown first, and the original's session ends if nothing can be done with it
    /// here.
    pub fn codex_copied(&mut self, sid: &str, run: u64, c: Copied) {
        let Some(l) = self.owned_launch_mut(sid).filter(|l| l.run == run) else {
            return;
        };
        // What it goes on with, which is the original's where the device chose nothing.
        let s = &mut l.rec.settings;
        if s.model.is_none() {
            s.model = c.model.filter(|m| crate::launch::settings::valid_model(m));
            if s.model.is_some() && s.effort.is_none() {
                s.effort = c.effort.filter(|e| crate::launch::models::valid_effort(e));
            }
        }
        let lid = l.rec.id.clone();
        self.launch_changed(&lid);
        if let Some(of) = &c.title_of {
            self.emit(
                sid,
                EventBody::notice(NoticeLevel::Info, "session.copied", Text::copied(of), None),
            );
        }
        if c.earlier {
            let text = Text::earlier_turns_left_out();
            self.emit(
                sid,
                EventBody::notice(NoticeLevel::Info, "session.caught_up", text, None),
            );
        }
        let turns = c
            .exchanges
            .into_iter()
            .map(|(asked, said)| (asked, said, false));
        self.mirror_exchanges(sid, turns, 0, Vec::new());
        if c.before_turn {
            let text = Text::copied_before_turn();
            self.emit(
                sid,
                EventBody::notice(NoticeLevel::Warn, "session.copied", text, None),
            );
        }
        let original = format!("codex:{}", c.original);
        if self.copy_replaces(&original) {
            let title = self
                .sessions
                .get(sid)
                .and_then(Session::own_title)
                .or(c.title_of.as_deref())
                .unwrap_or("Codex")
                .to_owned();
            self.rc_off(&original, Origin::Device, Text::continued_in_copy(&title));
        }
        self.commit();
    }

    /// Whether another Codex has the thread of bound session `sid`.
    pub fn codex_has_elsewhere(&self, sid: &str) -> bool {
        self.owned_launch(sid)
            .is_some_and(|l| l.elsewhere().is_some())
    }

    /// Whether the daemon has any Codex thread open, which the ChatGPT app then can't open.
    pub fn codex_has_open(&self) -> bool {
        self.launches
            .values()
            .any(|l| l.rec.owned && l.rec.agent == Agent::Codex && l.held == Held::Daemon)
    }

    /// The user tried to open thread `thread` in the ChatGPT app, which can't while the daemon has
    /// it: it is let go at once if it is idle, and else once its turn is over.
    pub fn codex_wanted_in_app(&mut self, thread: &str) {
        let sid = format!("codex:{thread}");
        let Some(run) = self
            .owned_launch(&sid)
            .filter(|l| l.held == Held::Daemon)
            .map(|l| l.run)
        else {
            return;
        };
        tracing::info!(sid, "the ChatGPT app wants the Codex thread");
        self.owned_actions.push(OwnedAction::Wanted { run });
        self.commit();
    }

    /// The thread of session `sid`, which the daemon let go of as it was idle, is worked in at the
    /// Mac: it is opened again, and what goes on there shown.
    pub fn codex_goes_on(&mut self, sid: &str) {
        let free = self.owned_launch(sid).is_some_and(|l| {
            l.held == Held::Released
                && l.elsewhere.is_none()
                && !l.archived
                && !l.rec.codex_unread()
        });
        if free && self.rc_is_on(sid) {
            tracing::info!(
                sid,
                "a terminal goes on with the Codex thread; opening it again"
            );
            self.owned_open(sid);
            self.commit();
        }
    }

    /// Whether session `sid` shows a turn of another Codex that it hasn't seen the end of.
    pub fn codex_follow_owed(&self, sid: &str) -> bool {
        self.sessions
            .get(sid)
            .is_some_and(|s| s.rec.transcript_reply_at.is_some())
    }

    /// The bound Codex sessions whose thread the daemon hasn't open, for a look at whether
    /// another Codex has: the session, its thread, and the thread's rollout.
    pub fn codex_watch_list(&self) -> Vec<(String, String, Option<String>)> {
        self.launches
            .values()
            .filter(|l| {
                l.rec.owned && l.rec.state == LaunchState::Bound && l.held == Held::Released
            })
            .filter_map(|l| {
                let sid = l.rec.session_id.clone()?;
                let thread = sid.strip_prefix("codex:")?.to_owned();
                let path = self.sessions.get(&sid)?.rec.transcript_path.clone();
                Some((sid, thread, path))
            })
            .collect()
    }

    /// The bound Codex sessions whose thread the daemon has open, each with its rollout.
    pub fn codex_open_rollouts(&self) -> Vec<(String, String)> {
        self.launches
            .values()
            .filter(|l| l.rec.owned && l.rec.state == LaunchState::Bound && l.held == Held::Daemon)
            .filter_map(|l| {
                let sid = l
                    .rec
                    .session_id
                    .clone()
                    .filter(|s| s.starts_with("codex:"))?;
                let path = self.sessions.get(&sid)?.rec.transcript_path.clone()?;
                Some((sid, path))
            })
            .collect()
    }

    /// Another Codex has the thread of owned session `sid` (`seen`), or none has any more.
    /// `run`: the run that was refused for it; else it was looked for while the daemon hadn't
    /// the thread open.
    pub fn codex_seen_elsewhere(&mut self, sid: &str, run: Option<u64>, seen: Option<Elsewhere>) {
        let Some(l) = self.owned_launch_mut(sid).filter(|l| match run {
            Some(run) => l.run == run,
            None => l.held == Held::Released,
        }) else {
            return;
        };
        if l.elsewhere == seen {
            return;
        }
        tracing::info!(sid, elsewhere = ?seen, "who has the Codex thread changed");
        l.elsewhere = seen;
        let lid = l.rec.id.clone();
        self.launch_changed(&lid);
        self.commit();
    }

    /// The thread of owned session `sid` is archived (`archived`), or isn't any more. `run`: the run
    /// that was refused for it; else it was looked at while the daemon hadn't the thread open.
    pub fn codex_seen_archived(&mut self, sid: &str, run: Option<u64>, archived: bool) {
        let Some(l) = self.owned_launch_mut(sid).filter(|l| match run {
            Some(run) => l.run == run,
            None => l.held == Held::Released,
        }) else {
            return;
        };
        if l.archived == archived {
            return;
        }
        tracing::info!(
            sid,
            archived,
            "whether the Codex thread is archived changed"
        );
        l.archived = archived;
        let lid = l.rec.id.clone();
        self.launch_changed(&lid);
        self.commit();
    }

    /// Whether the thread of session `sid` is known to be archived.
    pub fn codex_is_archived(&self, sid: &str) -> bool {
        self.owned_launch(sid).is_some_and(|l| l.archived())
    }

    /// `session.unarchive` of session `sid`: its thread, to take out of the archive.
    pub fn unarchive_wanted(&self, sid: &str) -> Result<String, (&'static str, Text)> {
        if !self.sessions.contains_key(sid) {
            return Err(("no_session", Text::unknown_session()));
        }
        self.owned_launch(sid)
            .filter(|l| l.rec.state == LaunchState::Bound)
            .and_then(|_| sid.strip_prefix("codex:"))
            .map(str::to_owned)
            .ok_or_else(|| ("not_launched", Text::command_launched_only()))
    }

    /// Run `run` of new launch `lid` ended before its thread was bound: the launch fails
    /// with `why` (if it is still starting), and nothing of it is held.
    pub fn codex_launch_failed(&mut self, lid: &str, run: u64, why: Option<Text>) {
        let Some(l) = self.launches.get_mut(lid).filter(|l| l.run == run) else {
            return;
        };
        l.held = Held::Released;
        let starting = l.rec.state == LaunchState::Starting;
        if starting {
            let why = why.unwrap_or_else(Text::it_failed);
            let why = self.masked_text(&why);
            tracing::warn!(launch = %lid, %why, "a Codex launch failed");
            let l = self.launches.get_mut(lid).expect("found");
            l.rec.state = LaunchState::Failed;
            l.rec.reason = Some(why);
        }
        self.launch_changed(lid);
        self.commit();
    }

    /// Run `run` of owned Codex session `sid` has opened its thread, which runs a turn
    /// (`active`) or doesn't. `path`: the thread's rollout, which is tailed for what the
    /// turns write between their events.
    pub fn codex_started(
        &mut self,
        sid: &str,
        run: u64,
        path: Option<&str>,
        active: bool,
    ) -> CodexStart {
        let current = self
            .owned_launch(sid)
            .is_some_and(|l| l.run == run && l.held == Held::Daemon);
        if !current {
            return CodexStart::Gone;
        }
        if let Some(l) = self.owned_launch_mut(sid) {
            l.ready_run = run;
            l.unscanned = false;
            l.rec.owned_started = true;
            l.rec.codex_open = true;
            l.rec.codex_check = false;
            let lid = l.rec.id.clone();
            self.launch_changed(&lid);
        }
        let turn = self
            .sessions
            .get(sid)
            .is_some_and(|s| s.turn_active() || s.rec.turn == TurnState::Stopping);
        let caught_up = self.owned_launch(sid).is_some_and(|l| {
            l.caught_up_run == run
                && self
                    .sessions
                    .get(sid)
                    .and_then(|s| s.rec.transcript_path.as_deref())
                    == path
        });
        if let Some(s) = self.sessions.get_mut(sid) {
            // What was written while the daemon didn't follow the thread isn't the next
            // turn's to mirror: reading goes on from the end, as it is when next read. After a
            // catch-up for this run, from where it stopped: before a turn still open, which is
            // followed as it runs.
            if let Some(p) = path {
                if (s.rec.transcript_path.as_deref() != Some(p) || !turn) && !caught_up {
                    s.rec.transcript_offset = transcript::FROM_THE_END;
                    s.rec.transcript_file = None;
                    s.tail_hold = None;
                }
                s.rec.transcript_path = Some(p.to_owned());
            }
            self.dirty.insert(sid.to_owned());
        }
        let known = self.owned_launch(sid).and_then(|l| {
            let (id, generation, owner) = l.rec.codex_turn.clone()?;
            let shows = self.sessions.get(sid)?.rec.turn_gen;
            (turn && generation == shows).then_some((id, owner))
        });
        let sent = self
            .owned_launch(sid)
            .and_then(|l| l.rec.codex_sent.clone());
        let r = if active {
            CodexStart::Mirror {
                shown: turn,
                known,
                sent,
            }
        } else if turn {
            CodexStart::EndTurn {
                known: known.map(|(id, _)| id),
            }
        } else {
            CodexStart::Wait(self.owned_wait(sid))
        };
        self.commit();
        r
    }

    /// Run `run` of owned Codex session `sid` knows the turn the session shows by Codex's id
    /// `id` (whose: `owner`), or none (`None`): stored with the generation it is, so a restart
    /// keeps that generation only for the turn Codex names so.
    pub fn codex_turn_known(&mut self, sid: &str, run: u64, id: Option<(&str, &str)>) {
        let generation = self.sessions.get(sid).map_or(0, |s| s.rec.turn_gen);
        let Some(l) = self.owned_launch_mut(sid).filter(|l| l.run == run) else {
            return;
        };
        let now = id.map(|(i, o)| (i.to_owned(), generation, o.to_owned()));
        if l.rec.codex_turn == now {
            return;
        }
        l.rec.codex_turn = now;
        let rec = Box::new(l.rec.clone());
        self.ops.push(StoreOp::Launch(rec));
        self.commit();
    }

    /// Run `run` of owned Codex session `sid` sent instruction `command_id`: stored, so the
    /// turn it begins is told by its first message after a restart too.
    pub fn codex_sent(&mut self, sid: &str, run: u64, command_id: &str) {
        let Some(l) = self
            .owned_launch_mut(sid)
            .filter(|l| l.run == run && l.rec.codex_sent.as_deref() != Some(command_id))
        else {
            return;
        };
        l.rec.codex_sent = Some(command_id.to_owned());
        let rec = Box::new(l.rec.clone());
        self.ops.push(StoreOp::Launch(rec));
        self.commit();
    }

    /// Whether `id` is of a command a device sent (in the last week): Codex names it as the client
    /// of the message it was, if it was an instruction.
    pub fn is_devices_command(&self, id: &str) -> bool {
        matches!(self.store.command_result(id), Ok(Some(_)))
    }

    /// A turn has run in owned Codex session `sid`'s thread: Codex has a rollout of it.
    pub fn codex_ran(&mut self, sid: &str) {
        let Some(l) = self.owned_launch_mut(sid).filter(|l| !l.rec.turn_ran) else {
            return;
        };
        l.rec.turn_ran = true;
        let rec = Box::new(l.rec.clone());
        self.ops.push(StoreOp::Launch(rec));
        self.commit();
    }

    /// The settings the next turn of owned Codex session `sid` runs with, and whether
    /// `attach.allow_unsafe_modes` is set.
    pub fn codex_settings(&self, sid: &str) -> Option<(LaunchSettings, bool)> {
        let l = self.owned_launch(sid)?;
        Some((l.rec.settings.clone(), self.cfg.allow_unsafe_modes))
    }

    /// Codex didn't start a turn for instruction `command_id` of run `run` (an error to
    /// `turn/start`, or a thread denrei doesn't send instructions to): it didn't run.
    pub fn codex_turn_refused(&mut self, sid: &str, run: u64, command_id: &str, why: Text) {
        let ours = self
            .owned_place_mut(sid)
            .is_some_and(|l| l.unacked.remove(command_id).is_some());
        if !ours {
            return;
        }
        let why = self.masked_text(&why);
        tracing::warn!(sid, run, %why, "Codex didn't start the turn");
        let current = self
            .sessions
            .get(sid)
            .is_some_and(|s| s.rec.delivery_command_id.as_deref() == Some(command_id));
        if let Some(s) = self.sessions.get_mut(sid)
            && current
        {
            s.rec.delivery_command_id = None;
            self.dirty.insert(sid.to_owned());
        }
        self.emit(
            sid,
            EventBody::prompt_state(
                command_id.to_owned(),
                PromptState::Discarded,
                Some(Text::codex_turn_refused(&why)),
                None,
            ),
        );
        if let Ok(Some(owner)) = self.store.prompt_owner(command_id) {
            self.note_undelivered_of(sid, &owner);
        }
        if current {
            self.close_approvals(sid);
            self.set_turn(sid, TurnState::Idle, None);
        }
        self.commit();
    }

    /// Approval `key` of owned session `sid` was answered by another client of Codex's
    /// app-server (the terminal at the Mac): it closes on devices, answered at the PC.
    pub fn owned_approval_elsewhere(&mut self, sid: &str, key: u64) {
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
            // Not known here whether it was allowed or denied there.
            let mut rec = Self::approval_rec(sid, &a, "expired");
            rec.decided_by = Some("pc".to_owned());
            self.ops.push(StoreOp::Approval(rec));
            self.emit(
                sid,
                EventBody::ApprovalResolved {
                    n,
                    decision: ApprovalResolution::Pc,
                    by: Some("pc".to_owned()),
                },
            );
        }
        self.show_next_approval(sid);
        self.refresh_turn(sid);
        self.commit();
    }

    /// The instruction offered to owned Codex session `sid` (its waiter `waiter`) isn't
    /// sent: the thread was found running a turn of the Mac's right before. It stays queued
    /// for the end of that turn, when the driver waits again.
    pub fn codex_offer_withdrawn(&mut self, sid: &str, waiter: u64) {
        if let Some(s) = self.sessions.get_mut(sid) {
            s.waiter.take_if(|w| w.id == waiter);
        }
    }

    /// A device's decision on approval `key` of owned session `sid` was sent to Codex, but
    /// the request's item ended the other way: another client of the thread (the terminal
    /// at the Mac) answered first. What was recorded and shown as the device's decision is
    /// corrected to an answer at the PC.
    pub fn owned_decided_elsewhere(&mut self, sid: &str, key: u64) {
        let Some(pos) = self.handed_over.iter().position(|(k, _, _)| *k == key) else {
            return;
        };
        let (_, n, rec) = self.handed_over.remove(pos).expect("found");
        self.ops.push(StoreOp::Handoff {
            session_id: rec.session_id.clone(),
            seq: rec.seq,
            open: false,
        });
        if rec.session_id != sid {
            self.commit();
            return;
        }
        tracing::info!(
            sid,
            n,
            "a request was answered at the Mac before the device"
        );
        let rec = ApprovalRec {
            status: "expired",
            device_open: false,
            decided_by: Some("pc".to_owned()),
            decision: None,
            reason: None,
            ..rec
        };
        self.ops.push(StoreOp::Approval(rec));
        self.emit(
            sid,
            EventBody::ApprovalResolved {
                n,
                decision: ApprovalResolution::Pc,
                by: Some("pc".to_owned()),
            },
        );
        self.commit();
    }

    /// End of session `sid`, asked by `by`, when it is a Codex thread something of the
    /// session may run in: the thread is on the user's app-server, where a turn, its commands
    /// and its subagents outlive the daemon's connection. So the session ends only once the
    /// driver has confirmed that they have (`codex_ended`), and stays as it is if it can't
    /// (`codex_end_failed`). Whether that is under way; if not, nothing runs, and the session
    /// ends as any does. Stored: a restart goes on with it.
    pub(super) fn codex_end(&mut self, sid: &str, by: Origin, reason: Text) -> bool {
        let Some(l) = self
            .owned_launch(sid)
            .filter(|l| l.rec.agent == Agent::Codex && l.rec.codex_unread())
        else {
            return false;
        };
        if l.rec.stop_pending {
            return true;
        }
        let (lid, run, held) = (l.rec.id.clone(), l.run, l.held);
        tracing::info!(sid, "ending what the Codex thread runs");
        self.discard_queue(sid, Text::rc_turned_off(&reason));
        self.close_approvals(sid);
        // Its side chats have forks of their own, which the driver knows nothing of.
        self.side_session_over(sid, Text::session_ending());
        if let Some(s) = self.sessions.get_mut(sid) {
            s.stop_denies = None;
            if s.turn_active() {
                self.set_turn(sid, TurnState::Stopping, None);
            }
        }
        let l = self.launches.get_mut(&lid).expect("found");
        l.rec.stop_pending = true;
        l.rec.reason = Some(reason);
        l.end_by = by;
        self.launch_changed(&lid);
        if held == Held::Daemon {
            self.owned_actions.push(OwnedAction::End {
                sid: sid.to_owned(),
                run,
            });
        } else {
            self.codex_open_to_end(sid);
        }
        true
    }

    /// Whether session `sid` is being ended, and not known to have ended yet.
    pub fn ending(&self, sid: &str) -> bool {
        self.owned_launch(sid).is_some_and(|l| l.rec.stop_pending)
    }

    /// A run that only ends what owned Codex session `sid`'s thread runs: no driver has it.
    pub(super) fn codex_open_to_end(&mut self, sid: &str) {
        self.owned_last_run += 1;
        let run = self.owned_last_run;
        let allow_unsafe = self.cfg.allow_unsafe_modes;
        let Some(cwd) = self.sessions.get(sid).map(|s| s.rec.cwd.clone()) else {
            return;
        };
        let Some(l) = self.owned_launch_mut(sid) else {
            return;
        };
        l.held = Held::Daemon;
        l.run = run;
        if l.first_run == 0 {
            l.first_run = run;
        }
        l.release_after_turn = false;
        let spawn = Spawn {
            agent: Agent::Codex,
            sid: sid.to_owned(),
            launch: l.rec.id.clone(),
            run,
            conversation: sid.split_once(':').map_or("", |(_, c)| c).to_owned(),
            cwd,
            worktree: false,
            resume: true,
            copy_of: None,
            name: None,
            settings: l.rec.settings.clone(),
            allow_unsafe,
            check_idle: false,
            dir: l.rec.dir.clone(),
            ran: true,
            known: true,
            sent: l.rec.codex_sent.clone(),
            work: l.rec.codex_work.clone(),
            turn: l.rec.codex_turn.clone().map(|(id, _, owner)| (id, owner)),
            ending: true,
        };
        self.owned_actions.push(OwnedAction::Open(spawn));
    }

    /// Run `run` of owned Codex session `sid`, which is being ended, found nothing of the
    /// session's running in its thread any more: the session ends. `left`: something of the
    /// Mac's goes on there.
    pub fn codex_ended(&mut self, sid: &str, run: u64, left: bool) {
        let Some(l) = self
            .owned_launch_mut(sid)
            .filter(|l| l.run == run && l.rec.stop_pending)
        else {
            return;
        };
        l.rec.stop_pending = false;
        l.rec.codex_nothing_runs();
        let reason = l.rec.reason.take().unwrap_or_else(Text::session_closed);
        let (lid, by) = (l.rec.id.clone(), l.end_by);
        let owed = std::mem::take(&mut l.end_owed);
        tracing::info!(sid, left, "the Codex session ended");
        if owed {
            self.emit(
                sid,
                EventBody::notice(
                    NoticeLevel::Info,
                    "launch.stopped",
                    Text::launch_stopped("codex"),
                    Some(lid),
                ),
            );
        }
        if left {
            self.emit(
                sid,
                EventBody::notice(
                    NoticeLevel::Info,
                    "session.left_at_mac",
                    Text::codex_left_at_mac(),
                    None,
                ),
            );
        }
        // Its launch ends with it (`owned_rc_off`).
        self.rc_off(sid, by, reason);
        self.commit();
    }

    /// Run `run` of owned Codex session `sid`, which is being ended, couldn't tell that what
    /// its thread runs has ended (`why`): the session goes on as it was, devices are told, and
    /// End tries again. `follows`: the run goes on following the thread; else it goes.
    pub fn codex_end_failed(&mut self, sid: &str, run: u64, why: Text, follows: bool) {
        self.codex_not_ended(sid, run, Text::launch_stop_failed("codex", &why), follows);
    }

    /// Run `run` of owned Codex session `sid`, which is being ended, ended what is known to be
    /// the session's, and left what may be the Mac's: the turn, or the commands and
    /// subagents, `named` (`more`: it left others). The session goes on, devices are told, and
    /// the next End ends those named, and no others (`CodexWork::told`). The thread is opened again if the run doesn't follow it: Codex ends
    /// the commands of one no client has open.
    pub fn codex_end_unsure(
        &mut self,
        sid: &str,
        run: u64,
        named: &[Unsure],
        more: bool,
        follows: bool,
    ) {
        let text = if named.iter().any(|u| u.turn) {
            Text::codex_unsure_turn()
        } else {
            let mut names: Vec<String> = named
                .iter()
                .map(|u| format!("`{}`", self.clip(&u.what, MAX_RUNNING_TEXT)))
                .collect();
            if more {
                names.push("…".to_owned());
            }
            Text::codex_unsure_work(&names.join(", "))
        };
        if self.codex_not_ended(sid, run, text, follows) && !follows {
            self.owned_open(sid);
            self.commit();
        }
    }

    /// What the thread of owned Codex session `sid` started, as run `run` knows it: stored, so
    /// whose it is holds across a restart.
    pub fn codex_work(&mut self, sid: &str, run: u64, work: &[crate::store::CodexWork]) {
        let Some(l) = self
            .owned_launch_mut(sid)
            .filter(|l| l.run == run && l.rec.codex_work != work)
        else {
            return;
        };
        l.rec.codex_work = work.to_vec();
        let rec = Box::new(l.rec.clone());
        self.ops.push(StoreOp::Launch(rec));
        self.commit();
    }

    /// An End wasn't finished, as `text` says: the session goes on. Whether it was this run's.
    fn codex_not_ended(&mut self, sid: &str, run: u64, text: Text, follows: bool) -> bool {
        let text = self.masked_text(&text);
        let Some(l) = self
            .owned_launch_mut(sid)
            .filter(|l| l.run == run && l.rec.stop_pending)
        else {
            return false;
        };
        l.rec.stop_pending = false;
        l.rec.reason = None;
        l.end_owed = true;
        let lid = l.rec.id.clone();
        tracing::warn!(sid, why = %text, "the Codex session isn't ended");
        self.emit(
            sid,
            EventBody::notice(
                NoticeLevel::Warn,
                "launch.stop_failed",
                text,
                Some(lid.clone()),
            ),
        );
        // What runs, as far as denrei knows, runs on.
        if self
            .sessions
            .get(sid)
            .is_some_and(|s| s.rec.turn == TurnState::Stopping)
        {
            self.set_turn(sid, TurnState::Running, None);
            self.refresh_turn(sid);
        }
        if !follows {
            self.owned_close(sid, Held::Released, false);
        }
        self.launch_changed(&lid);
        self.commit();
        true
    }

    /// Command `command` of owned session `sid`, left running after its turn, ended
    /// (`exit`: its exit code, if it has one).
    pub fn owned_command_ended(&mut self, sid: &str, command: &str, exit: Option<i64>) {
        if !self.rc_is_on(sid) {
            return;
        }
        let command = self.clip(command, MAX_RUNNING_TEXT);
        let what = match exit {
            Some(code) => format!("`{command}` (exit code {code})"),
            None => format!("`{command}`"),
        };
        self.emit(
            sid,
            EventBody::notice(
                NoticeLevel::Info,
                "background.done",
                Text::background_done(&what),
                None,
            ),
        );
        self.commit();
    }

    /// A notice for owned session `sid` from its driver.
    pub fn owned_notice(&mut self, sid: &str, code: &str, text: Text) {
        if !self.rc_is_on(sid) {
            return;
        }
        let text = self.masked_text(&text);
        self.emit(sid, EventBody::notice(NoticeLevel::Warn, code, text, None));
        self.commit();
    }
}
