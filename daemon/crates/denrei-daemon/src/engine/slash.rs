//! Slash commands from devices (docs/spec/02-agent-adapters.md#slash-commands): which
//! session a `commands.list` reads for, the text a `prompt.send` with `command` delivers,
//! and the built-ins the daemon runs (`session.command`).

use denrei_proto::{Agent, LaunchState, PromptCommand, Text};

use super::*;
use crate::launch::{Action, slash};

/// The most characters of a command's output shown (`command.output`).
const MAX_OUTPUT: usize = slash::MAX_OUTPUT_TEXT;

impl Engine {
    /// What `commands.list` for session `sid` reads: its agent, its directory, and whether
    /// it was launched from a device (bound to its launch).
    #[allow(clippy::result_large_err)]
    pub fn commands_target(&self, sid: &str) -> Result<(Agent, String, bool), CommandResult> {
        let Some(s) = self.sessions.get(sid) else {
            return Err(CommandResult::err(
                "",
                "no_session",
                Text::unknown_session(),
            ));
        };
        if s.rec.status != SessionStatus::Active || !s.rec.rc {
            return Err(CommandResult::err("", "rc_off", Text::session_rc_off()));
        }
        Ok((
            s.rec.agent,
            s.rec.cwd.clone(),
            self.bound_launch(sid).is_some(),
        ))
    }

    /// The id of the launch session `sid` is bound to, if any.
    fn bound_launch(&self, sid: &str) -> Option<String> {
        let lid = self.sessions.get(sid)?.launch.as_ref()?.id.clone();
        self.launches
            .get(&lid)
            .filter(|l| {
                l.rec.state == LaunchState::Bound && l.rec.session_id.as_deref() == Some(sid)
            })
            .map(|_| lid)
    }

    /// The session's directory and agent, for reading its commands before an instruction
    /// with `command` is checked against them. `None`: nothing to read (a list read less
    /// than `FRESH` ago is there), or the instruction won't be taken anyway
    /// (`command_list_admissible`).
    pub fn command_list_wanted(
        &self,
        cmd: &Command,
        received: i64,
        offset: Option<i64>,
        sender: (&str, Option<&str>),
    ) -> Option<(Agent, String)> {
        let (agent, cwd) = self.command_list_admissible(cmd, received, offset, sender)?;
        self.command_lists
            .usable(agent, &cwd)
            .is_none()
            .then_some((agent, cwd))
    }

    /// The session's agent and directory, if instruction `cmd` (with `command`) would be
    /// taken were its command checked: its session connected, synced and not provisional,
    /// and the instruction fresh, no replay, and admissible as sent (`epoch` and
    /// `after_seq`, a stop from the same sender, its images). `received` is when it came;
    /// `offset` the channel's clock offset, `None` for a sealed command (its own window);
    /// `sender` the device's name and id. Asked again once a read of the list may start.
    pub fn command_list_admissible(
        &self,
        cmd: &Command,
        received: i64,
        offset: Option<i64>,
        (device, device_id): (&str, Option<&str>),
    ) -> Option<(Agent, String)> {
        let CommandOp::PromptSend {
            s: sid,
            command: Some(_),
            epoch,
            after_seq,
            attachments,
            ..
        } = &cmd.op
        else {
            return None;
        };
        // A device revoked since it sent the instruction: dispatch would refuse it.
        if device_id.is_some_and(|id| self.device_revoked(id)) {
            return None;
        }
        let s = self.sessions.get(sid)?;
        if s.rec.status != SessionStatus::Active || !s.rec.rc || !s.rec.synced || s.provisional {
            return None;
        }
        let sent = match offset {
            Some(offset) => {
                let sent = cmd.sent_at.saturating_add(offset);
                if received.saturating_sub(sent) > self.cfg.stale_threshold.as_millis() as i64 {
                    return None;
                }
                sent
            }
            None => {
                if super::sealed_refusal(cmd, received).is_some() {
                    return None;
                }
                cmd.sent_at
            }
        };
        if sent < s.rec.rc_epoch_at || self.stored_result(&cmd.command_id).is_some() {
            return None;
        }
        let owner = Self::owner_of(device, device_id);
        if self
            .prompt_admissible(device, device_id, cmd, sid, *epoch, *after_seq)
            .is_err()
            || self
                .check_attachments(&cmd.command_id, &owner, attachments, Some(sid))
                .is_err()
        {
            return None;
        }
        Some((s.rec.agent, s.rec.cwd.clone()))
    }

    /// What an instruction with command `c` delivers to session `sid`: `/name args` or
    /// `$name args`. Refused (`bad_command`) when the session's list, read less than `FRESH`
    /// ago, doesn't have it as a command the agent runs, or it is a built-in that runs
    /// otherwise; without such a list (`unavailable`), as it can't be checked.
    #[allow(clippy::result_large_err)]
    pub(super) fn agent_command_text(
        &self,
        sid: &str,
        c: &PromptCommand,
    ) -> Result<String, CommandResult> {
        let refuse = |code: &str, why: Text| Err(CommandResult::err("", code, why));
        let Some(s) = self.sessions.get(sid) else {
            return refuse("no_session", Text::unknown_session());
        };
        if !slash::valid_args(&c.args) {
            return refuse("bad_request", Text::bad_command_args());
        }
        let agent = s.rec.agent;
        let other_builtin = slash::builtins(agent)
            .iter()
            .any(|b| b.name == c.name && b.run != slash::Run::Agent);
        if !slash::valid_name(&c.name) || other_builtin {
            return refuse("bad_command", Text::not_an_agent_command());
        }
        let Some(listed) = self.command_lists.usable(agent, &s.rec.cwd) else {
            return refuse("unavailable", Text::commands_unavailable());
        };
        if !slash::runs_in_agent(agent, &listed.items, &c.name) {
            return refuse("bad_command", Text::not_an_agent_command());
        }
        Ok(slash::command_text(agent, &c.name, &c.args))
    }

