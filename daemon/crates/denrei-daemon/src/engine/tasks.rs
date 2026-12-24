//! What runs in the background of a session, and what did: as the drivers of the daemon's
//! agents tell it, for `tasks.list`, `task.output`, `task.stop` and `schedule.cancel`
//! (docs/spec/02-agent-adapters.md#background-tasks-on-a-device).

use denrei_proto::{SCHEDULE, TaskInfo, TaskOutput};

use super::*;
use crate::owned::agents::Place;
use crate::store::TaskRec;
use crate::tasks::{Door, Ended, LogPlan, Plan, TaskAsk};

/// How many subagents of a session are counted for.
const MAX_AGENTS: usize = 256;
/// The longest command line kept with a task, in characters.
const MAX_COMMAND: usize = 4000;

/// The driver of a session's agent, and what runs in it besides the turn.
pub(super) struct Live {
    /// The run it drives (`OwnedAction`).
    run: u64,
    door: Door,
    running: BTreeMap<String, TaskRec>,
    schedules: Vec<TaskInfo>,
}

/// What the daemon has seen a running subagent do.
#[derive(Debug, Clone, Default)]
pub(super) struct AgentWork {
    /// What the agent said it does.
    title: String,
    started_at: Option<i64>,
    /// How many tools it has called.
    calls: u32,
    /// Those that run: id and name.
    tools: Vec<(String, String)>,
}

/// What a task is called: its title, or its id.
fn named(title: &str, id: &str) -> String {
    if title.trim().is_empty() { id } else { title }.to_owned()
}

impl Live {
    /// Whether subagent `id` runs in the background.
    pub fn runs_agent(&self, id: &str) -> bool {
        let t = self.running.get(id);
        t.is_some_and(|t| t.info.kind == "subagent")
    }

    pub fn run(&self) -> u64 {
        self.run
    }
}

impl Engine {
    /// The driver of run `run` of owned session `sid` answers what is asked about its tasks at
    /// `door`, until the run ends.
    pub fn tasks_door(&mut self, sid: &str, run: u64, door: Door) {
        match self.tasks.get_mut(sid) {
            Some(l) if l.run == run => l.door = door,
            _ => {
                self.tasks_over(sid);
                self.tasks.insert(
                    sid.to_owned(),
                    Live {
                        run,
                        door,
                        running: BTreeMap::new(),
                        schedules: Vec::new(),
                    },
                );
                self.commit();
            }
        }
    }

    /// The driver of session `sid`, while its run is the one the daemon runs the session with.
    fn live(&self, sid: &str) -> Option<&Live> {
        let l = self.owned_launch(sid)?;
        self.tasks
            .get(sid)
            .filter(|t| t.run == l.run && l.held == owned::Held::Daemon)
    }

