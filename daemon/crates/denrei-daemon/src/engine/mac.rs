//! The conversations devices started or resumed, as the Mac lists them (`denrei resume`,
//! denrei for Mac's menu), and handing one to a terminal there
//! (docs/spec/02-agent-adapters.md#opening-them-at-the-mac).

use std::collections::BTreeMap;

use serde::Serialize;

use super::*;

/// How long a Claude Code conversation stays kept for the terminal it was handed to once it
/// is free, unless the terminal's process shows up first, when the process that asked for
/// it can't be followed (`Handoff::holder`).
pub const HANDOFF_KEPT: Duration = Duration::from_secs(30);
/// How long it is kept while the daemon's process is still ending, the same way: longer than
/// `resume.release` waits for it (`control::RESUME_WAIT`).
pub const HANDOFF_ENDING: Duration = Duration::from_secs(20);

/// A Claude Code conversation being handed to a terminal: from `resume.release` until the
/// watcher sees the terminal's process (`mac`), or the process that asked for it is gone.
/// Meanwhile no process starts for it: instructions from devices wait in its queue.
#[derive(Debug, Clone)]
pub(super) struct Handoff {
    /// The launch, and the run whose process was let go of for it.
    pub(super) launch: String,
    pub(super) run: u64,
    /// The process that asked for it (`denrei resume`, by its pid and start time): it runs
    /// the agent in its place, which keeps both, so the conversation is kept while it
    /// lives. `None` when it can't be told: kept until `until`.
    pub(super) holder: Option<(u32, String)>,
    pub(super) until: Instant,
}

/// A conversation the daemon runs for a device (a bound launch it owns), as the Mac lists
/// it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct MacConversation {
    /// The session's id (`claude:<id>`, `codex:<id>`).
    pub session: String,
    pub agent: Agent,
    /// The agent's id of it: what `claude --resume` and `codex resume` take.
    pub id: String,
    /// The user's name for it, else its title, else the one its transcript has (its first
    /// prompt, say); never only its directory's name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The directory it runs in, where the agent finds it again.
    pub cwd: String,
    /// The device that started or resumed it.
    pub device: String,
    /// Where it is: Claude Code's `held` (`daemon`, `releasing`, `released`, `mac`,
    /// `leftover`), `released` only once Claude Code's session records were read again for
    /// it; `shared` for a Codex thread, which a terminal opens beside the daemon at any time.
    pub held: &'static str,
    /// While `held` is `mac`: what has it there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mac: Option<denrei_proto::AtMac>,
    /// A turn runs or stops (an open approval is part of a turn).
    pub busy: bool,
    /// Being handed to a terminal already.
    pub handoff: bool,
    /// Nothing was said in it yet: there is no conversation for a terminal to open.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub empty: bool,
    /// The agent's command, as launches find it (`launch.claude`, `launch.codex`, else the
    /// usual places); `None` when none is found.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    pub last_active_at: i64,
    /// What runs in the background of the daemon's process, by its titles: it ends with the
    /// process.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub background: Vec<String>,
    /// Something is scheduled in it (`/loop`), which the daemon's process runs.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub scheduled: bool,
    /// How many instructions from devices wait.
    #[serde(skip_serializing_if = "is_zero")]
    pub queued: usize,
    /// Codex: another Codex at the Mac has the thread (the ChatGPT app), so a terminal can't
    /// open it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub elsewhere: bool,
    /// Codex: the thread is archived, so a terminal can't open it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// What a request of the Mac's reads off the engine lock (`Engine::mac_scan`): Claude Code's
/// session records, and where the agents' commands are.
#[derive(Debug, Clone)]
pub struct MacScan {
    sessions: std::path::PathBuf,
    claude: Option<std::path::PathBuf>,
    codex: Option<std::path::PathBuf>,
    home: std::path::PathBuf,
}

/// The conversations without a title (`Engine::mac_untitled`), newest first, whose
/// transcripts are read for one: the session, the transcript and the directory.
#[derive(Debug, Clone, Default)]
pub struct Untitled(Vec<(String, std::path::PathBuf, String)>);

/// The titles found for them, as read, by session.
pub type Titles = HashMap<String, String>;

impl Untitled {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Blocking file I/O: call it off the engine lock. No transcript is opened after
    /// `until`.
    pub fn read(&self, until: Instant) -> Titles {
        self.0
            .iter()
            .take_while(|_| Instant::now() < until)
            .filter_map(|(sid, path, cwd)| {
                let title = crate::launch::history::claude_title(path, cwd)?;
                Some((sid.clone(), title))
            })
            .collect()
    }
}

