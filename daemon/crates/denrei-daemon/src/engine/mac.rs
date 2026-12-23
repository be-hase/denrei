//! The conversations devices started or resumed, as the Mac lists them (`denrei resume`,
//! denrei for Mac's menu), and letting one go to open it in a terminal there
//! (docs/spec/02-agent-adapters.md#opening-them-at-the-mac).

use serde::Serialize;

use super::*;

/// A conversation the daemon runs for a device (a bound launch it owns), as the Mac lists
/// it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct MacConversation {
    /// The session's id (`claude:<id>`, `codex:<id>`).
    pub session: String,
    pub agent: Agent,
    /// The agent's id of it: what `claude --resume` and `codex resume` take.
    pub id: String,
    /// The user's name for it, else the agent's title.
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
    /// A turn runs or stops (an open approval is part of a turn).
    pub busy: bool,
    pub last_active_at: i64,
}

/// The answer to a request to let a conversation go for the Mac.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct MacRelease {
    pub session: String,
    pub agent: Agent,
    /// `free`: open it with `program` and `args` in `cwd` now. `releasing`: the daemon's
    /// process is still ending; ask again. `busy`: a turn runs and no interrupt was asked
    /// for, so nothing was changed. `mac`, `leftover`: as `held` says; nothing opens it.
    pub state: &'static str,
    pub cwd: String,
    /// The command that opens it (`claude --resume <id>`, `codex resume <id>`), only while
    /// it is `free`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// The agent's command, as launches find it (`launch.claude`, `launch.codex`, else the
    /// usual places); `None` when none is found.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// What the daemon said, in English.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl Engine {
    /// The conversations devices started or resumed that the daemon runs, newest first. A
    /// Claude Code conversation shown free is checked against Claude Code's session records
    /// first, as before an attach hint is given.
    pub fn mac_conversations(&mut self) -> Vec<MacConversation> {
        let mut sids: Vec<String> = self
            .sessions
            .values()
            .filter(|s| s.rec.status == SessionStatus::Active)
            .map(|s| s.rec.id.clone())
            .filter(|sid| self.owned_launch(sid).is_some())
            .collect();
        sids.sort_by_key(|sid| std::cmp::Reverse(self.sessions[sid].rec.last_active_at));
        sids.iter()
            .filter_map(|sid| self.mac_conversation(sid))
            .collect()
    }

    fn mac_conversation(&mut self, sid: &str) -> Option<MacConversation> {
        let (lid, device) = {
            let l = self.owned_launch(sid)?;
            (l.rec.id.clone(), l.rec.device_name.clone())
        };
        let s = self.sessions.get(sid)?;
        let agent = s.rec.agent;
        let held = match agent {
            Agent::Claude => {
                self.mac_check_free(&lid);
                self.launches[&lid].shown_held().as_str()
            }
            Agent::Codex => "shared",
        };
        let s = &self.sessions[sid];
        let busy = match agent {
            Agent::Claude => self.owned_busy(sid),
            Agent::Codex => s.turn_active() || s.rec.turn == TurnState::Stopping,
        };
        Some(MacConversation {
            session: sid.to_owned(),
            agent,
            id: s.rec.agent_session_id.clone(),
            title: s.rec.label.clone().or_else(|| s.rec.title.clone()),
            cwd: s.rec.cwd.clone(),
            device,
            held,
            busy,
            last_active_at: s.rec.last_active_at,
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

    /// Lets conversation `key` (a session id, or the agent's id of it) go so that it can be
    /// opened at the Mac: `session.release` as a device asks it, but that during a turn
    /// nothing is changed unless `interrupt` is asked for. A Codex thread needs nothing let
    /// go of. `Err`: no such conversation, or the daemon refused (its English).
    pub fn mac_release(&mut self, key: &str, interrupt: bool) -> Result<MacRelease, String> {
        let Some(sid) = self.mac_session(key) else {
            return Err(format!(
                "no conversation a device started or resumed is {key}; `denrei resume` lists them"
            ));
        };
        let s = &self.sessions[&sid];
        let agent = s.rec.agent;
        let id = s.rec.agent_session_id.clone();
        let mut out = MacRelease {
            session: sid.clone(),
            agent,
            state: "free",
            cwd: s.rec.cwd.clone(),
            command: None,
            program: None,
            args: vec![],
            message: None,
        };
        if agent == Agent::Claude {
            let busy = self
                .owned_launch(&sid)
                .is_some_and(|l| l.shown_held() == Held::Daemon)
                && self.owned_busy(&sid);
            if busy && !interrupt {
                out.state = "busy";
                return Ok(out);
            }
            let command_id = format!("mac-{}", self.next_id());
            let r = self.session_release(&command_id, &sid, interrupt, now_ms());
            if !r.ok {
                return Err(r.message.unwrap_or_else(|| "the daemon refused".into()));
            }
            let data = r.data.unwrap_or_default();
            out.state = match data.get("held").and_then(Value::as_str) {
                Some("released") => "free",
                Some("mac") => "mac",
                Some("leftover") => "leftover",
                _ => "releasing",
            };
            out.message = r.message;
            if out.state != "free" {
                return Ok(out);
            }
        }
        let configured = match agent {
            Agent::Claude => self.cfg.claude_bin.as_deref(),
            Agent::Codex => self.cfg.codex_bin.as_deref(),
        };
        out.program = crate::launch::find_bin(agent, configured, &self.locations.home)
            .map(|p| p.to_string_lossy().into_owned());
        out.args = match agent {
            Agent::Claude => vec!["--resume".into(), id.clone()],
            Agent::Codex => vec!["resume".into(), id.clone()],
        };
        out.command = Some(format!("{} {}", agent.as_str(), out.args.join(" ")));
        Ok(out)
    }

    /// The session of a conversation the Mac lists, by its session id or the agent's id.
    fn mac_session(&self, key: &str) -> Option<String> {
        self.sessions
            .values()
            .filter(|s| s.rec.status == SessionStatus::Active)
            .find(|s| s.rec.id == key || s.rec.agent_session_id == key)
            .map(|s| s.rec.id.clone())
            .filter(|sid| self.owned_launch(sid).is_some())
    }
}