    /// What run `run` of session `sid` has besides its turn, all of it (`list`: its
    /// `background_tasks`, as `owned_background` gets it): what is new has started, and what is
    /// missing has ended, in a way nothing told.
    pub(super) fn note_tasks(&mut self, sid: &str, run: u64, list: &Value) {
        let entries: Vec<&Value> = list
            .get("background_tasks")
            .and_then(Value::as_array)
            .map(|l| l.iter().collect())
            .unwrap_or_default();
        let (schedules, tasks): (Vec<&Value>, Vec<&Value>) = entries
            .into_iter()
            .filter(|t| s_str(t, "id").is_some_and(|id| !id.is_empty()))
            .partition(|t| s_str(t, "type") == Some(SCHEDULE));
        let schedules: Vec<TaskInfo> = schedules
            .into_iter()
            .map(|t| {
                let flag = |k: &str| t.get(k).and_then(Value::as_bool) == Some(true);
                TaskInfo {
                    id: s_str(t, "id").unwrap_or_default().to_owned(),
                    kind: SCHEDULE.into(),
                    state: "scheduled".into(),
                    title: self.clip(s_str(t, "description").unwrap_or(""), MAX_COMMAND),
                    next_at: t.get("next_at").and_then(Value::as_i64),
                    recurring: flag("recurring"),
                    cancel: Some(if flag("wakeup") { "together" } else { "ask" }.into()),
                    ..TaskInfo::default()
                }
            })
            .collect();
        let mut tasks: Vec<TaskInfo> = tasks.into_iter().map(|t| self.task_info(t)).collect();
        // One that ran before the daemon followed the thread again: what it was known by.
        let known = |id: &str| {
            let live = self.tasks.get(sid);
            live.is_some_and(|l| l.running.contains_key(id))
        };
        if tasks
            .iter()
            .any(|t| t.started_at.is_none() && !known(&t.id))
        {
            let kept = self.store.tasks(sid).unwrap_or_default();
            for t in tasks.iter_mut().filter(|t| t.started_at.is_none()) {
                let was = kept.iter().find(|k| k.info.id == t.id);
                t.started_at = was.and_then(|k| k.info.started_at);
            }
        }
        let Some(live) = self.tasks.get_mut(sid).filter(|l| l.run == run) else {
            return;
        };
        live.schedules = schedules;
        let mut changed = Vec::new();
        let gone: Vec<String> = live
            .running
            .keys()
            .filter(|id| !tasks.iter().any(|t| &t.id == *id))
            .cloned()
            .collect();
        for id in gone {
            let mut rec = live.running.remove(&id).expect("listed");
            rec.info.state = "ended".into();
            rec.info.ended_at = Some(now_ms());
            changed.push(rec);
        }
        for mut info in tasks {
            if let Some(was) = live.running.get(&info.id) {
                info.started_at = info.started_at.or(was.info.started_at);
                info.command = info.command.take().or_else(|| was.info.command.clone());
                if was.info == info {
                    continue;
                }
            }
            let rec = TaskRec {
                session_id: sid.to_owned(),
                info,
                output: None,
            };
            live.running.insert(rec.info.id.clone(), rec.clone());
            changed.push(rec);
        }
        self.ops
            .extend(changed.into_iter().map(|t| StoreOp::Task(Box::new(t))));
    }

    /// A running task as a driver lists it.
    fn task_info(&self, t: &Value) -> TaskInfo {
        let shell = s_str(t, "type") != Some("subagent");
        let title = self.clip(s_str(t, "description").unwrap_or(""), MAX_RUNNING_TEXT);
        TaskInfo {
            id: s_str(t, "id").unwrap_or_default().to_owned(),
            kind: if shell { "shell" } else { "subagent" }.into(),
            state: "running".into(),
            command: s_str(t, "command")
                .map(|c| self.clip(c, MAX_COMMAND))
                .filter(|c| !c.is_empty() && *c != title),
            title,
            agent_type: s_str(t, "agent_type")
                .filter(|a| !a.is_empty())
                .map(|a| self.clip(a, MAX_RUNNING_TEXT)),
            started_at: t.get("started_at").and_then(Value::as_i64),
            by: s_str(t, "by").map(str::to_owned),
            can_stop: true,
            ..TaskInfo::default()
        }
    }

    /// Task `id` of run `run` of session `sid` ended, as `end` says.
    pub fn task_ended(&mut self, sid: &str, run: u64, id: &str, end: &Ended) {
        let Some(mut rec) = self
            .tasks
            .get_mut(sid)
            .filter(|l| l.run == run)
            .and_then(|l| l.running.remove(id))
        else {
            // It ran in the turn's foreground.
            return;
        };
        rec.info.state = end.state.into();
        rec.info.exit = end.exit;
        rec.info.ended_at = Some(now_ms());
        rec.output = end
            .output
            .as_ref()
            .map(|raw| crate::tasks::show(&self.redactor, raw));
        self.ops.push(StoreOp::Task(Box::new(rec)));
        self.commit();
    }

    /// What ended task `id` of session `sid` wrote, read after its end.
    pub fn task_wrote(&mut self, sid: &str, id: &str, output: TaskOutput) {
        let kept = self.store.task(sid, id).unwrap_or_default();
        if let Some(mut rec) = kept.filter(|t| t.info.state != "running") {
            rec.output = Some(output);
            self.ops.push(StoreOp::Task(Box::new(rec)));
            self.commit();
        }
    }

    /// The run that drove session `sid` is over: what ran in it has ended with a Claude Code
    /// process. A Codex thread's goes on until Codex unloads the thread, unseen.
    pub(super) fn tasks_over(&mut self, sid: &str) {
        let Some(live) = self.tasks.remove(sid) else {
            return;
        };
        let state = if sid.starts_with("claude:") {
            "stopped"
        } else {
            "ended"
        };
        for (_, mut rec) in live.running {
            rec.info.state = state.into();
            rec.info.ended_at = Some(now_ms());
            self.ops.push(StoreOp::Task(Box::new(rec)));
        }
    }