/// What a [`MacScan`] found.
#[derive(Debug, Clone, Default)]
pub struct MacSeen {
    /// The live processes Claude Code lists; `None`: they couldn't be read.
    pub(super) records: Option<Vec<crate::owned::mac::Live>>,
    pub(super) claude: Option<String>,
    pub(super) codex: Option<String>,
}

impl MacScan {
    /// Blocking file I/O: call it off the engine lock.
    pub fn read(&self) -> MacSeen {
        let bin = |agent, configured: &Option<std::path::PathBuf>| {
            crate::launch::find_bin(agent, configured.as_deref(), &self.home)
                .map(|p| p.to_string_lossy().into_owned())
        };
        MacSeen {
            records: crate::owned::mac::live_records(&self.sessions),
            claude: bin(Agent::Claude, &self.claude),
            codex: bin(Agent::Codex, &self.codex),
        }
    }
}

/// What the user agreed to stop for a hand-off: the turn of generation `turn`, and what ran in
/// the background, by its ids, as an earlier answer said (`MacRelease`).
#[derive(Debug, Clone, Default)]
pub struct Interrupt {
    pub turn: i64,
    pub background: Vec<String>,
}

impl Interrupt {
    /// Whether it says all of `running`: something begun since wasn't agreed to.
    fn covers(&self, running: &[(String, String)]) -> bool {
        running.iter().all(|(id, _)| self.background.contains(id))
    }
}

/// The answer to a request to hand a conversation to a terminal.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct MacRelease {
    pub session: String,
    pub agent: Agent,
    /// `free`: open it with `program` and `args` in `cwd`, with `env`, now. `releasing`: the
    /// daemon's process is still ending; ask again (`mac_handoff_poll`). `busy`: a turn
    /// runs (`turn_runs`), or something runs in the background (`background`), which would be
    /// stopped, and that wasn't asked for (an interrupt of `turn`), so nothing was changed.
    /// `superseded`: a device took the conversation up again, or the hand-off expired.
    /// `mac`, `leftover`: as `held` says; nothing opens it. `empty`: nothing was said in it yet,
    /// so nothing could; it stays the daemon's (`message` says so).
    pub state: &'static str,
    pub cwd: String,
    /// While `busy`: the turn's generation, which an interrupt names.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn: Option<i64>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub turn_runs: bool,
    /// While `busy`: what runs in the background of it, by its titles, and by the ids an
    /// interrupt names.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub background: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub background_ids: Vec<String>,
    /// The command that opens it (`claude --resume <id>`, `codex resume <id>`), only while
    /// it is `free`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// The agent's directory as the daemon has it (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`), where
    /// the conversation is: a path, or `None` to leave the variable unset.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, Option<String>>,
    /// What the daemon said, in English.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// A conversation a device went on with that was open in a terminal at the Mac, which was closed
/// for it, or one opened there while a device's turn runs (`opened`): denrei for Mac tells the
/// user of it there.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Continued {
    /// Unique among them, also across daemons.
    pub id: String,
    /// The session's name, if it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub device: String,
    /// When (ms since the epoch).
    pub at: i64,
    /// It was opened in a terminal while the daemon's turn runs, which the terminal doesn't have.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub opened: bool,
}

/// How long one is told of, and how many at most: denrei for Mac asks every 30 seconds.
const CONTINUED_KEPT: i64 = 5 * 60 * 1000;
const CONTINUED_MAX: usize = 20;

impl Engine {
    /// The conversations that went on on a device lately (`Continued`), for the Mac app's
    /// `status`.
    pub fn continued(&self) -> Vec<Continued> {
        let since = now_ms() - CONTINUED_KEPT;
        self.continued
            .iter()
            .filter(|c| c.at >= since)
            .cloned()
            .collect()
    }

    /// Session `sid` was closed in a terminal at the Mac, for `device`.
    pub(super) fn note_continued(&mut self, sid: &str, device: String) {
        self.note_at_mac(sid, device, false);
    }

    /// Session `sid` was opened in a terminal at the Mac while a turn of the daemon's runs.
    pub(super) fn note_opened(&mut self, sid: &str) {
        let device = self
            .owned_launch(sid)
            .map(|l| l.rec.device_name.clone())
            .unwrap_or_default();
        self.note_at_mac(sid, device, true);
    }