    /// `session.command`: built-in `name` the daemon runs for session `sid`.
    pub(super) fn session_command(
        &mut self,
        cmd: &Command,
        sid: &str,
        name: &str,
        args: Option<&str>,
    ) -> CommandResult {
        let id = cmd.command_id.as_str();
        let err = |code: &str, why: Text| CommandResult::err(id, code, why);
        let Some(s) = self.sessions.get(sid) else {
            return err("no_session", Text::unknown_session());
        };
        let args = args.unwrap_or_default();
        if !slash::valid_args(args) {
            return err("bad_request", Text::bad_command_args());
        }
        let agent = s.rec.agent;
        let Some(b) = slash::daemon_builtin(agent, name) else {
            return err("bad_command", Text::command_not_offered());
        };
        let cwd = s.rec.cwd.clone();
        let uuid = sid.strip_prefix("claude:").map(str::to_owned);
        let lid = self.bound_launch(sid);
        if b.launched_only && lid.is_none() {
            return err("not_launched", Text::command_launched_only());
        }
        if let Err(mut r) = self.check_live(sid, cmd.sent_at) {
            r.command_id = id.to_owned();
            return r;
        }
        if agent == Agent::Claude && uuid.is_none() {
            return err("bad_command", Text::command_not_offered());
        }
        let question = args.trim();
        match (agent, b.name) {
            (Agent::Codex, "compact") => {
                let lid = lid.expect("launched");
                self.codex_compact(id, &lid, sid)
            }
            (Agent::Claude, "btw") if question.is_empty() => {
                err("bad_request", Text::command_needs_args())
            }
            (Agent::Claude, "compact") => {
                let lid = lid.expect("launched");
                if let Some(why) = self.launch_busy(&lid, sid, Text::busy_running()) {
                    return err("busy", why);
                }
                // Stopped, a background task the session left running would end with it.
                if self
                    .sessions
                    .get(sid)
                    .is_some_and(|s| !s.background.is_empty())
                {
                    return err("busy", Text::busy_background());
                }
                // The settings it resumes with must still be allowed (unsafe modes may have
                // been turned off since the launch).
                let settings = self.launches[&lid].rec.settings.clone();
                if let Err(why) = crate::launch::settings::check(
                    Agent::Claude,
                    &settings,
                    self.cfg.allow_unsafe_modes,
                    &[],
                ) {
                    return err("bad_setting", why);
                }
                if !self.begin_restart(&lid, sid, settings, false, Some(args.trim().to_owned())) {
                    return err("unsynced", Text::unsynced());
                }
                tracing::info!(sid, launch = %lid, "compacting a launched session");
                CommandResult::ok(id, Some(Text::compacting()))
            }
            _ => {
                // `/context` and `/btw` read the Claude session they are for.
                let resume = matches!(b.name, "context" | "btw")
                    .then_some(uuid)
                    .flatten();
                self.act(Action::CommandReport {
                    sid: sid.to_owned(),
                    command_id: id.to_owned(),
                    agent,
                    name: b.name.to_owned(),
                    resume,
                    cwd,
                    args: question.to_owned(),
                });
                CommandResult::ok(id, Some(Text::command_running()))
            }
        }
    }

    /// What built-in `name` of `session.command` `command_id` (with `args`, none when
    /// empty) said for session `sid` (`command.output`), or why it said nothing (notice
    /// `command.failed`).
    pub fn command_output(
        &mut self,
        sid: &str,
        command_id: &str,
        name: &str,
        args: &str,
        result: Result<slash::Output, Text>,
    ) {
        if !self.sessions.contains_key(sid) {
            return;
        }
        // A diff is kept within its bytes (masked first), cut at a line; Markdown, within
        // the characters the agents' reports have.
        let body = match result {
            Ok(out) => EventBody::CommandOutput {
                command_id: command_id.to_owned(),
                name: name.to_owned(),
                args: (!args.is_empty()).then(|| self.clip(args, slash::MAX_ARGS)),
                text: match out.format {
                    Some(_) => {
                        let mut text = self.redactor.text(&out.text);
                        crate::launch::git::bound(&mut text);
                        text
                    }
                    None => self.clip(&out.text, MAX_OUTPUT),
                },
                format: out.format.map(str::to_owned),
            },
            Err(why) => EventBody::notice(
                NoticeLevel::Warn,
                "command.failed",
                Text::command_failed(name, &self.masked_text(&why)),
                None,
            ),
        };
        self.emit(sid, body);
        self.commit();
    }
}