    /// At the daemon's start: what is stored as running ended while no daemon looked. (A Codex
    /// thread's that still runs is listed again as its thread is opened.)
    pub(super) fn recover_tasks(&mut self) -> anyhow::Result<()> {
        // What a daemon that was killed couldn't tell (`tell_work_over`).
        let mut cut: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for mut rec in self.store.running_tasks()? {
            if rec.session_id.starts_with("claude:") {
                let title = named(&rec.info.title, &rec.info.id);
                cut.entry(rec.session_id.clone()).or_default().push(title);
            }
            rec.info.state = "ended".into();
            self.ops.push(StoreOp::Task(Box::new(rec)));
        }
        for (sid, titles) in cut {
            self.background_cut(&sid, &titles);
        }
        Ok(())
    }

    /// The daemon stops, and Claude Code's processes with it: devices are told what that stops
    /// beside a turn, and what waits for the next process.
    pub(super) fn tell_work_over(&mut self) {
        let sids: Vec<String> = self
            .tasks
            .keys()
            .filter(|sid| sid.starts_with("claude:"))
            .cloned()
            .collect();
        for sid in sids {
            let Some(live) = self.live(&sid) else {
                continue;
            };
            let titles: Vec<String> = live
                .running
                .values()
                .map(|t| named(&t.info.title, &t.info.id))
                .collect();
            let scheduled = !live.schedules.is_empty();
            // Over in the same step, so that the next start doesn't tell of it again.
            self.tasks_over(&sid);
            if !titles.is_empty() {
                self.background_cut(&sid, &titles);
            }
            if scheduled {
                self.owned_notice(&sid, "schedule.waits", Text::schedule_waits());
            }
        }
    }

    fn background_cut(&mut self, sid: &str, titles: &[String]) {
        let text = Text::background_stopped_by_restart(&self.clip(&titles.join(", "), 400));
        self.owned_notice(sid, "background.stopped", text);
    }

    /// What runs in the background of session `sid` in the daemon's own process and ends with
    /// it: ids and titles. What is scheduled doesn't: Claude Code takes it up again.
    pub(super) fn work(&self, sid: &str) -> Vec<(String, String)> {
        // As its driver lists it: the summary has a few only.
        let run = self.owned_launch(sid).map(|l| l.run);
        if let Some(live) = self.tasks.get(sid).filter(|l| Some(l.run) == run) {
            return live
                .running
                .values()
                .map(|t| (t.info.id.clone(), named(&t.info.title, &t.info.id)))
                .collect();
        }
        self.sessions.get(sid).map_or_else(Vec::new, |s| {
            s.background
                .iter()
                .filter(|t| t.kind != SCHEDULE && t.by.as_deref() != Some("mac"))
                .map(|t| (t.id.clone(), named(&t.description, &t.id)))
                .collect()
        })
    }

    /// The titles of `work`.
    pub(super) fn work_titles(&self, sid: &str) -> Vec<String> {
        self.work(sid).into_iter().map(|(_, title)| title).collect()
    }

    /// Whether something is scheduled in session `sid`'s conversation.
    pub(super) fn has_schedule(&self, sid: &str) -> bool {
        self.live(sid).is_some_and(|l| !l.schedules.is_empty())
            || self
                .sessions
                .get(sid)
                .is_some_and(|s| s.background.iter().any(|t| t.kind == SCHEDULE))
    }