    fn note_at_mac(&mut self, sid: &str, device: String, opened: bool) {
        let Some(s) = self.sessions.get(sid) else {
            return;
        };
        let title = s.rec.label.as_deref().or(s.own_title()).map(str::to_owned);
        self.continued.push_back(Continued {
            id: uuid::Uuid::now_v7().to_string(),
            title,
            device,
            at: now_ms(),
            opened,
        });
        if self.continued.len() > CONTINUED_MAX {
            self.continued.pop_front();
        }
    }

    /// What a request of the Mac's is to read off the lock before it is handled.
    pub fn mac_scan(&self) -> MacScan {
        MacScan {
            sessions: self.locations.claude.join("sessions"),
            claude: self.cfg.claude_bin.clone(),
            codex: self.cfg.codex_bin.clone(),
            home: self.locations.home.clone(),
        }
    }

    /// The conversations `resume.list` lists that have no title, for it to read one of.
    pub fn mac_untitled(&self) -> Untitled {
        let mut untitled: Vec<&Session> = self
            .sessions
            .values()
            .filter(|s| {
                s.rec.agent == Agent::Claude
                    && s.rec.status == SessionStatus::Active
                    && s.rec.label.is_none()
                    && s.own_title().is_none()
                    && self.is_owned(&s.rec.id)
            })
            .collect();
        untitled.sort_by_key(|s| std::cmp::Reverse(s.rec.last_active_at));
        Untitled(
            untitled
                .into_iter()
                .filter_map(|s| {
                    let path = s.rec.transcript_path.as_deref()?.into();
                    Some((s.rec.id.clone(), path, s.rec.cwd.clone()))
                })
                .collect(),
        )
    }

    /// Handles a request of the Mac's with what was read off the lock for it (`seen`): no
    /// file is read under the lock. The records were read after the request's state was
    /// looked at, so they are compared with what the engine has now (a process of the
    /// daemon's started meanwhile is its own).
    fn mac_with<T>(&mut self, seen: &MacSeen, f: impl FnOnce(&mut Self) -> T) -> T {
        self.records_seen = Some(seen.records.clone());
        self.mac_programs = (seen.claude.clone(), seen.codex.clone());
        let out = f(self);
        self.records_seen = None;
        out
    }

    /// The conversations devices started or resumed that the daemon runs, newest first. A
    /// Claude Code conversation shown free is checked against Claude Code's session records
    /// first, as before an attach hint is given. `titles`: those read for the ones without.
    pub fn mac_conversations(
        &mut self,
        seen: &MacSeen,
        titles: Titles,
    ) -> Result<Vec<MacConversation>, String> {
        self.mac_with(seen, |e| e.mac_conversations_now(&titles))
    }

    fn mac_conversations_now(&mut self, titles: &Titles) -> Result<Vec<MacConversation>, String> {
        let mut sids: Vec<String> = self
            .sessions
            .values()
            .filter(|s| s.rec.status == SessionStatus::Active)
            .map(|s| s.rec.id.clone())
            .filter(|sid| self.owned_launch(sid).is_some())
            .collect();
        sids.sort_by_key(|sid| std::cmp::Reverse(self.sessions[sid].rec.last_active_at));
        let list = sids
            .iter()
            .filter_map(|sid| self.mac_conversation(sid, titles))
            .collect();
        self.mac_commit()?;
        Ok(list)
    }

    fn mac_conversation(&mut self, sid: &str, titles: &Titles) -> Option<MacConversation> {
        let (lid, device) = {
            let l = self.owned_launch(sid)?;
            (l.rec.id.clone(), l.rec.device_name.clone())
        };
        let agent = self.sessions.get(sid)?.rec.agent;
        let held = match agent {
            Agent::Claude => {
                self.mac_check_free(&lid);
                self.launches[&lid].shown_held().as_str()
            }
            Agent::Codex => "shared",
        };
        let s = &self.sessions[sid];
        let l = &self.launches[&lid];
        let daemons = l.held == Held::Daemon;
        let busy = match agent {
            Agent::Claude => self.owned_busy(sid),
            Agent::Codex => s.turn_active() || s.rec.turn == TurnState::Stopping,
        };
        Some(MacConversation {
            session: sid.to_owned(),
            agent,
            id: s.rec.agent_session_id.clone(),
            title: s
                .rec
                .label
                .as_deref()
                .or(s.own_title())
                .map(str::to_owned)
                .or_else(|| {
                    let read = self.redactor.text(titles.get(sid)?);
                    crate::launch::history::clean_title(&read)
                }),
            cwd: s.rec.cwd.clone(),
            device,
            held,
            mac: self.launches[&lid]
                .shown_ref()
                .mac
                .filter(|_| agent == Agent::Claude)
                .map(|m| *m),
            busy,
            handoff: self.mac_handoff_holds(sid),
            empty: self.owned_unbegun(sid),
            program: self.mac_program(agent),
            last_active_at: s.rec.last_active_at,
            background: if daemons {
                self.work_titles(sid)
            } else {
                Vec::new()
            },
            scheduled: daemons && self.has_schedule(sid),
            queued: s.queue.len(),
            elsewhere: l.elsewhere().is_some(),
            archived: l.archived(),
        })
    }