    /// What `tasks.list` answers for session `sid`: what runs besides its turn, oldest first;
    /// the subagents its turn waits for; what is scheduled; and what has ended, the latest first.
    #[allow(clippy::result_large_err)]
    pub fn tasks_list(&self, sid: &str) -> Result<Vec<TaskInfo>, CommandResult> {
        let Some(s) = self.sessions.get(sid) else {
            return Err(CommandResult::err(
                "",
                "no_session",
                Text::unknown_session(),
            ));
        };
        let live = self.live(sid);
        let mut running: Vec<TaskInfo> = live
            .map(|l| l.running.values().map(|t| t.info.clone()).collect())
            .unwrap_or_default();
        running.sort_by_key(|t| t.started_at);
        // They end with the turn.
        let waited_for = s
            .subagents
            .iter()
            .filter(|a| !running.iter().any(|t| t.id == a.id))
            .map(|a| TaskInfo {
                id: a.id.clone(),
                kind: "subagent".into(),
                state: "running".into(),
                agent_type: a.agent_type.clone(),
                ..TaskInfo::default()
            })
            .collect::<Vec<_>>();
        running.extend(waited_for);
        for t in &mut running {
            let Some(w) = s.agent_work.get(&t.id) else {
                continue;
            };
            if t.title.is_empty() {
                t.title.clone_from(&w.title);
            }
            t.started_at = t.started_at.or(w.started_at);
            t.calls = Some(w.calls);
            t.tool = w.tools.last().map(|(_, name)| name.clone());
        }
        running.extend(live.map(|l| l.schedules.clone()).unwrap_or_default());
        let ended = self.store.tasks(sid).unwrap_or_default();
        running.extend(
            ended
                .into_iter()
                .filter(|t| t.info.state != "running")
                .map(|t| t.info),
        );
        Ok(running)
    }

    /// Subagent `agent` of session `sid` has started: from here on, what it calls is counted.
    pub fn agent_began(&mut self, sid: &str, agent: &str, title: &str) {
        let title = self.clip(title, MAX_RUNNING_TEXT);
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        if s.agent_work.len() >= MAX_AGENTS && !s.agent_work.contains_key(agent) {
            return;
        }
        s.agent_work.entry(agent.to_owned()).or_insert(AgentWork {
            title,
            started_at: Some(now_ms()),
            ..AgentWork::default()
        });
    }

    /// Subagent `agent` calls tool `name`.
    pub fn agent_calls(&mut self, sid: &str, agent: &str, call: &str, name: &str) {
        let name = self.clip(&self.redactor.text(name), MAX_RUNNING_TEXT);
        if let Some(w) = self.agent_work(sid, agent)
            && !w.tools.iter().any(|(id, _)| id == call)
        {
            w.calls = w.calls.saturating_add(1);
            if w.tools.len() == 16 {
                w.tools.remove(0);
            }
            w.tools.push((call.to_owned(), name));
        }
    }

    /// ...which is over.
    pub fn agent_called(&mut self, sid: &str, agent: &str, call: &str) {
        if let Some(w) = self.agent_work(sid, agent) {
            w.tools.retain(|(id, _)| id != call);
        }
    }

    fn agent_work(&mut self, sid: &str, agent: &str) -> Option<&mut AgentWork> {
        self.sessions.get_mut(sid)?.agent_work.get_mut(agent)
    }

    /// Subagent `agent` of session `sid`, for which its turn waited, has ended as `state`: it is
    /// kept as those of the background are.
    pub(super) fn foreground_agent_over(&mut self, sid: &str, agent: &str, state: &str) {
        let Some(s) = self.sessions.get(sid) else {
            return;
        };
        let (Some(was), Some(w)) = (
            s.subagents.iter().find(|a| a.id == agent),
            s.agent_work.get(agent),
        ) else {
            return;
        };
        // One of the background is kept by its own end (`task_ended`).
        if matches!(self.store.task(sid, agent), Ok(None)) {
            let info = TaskInfo {
                id: agent.to_owned(),
                kind: "subagent".into(),
                state: state.to_owned(),
                title: w.title.clone(),
                agent_type: was.agent_type.clone(),
                started_at: w.started_at,
                ended_at: Some(now_ms()),
                ..TaskInfo::default()
            };
            self.ops.push(StoreOp::Task(Box::new(TaskRec {
                session_id: sid.to_owned(),
                info,
                output: None,
            })));
        }
    }

    /// Where the log of subagent `task` of session `sid` is, and the subagent's state, as far as
    /// the daemon knows it: of a Claude Code subagent the files may say more.
    #[allow(clippy::result_large_err)]
    pub fn task_log_plan(
        &self,
        sid: &str,
        task: &str,
    ) -> Result<(LogPlan, Option<String>), CommandResult> {
        let unknown = || CommandResult::err("", "not_found", Text::task_unknown());
        let s = self.sessions.get(sid).ok_or_else(unknown)?;
        let live = self.live(sid);
        let state = if s.subagents.iter().any(|a| a.id == task)
            || live.is_some_and(|l| l.runs_agent(task))
        {
            Some("running".to_owned())
        } else {
            let kept = self.store.task(sid, task).unwrap_or_default();
            let kept = kept.filter(|t| t.info.kind == "subagent");
            kept.map(|t| t.info.state)
        };
        let plan = match s.rec.agent {
            Agent::Claude => LogPlan::Transcript(
                self.agent_transcript(sid, task).ok_or_else(unknown)?,
                self.agents_place(sid).ok_or_else(unknown)?,
            ),
            Agent::Codex => {
                state.as_ref().ok_or_else(unknown)?;
                LogPlan::Codex(
                    live.map(|l| l.door.clone()),
                    self.codex.clone().ok_or_else(unknown)?,
                    s.rec.cwd.clone(),
                )
            }
        };
        Ok((plan, state))
    }

    /// Where the files of the subagents of Claude Code session `sid` are.
    pub fn agents_place(&self, sid: &str) -> Option<Place> {
        let s = self.sessions.get(sid)?;
        if s.rec.agent != Agent::Claude {
            return None;
        }
        let path = s.rec.transcript_path.as_deref()?;
        Some(Place {
            dir: std::path::Path::new(path.strip_suffix(".jsonl")?).join("subagents"),
            log: path.into(),
            since: s.mac_since,
        })
    }

    /// The watcher sees that the process at the Mac that has session `sid`'s conversation
    /// started at `since`, or that none has it: where to look for the subagents it runs.
    pub fn mac_agents_place(&mut self, sid: &str, since: Option<i64>) -> Option<(Place, Redactor)> {
        let was = std::mem::replace(&mut self.sessions.get_mut(sid)?.mac_since, since);
        // Just gone: what it did last is read once more.
        since.or(was)?;
        Some((self.agents_place(sid)?, self.redactor.clone()))
    }

    /// The commands and subagents that run at the Mac in session `sid`'s conversation: its summary names them.
    pub fn mac_agents(&mut self, sid: &str, running: &[TaskInfo]) {
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        let agents: Vec<_> = running
            .iter()
            .take(MAX_RUNNING)
            .map(|t| denrei_proto::BackgroundTask {
                id: t.id.clone(),
                kind: t.kind.clone(),
                description: t.title.clone(),
                agent_type: t.agent_type.clone(),
                by: Some("mac".into()),
            })
            .collect();
        if s.mac_agents != agents {
            s.mac_agents = agents;
            self.dirty.insert(sid.to_owned());
            self.commit();
        }
    }

    /// How Codex is reached for the log of a subagent whose thread's session has no driver.
    pub fn set_codex(&mut self, connector: std::sync::Arc<dyn crate::owned::codex::Connector>) {
        self.codex = Some(connector);
    }

    /// Where the output of task `task` of session `sid` is, and the task's state.
    #[allow(clippy::result_large_err)]
    pub fn task_output_plan(&self, sid: &str, task: &str) -> Result<(Plan, String), CommandResult> {
        let unknown = || CommandResult::err("", "not_found", Text::task_unknown());
        let s = self.sessions.get(sid).ok_or_else(unknown)?;
        let live = self.live(sid);
        let running = live.and_then(|l| l.running.get(task));
        let subagent = running.is_some_and(|t| t.info.kind == "subagent")
            || s.subagents.iter().any(|a| a.id == task);
        if s.rec.agent == Agent::Claude && subagent {
            let path = self.agent_transcript(sid, task).ok_or_else(unknown)?;
            return Ok((Plan::Transcript(path), "running".into()));
        }
        if let (Some(l), Some(_)) = (live, running) {
            return Ok((Plan::Ask(l.door.clone()), "running".into()));
        }
        let rec = self
            .store
            .task(sid, task)
            .unwrap_or_default()
            .ok_or_else(unknown)?;
        match rec.output {
            Some(o) => Ok((Plan::Kept(o), rec.info.state)),
            None => Err(CommandResult::err("", "no_output", Text::task_unread())),
        }
    }