    /// Reads Claude Code's session records again for launch `lid`'s conversation, if it
    /// shows free, and publishes what changed (as `session.release` does).
    fn mac_check_free(&mut self, lid: &str) {
        let before = self.launches[lid].shown_held();
        if before != Held::Released {
            return;
        }
        self.owned_check_free(lid);
        if self.launches[lid].shown_held() != before {
            self.launch_changed(lid);
        }
    }

    /// Hands conversation `key` (a session id, or the agent's id of it) to a terminal at the
    /// Mac: `session.release` as a device asks it, but that during a turn nothing is changed
    /// unless `interrupt` names that turn's generation. A Claude Code conversation is kept
    /// for the terminal from then on (`Handoff`); a second hand-off is refused meanwhile. A
    /// Codex thread needs nothing let go of. `Err`: no such conversation, or the daemon
    /// refused (its English).
    pub fn mac_release(
        &mut self,
        key: &str,
        interrupt: Option<Interrupt>,
        holder: Option<(u32, String)>,
        seen: &MacSeen,
    ) -> Result<MacRelease, String> {
        self.mac_with(seen, |e| e.mac_release_now(key, interrupt, holder))
    }

    fn mac_release_now(
        &mut self,
        key: &str,
        interrupt: Option<Interrupt>,
        holder: Option<(u32, String)>,
    ) -> Result<MacRelease, String> {
        let Some(sid) = self.mac_session(key) else {
            return Err(format!(
                "no conversation a device started or resumed is {key}; `denrei resume` lists them"
            ));
        };
        let mut out = self.mac_answer(&sid);
        if out.agent == Agent::Codex && !self.owned_unbegun(&sid) {
            out.state = "free";
            self.mac_free(&mut out);
            return Ok(out);
        }
        if self.mac_handoff_holds(&sid) {
            return Err("this conversation is being opened in another terminal already".into());
        }
        let busy = self
            .owned_launch(&sid)
            .is_some_and(|l| l.shown_held() == Held::Daemon)
            && self.owned_busy(&sid);
        let turn = self.sessions[&sid].rec.turn_gen;
        // What runs in the background would end with the daemon's process, too.
        let background = match self.owned_launch(&sid).map(|l| l.shown_held()) {
            Some(Held::Daemon) => self.work(&sid),
            _ => Vec::new(),
        };
        let asked = interrupt.is_some_and(|i| i.turn == turn && i.covers(&background));
        if (busy || !background.is_empty()) && !asked {
            out.state = "busy";
            out.turn = Some(turn);
            out.turn_runs = busy;
            (out.background_ids, out.background) = background.into_iter().unzip();
            return Ok(out);
        }
        // Nothing to resume: let go of, `claude --resume` would find no conversation, and what
        // the daemon's process has begun for the device would be gone.
        if self.owned_unbegun(&sid) {
            out.state = "empty";
            out.message = Some(
                "nothing was said in this conversation yet, so there is nothing to open here; \
                 send its first prompt from your device, then try again"
                    .into(),
            );
            return Ok(out);
        }
        let command_id = format!("mac-{}", self.next_id());
        let r = self.let_go(&command_id, &sid, busy, now_ms(), true);
        if !r.ok {
            self.mac_commit()?;
            return Err(r.message.unwrap_or_else(|| "the daemon refused".into()));
        }
        out.message = r.message;
        let held = r
            .data
            .as_ref()
            .and_then(|d| d.get("held"))
            .and_then(Value::as_str);
        if matches!(held, Some("releasing" | "released"))
            && let Some(l) = self.owned_launch(&sid)
        {
            let free = held == Some("released");
            let handoff = Handoff {
                launch: l.rec.id.clone(),
                run: l.run,
                holder,
                until: Instant::now() + if free { HANDOFF_KEPT } else { HANDOFF_ENDING },
            };
            self.mac_handoffs.insert(sid.clone(), handoff);
            self.tell_queued_for_mac(&sid);
        }
        out.state = match held {
            Some("released") => "free",
            Some("mac") => "mac",
            Some("leftover") => "leftover",
            _ => "releasing",
        };
        if out.state == "free" {
            self.mac_free(&mut out);
        }
        self.mac_commit()?;
        Ok(out)
    }

    /// Where conversation `sid`, handed to a terminal by `mac_release`, is now: changes
    /// nothing but what the session records say. `free` once its process is gone and no
    /// other process has it open; `superseded` once the hand-off is over, or a process was
    /// started for it after all.
    pub fn mac_handoff_poll(&mut self, sid: &str, seen: &MacSeen) -> Result<MacRelease, String> {
        self.mac_with(seen, |e| e.mac_handoff_poll_now(sid))
    }

    fn mac_handoff_poll_now(&mut self, sid: &str) -> Result<MacRelease, String> {
        let mut out = self.mac_answer(sid);
        let Some(h) = self.mac_handoffs.get(sid).cloned() else {
            out.state = "superseded";
            return Ok(out);
        };
        let Some(l) = self.launches.get(&h.launch) else {
            out.state = "superseded";
            return Ok(out);
        };
        if l.run != h.run
            || l.held == Held::Daemon
            || l.rec.state != denrei_proto::LaunchState::Bound
        {
            self.mac_handoff_ended(sid);
            out.state = "superseded";
            self.mac_commit()?;
            return Ok(out);
        }
        self.mac_check_free(&h.launch);
        out.state = match self.launches[&h.launch].shown_held() {
            Held::Released => "free",
            Held::Mac => "mac",
            Held::Leftover => "leftover",
            Held::Releasing | Held::Daemon => "releasing",
        };
        match out.state {
            "free" => {
                if let Some(h) = self.mac_handoffs.get_mut(sid) {
                    h.until = Instant::now() + HANDOFF_KEPT;
                }
                self.mac_free(&mut out);
            }
            "mac" | "leftover" => self.mac_handoff_seen_open(sid),
            _ => {}
        }
        self.mac_commit()?;
        Ok(out)
    }

    /// `resume.release` gave up waiting for conversation `sid`: what waited goes on.
    pub fn mac_handoff_cancel(&mut self, sid: &str) {
        self.mac_handoff_ended(sid);
        self.commit();
    }

    /// Whether conversation `sid` is kept for a terminal now: while the process that asked
    /// for it lives (the watcher ends it once it is gone, `mac_handoff_gone`), else until
    /// its time is up.
    pub(super) fn mac_handoff_holds(&self, sid: &str) -> bool {
        self.mac_handoffs
            .get(sid)
            .is_some_and(|h| h.holder.is_some() || h.until > Instant::now())
    }

    /// The processes hand-offs are kept for: `(session, pid, start time)`, looked up by the
    /// watcher off the lock.
    pub fn mac_handoff_holders(&self) -> Vec<(String, u32, String)> {
        self.mac_handoffs
            .iter()
            .filter_map(|(sid, h)| {
                let (pid, start) = h.holder.clone()?;
                Some((sid.clone(), pid, start))
            })
            .collect()
    }

    /// The process hand-off `sid` was kept for (`pid`) is gone, and the terminal's agent
    /// wasn't seen with the conversation open: what waited goes on.
    pub fn mac_handoff_gone(&mut self, sid: &str, pid: u32) {
        if self
            .mac_handoffs
            .get(sid)
            .is_some_and(|h| h.holder.as_ref().is_some_and(|(p, _)| *p == pid))
        {
            tracing::info!(
                sid,
                pid,
                "the terminal a conversation was handed to is gone"
            );
            self.mac_handoff_ended(sid);
            self.commit();
        }
    }

    /// The hand-off of conversation `sid` is over: an instruction that waited for it starts
    /// the process, as one sent now would (unless the conversation is open at the Mac, or
    /// goes there).
    pub(super) fn mac_handoff_ended(&mut self, sid: &str) {
        if self.mac_handoffs.remove(sid).is_none() {
            return;
        }
        if self.sessions.get(sid).is_some_and(|s| !s.queue.is_empty()) {
            self.owned_queued(sid);
        }
    }