    /// The transcript of Claude Code subagent `agent` of session `sid`.
    pub fn agent_transcript(&self, sid: &str, agent: &str) -> Option<std::path::PathBuf> {
        let named = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        if agent.is_empty() || !agent.chars().all(named) {
            return None;
        }
        let path = self.sessions.get(sid)?.rec.transcript_path.as_deref()?;
        let dir = std::path::Path::new(path.strip_suffix(".jsonl")?).join("subagents");
        Some(dir.join(format!("agent-{agent}.jsonl")))
    }

    /// Which tasks a `task.stop` of `task` ends (without one, all of the session's own that
    /// run; asked again as `command_id`, it ends nothing more), and the driver to ask. `mac`: the user knows that it is the Mac's, or may be.
    #[allow(clippy::result_large_err)]
    pub fn task_stop_plan(
        &mut self,
        command_id: &str,
        sid: &str,
        task: Option<&str>,
        mac: bool,
    ) -> Result<(Door, Vec<String>), CommandResult> {
        if !self.sessions.contains_key(sid) {
            return Err(CommandResult::err(
                "",
                "no_session",
                Text::unknown_session(),
            ));
        }
        // Ended meanwhile: what was asked for is so.
        let over = || CommandResult::ok("", Some(Text::task_over()));
        let of_mac = || CommandResult::err("", "of_mac", Text::task_of_mac());
        let live = self.live(sid);
        if let Some(id) = task {
            let live = live.ok_or_else(over)?;
            let t = live.running.get(id).ok_or_else(over)?;
            if t.info.by.is_some() && !mac {
                return Err(of_mac());
            }
            return Ok((live.door.clone(), vec![id.to_owned()]));
        }
        let door = live.map(|l| l.door.clone());
        let running = || live.into_iter().flat_map(|l| l.running.values());
        let the_macs = running().any(|t| t.info.by.is_some());
        let ids: Vec<String> = running()
            .filter(|t| t.info.by.is_none())
            .map(|t| t.info.id.clone())
            .collect();
        // Asked again: those the first time ended are only waited for, however it went.
        if let Some((_, first)) = self.task_stops.iter().find(|(c, _)| c == command_id) {
            let runs = ids.iter().any(|i| first.contains(i));
            let on = || CommandResult::err("", "still_runs", Text::task_runs_on());
            return Err(if runs { on() } else { over() });
        }
        if self.task_stops.len() == 32 {
            self.task_stops.pop_front();
        }
        self.task_stops
            .push_back((command_id.to_owned(), ids.clone()));
        match door {
            Some(door) if !ids.is_empty() => Ok((door, ids)),
            _ => Err(if the_macs { of_mac() } else { over() }),
        }
    }

    /// `schedule.cancel` of schedule `schedule` in session `sid`: the wakeups Claude Code set
    /// itself are cancelled together, once no turn runs; for another, Claude is asked to, with
    /// an instruction of the device's.
    pub(super) fn schedule_cancel(
        &mut self,
        device: &str,
        device_id: Option<&str>,
        cmd: &Command,
        sid: &str,
        schedule: &str,
    ) -> CommandResult {
        let id = cmd.command_id.as_str();
        if let Err(r) = self.check_live(sid, cmd.sent_at) {
            return r;
        }
        let found = self
            .live(sid)
            .and_then(|l| Some((l, l.schedules.iter().find(|t| t.id == schedule)?)));
        let Some((live, found)) = found else {
            return CommandResult::err(id, "not_found", Text::schedule_gone());
        };
        if found.cancel.as_deref() == Some("together") {
            let _ = live.door.send(TaskAsk::CancelWakeups);
            let text = if self.sessions[sid].rec.turn == TurnState::Idle {
                Text::schedule_cancelling()
            } else {
                Text::schedule_after_turn()
            };
            return CommandResult::ok(id, Some(text));
        }
        // It goes into an instruction.
        let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        if schedule.len() > 64 || !schedule.chars().all(plain) {
            return CommandResult::err(id, "not_found", Text::schedule_gone());
        }
        let ask = Command {
            op: CommandOp::PromptSend {
                s: sid.to_owned(),
                text: format!(
                    "Cancel the scheduled task {schedule} with the CronDelete tool, and reply with one short line."
                ),
                attachments: Vec::new(),
                epoch: None,
                after_seq: None,
                command: None,
            },
            ..cmd.clone()
        };
        self.command_inner(device, device_id, &ask)
    }
}