    /// The process hand-off `sid` was kept for (`pid`), or one it runs, has the conversation
    /// open, as the watcher saw: held `mac`, it is the Mac's as any terminal's, and what
    /// waited waits until it is closed there. A record of a process that is neither (another
    /// terminal) doesn't end the hand-off (`mac_handoff_seen_open`).
    pub fn mac_handoff_taken(&mut self, sid: &str, pid: u32) {
        let ours = self
            .mac_handoffs
            .get(sid)
            .is_some_and(|h| h.holder.as_ref().is_some_and(|(p, _)| *p == pid));
        if ours && self.held(sid) == Some(Held::Mac) {
            tracing::info!(
                sid,
                pid,
                "the terminal a conversation was handed to has it open"
            );
            self.mac_handoff_ended(sid);
            self.commit();
        }
    }

    /// Another process has conversation `sid` open: a hand-off kept for a time is over. One
    /// kept for a process stays until that process is gone (`mac_handoff_gone`): the
    /// process seen may not be its agent, and its agent may not have written its session
    /// record yet.
    pub(super) fn mac_handoff_seen_open(&mut self, sid: &str) {
        if self
            .mac_handoffs
            .get(sid)
            .is_some_and(|h| h.holder.is_none())
        {
            self.mac_handoff_ended(sid);
        }
    }

    /// Ends the hand-offs that have expired (the watcher, every 2 seconds).
    pub fn mac_handoffs_expire(&mut self) {
        let now = Instant::now();
        let over: Vec<String> = self
            .mac_handoffs
            .iter()
            .filter(|(_, h)| h.holder.is_none() && h.until <= now)
            .map(|(sid, _)| sid.clone())
            .collect();
        if over.is_empty() {
            return;
        }
        for sid in over {
            self.mac_handoff_ended(&sid);
        }
        self.commit();
    }

    /// What every answer to a hand-off of session `sid` says.
    fn mac_answer(&self, sid: &str) -> MacRelease {
        let s = self.sessions.get(sid);
        MacRelease {
            session: sid.to_owned(),
            agent: s.map_or(Agent::Claude, |s| s.rec.agent),
            state: "releasing",
            cwd: s.map(|s| s.rec.cwd.clone()).unwrap_or_default(),
            turn: None,
            turn_runs: false,
            background: vec![],
            background_ids: vec![],
            command: None,
            program: None,
            args: vec![],
            env: BTreeMap::new(),
            message: None,
        }
    }

    /// Fills in how a terminal opens the conversation.
    fn mac_free(&self, out: &mut MacRelease) {
        let Some(s) = self.sessions.get(&out.session) else {
            return;
        };
        let id = s.rec.agent_session_id.clone();
        out.program = self.mac_program(out.agent);
        let (var, dir, default) = match out.agent {
            Agent::Claude => ("CLAUDE_CONFIG_DIR", &self.locations.claude, ".claude"),
            Agent::Codex => ("CODEX_HOME", &self.locations.codex, ".codex"),
        };
        // Named only when it isn't the default: Claude Code keeps its sign-in apart for a
        // configuration directory named so.
        let named =
            (*dir != self.locations.home.join(default)).then(|| dir.to_string_lossy().into_owned());
        out.env.insert(var.to_owned(), named);
        out.args = match out.agent {
            Agent::Claude => vec!["--resume".into(), id],
            Agent::Codex => vec!["resume".into(), id],
        };
        out.command = Some(format!("{} {}", out.agent.as_str(), out.args.join(" ")));
    }

    /// The agent's command, as the request's read off the lock found it.
    fn mac_program(&self, agent: Agent) -> Option<String> {
        match agent {
            Agent::Claude => self.mac_programs.0.clone(),
            Agent::Codex => self.mac_programs.1.clone(),
        }
    }

    /// Stores and announces what changed; `Err` once the database has failed.
    fn mac_commit(&mut self) -> Result<(), String> {
        self.commit();
        if self.store_failed {
            return Err("the daemon's database failed; see its log".into());
        }
        Ok(())
    }

    /// The session of a conversation the Mac lists, by its session id or the agent's id.
    pub fn mac_session(&self, key: &str) -> Option<String> {
        self.sessions
            .values()
            .filter(|s| s.rec.status == SessionStatus::Active)
            .find(|s| s.rec.id == key || s.rec.agent_session_id == key)
            .map(|s| s.rec.id.clone())
            .filter(|sid| self.owned_launch(sid).is_some())
    }
}
