//! What a Codex thread runs beside its turns, as a device looks at it and ends it
//! (docs/spec/02-agent-adapters.md#background-tasks-on-a-device).

use std::collections::{HashMap, HashSet, VecDeque};

use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::{Event, Thread, WorkOwner, work};
use crate::task_log::{Entry, What};
use crate::tasks::{Ended, Raw, Tail, TaskAsk};

/// How many ended commands are remembered.
const OVER: usize = 64;

/// Tasks being stopped, a subagent with the turn it was shown with.
pub(super) type Stop = Vec<(String, Option<String>)>;

/// What the driver keeps of the commands and subagents besides whose they are.
#[derive(Default)]
pub(super) struct Tasks {
    /// The end of what each command that runs wrote, and when it started (ms since the
    /// epoch), by its item: Codex says both only as they come.
    outputs: HashMap<String, (Tail, Option<i64>)>,
    /// The commands the running turn waits for. Codex reports the tokens used once it has
    /// handed the turn what its calls gave: one that runs on then has gone to the background.
    /// Each with its turn: word of one that is over may come late.
    front: Vec<(String, String)>,
    /// Those the turn waited for as its interrupt was sent.
    pub stopped: Vec<String>,
    /// The commands ended on purpose: how they end isn't a failure, nor news.
    ending: HashSet<String>,
    /// What stopped turns waited for, which is being ended: never in the background.
    waited: Vec<String>,
    /// The commands that ended last: a list read before one did names it still.
    over: VecDeque<String>,
    /// The subagents that run, as devices were last shown them.
    agents: HashMap<String, work::Shown>,
    /// What each subagent does right now, with its turn: Codex lists an item once it is over.
    doing: HashMap<String, Vec<Entry>>,
    /// How each subagent's last turn ended.
    turns: HashMap<String, &'static str>,
    /// The tasks a device stopped, until none of them runs.
    stops: Vec<(Stop, oneshot::Sender<()>)>,
    /// What runs, as the engine was last told.
    pub shown: Value,
}

impl Thread {
    /// Keeps what notification `method` says of the thread's commands.
    pub(super) fn note_output(&mut self, method: &str, p: &Value) {
        let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        let item = p.get("item").unwrap_or(&Value::Null);
        match method {
            "item/started" if s(item, "type").as_deref() == Some("commandExecution") => {
                let id = s(item, "id").unwrap_or_default();
                let at = item.get("startedAtMs").and_then(Value::as_i64);
                self.tasks.outputs.insert(id.clone(), (Tail::default(), at));
                let turn = s(p, "turnId").unwrap_or_default();
                self.tasks.front.push((turn, id));
            }
            "item/commandExecution/outputDelta" => {
                if let (Some(id), Some(delta)) = (s(p, "itemId"), s(p, "delta")) {
                    let missed = || (Tail::from_middle(), None);
                    let (tail, _) = self.tasks.outputs.entry(id).or_insert_with(missed);
                    tail.push(&delta);
                }
            }
            "thread/tokenUsage/updated" => {
                let turn = s(p, "turnId").unwrap_or_default();
                let before = self.tasks.front.len();
                self.tasks.front.retain(|(t, _)| *t != turn);
                if self.tasks.front.len() != before {
                    self.ask_work(false);
                }
            }
            "turn/completed" => {
                let turn = p.get("turn").and_then(|t| s(t, "id")).unwrap_or_default();
                self.tasks.front.retain(|(t, _)| *t != turn);
            }
            _ => {}
        }
    }

    /// The turn's interrupt is sent: what it waits for right now ends with it, and is never in
    /// the background, though Codex hands the turn what its calls gave as it is interrupted.
    pub(super) fn note_interrupt(&mut self, turn: &str) {
        let its = self.tasks.front.iter().filter(|(t, _)| t == turn);
        self.tasks.stopped = its.map(|(_, id)| id.clone()).collect();
        self.tasks.waited = self.tasks.stopped.clone();
    }

    /// Command `item` ended: the engine is told how, and what it wrote. Whether it ended by
    /// itself, and not because it was ended.
    pub(super) fn command_over(&mut self, item: &Value) -> bool {
        let id = item.get("id").and_then(Value::as_str).unwrap_or_default();
        let exit = item.get("exitCode").and_then(Value::as_i64);
        let kept = self.tasks.outputs.remove(id);
        self.tasks.front.retain(|(_, f)| f != id);
        self.tasks.waited.retain(|f| f != id);
        if self.tasks.over.len() == OVER {
            self.tasks.over.pop_front();
        }
        self.tasks.over.push_back(id.to_owned());
        // A command something ended has no exit code of its own.
        let stopped = self.tasks.ending.remove(id) || exit == Some(-1);
        let all = item.get("aggregatedOutput").and_then(Value::as_str);
        let end = Ended {
            state: match exit {
                _ if stopped => "stopped",
                Some(0) => "done",
                _ => "failed",
            },
            exit: exit.filter(|_| !stopped),
            output: match all {
                Some(text) => Some(Raw {
                    text: text.to_owned(),
                    cut: false,
                }),
                None => kept.map(|(tail, _)| tail.raw().clone()),
            },
        };
        self.e().task_ended(&self.sid, self.run, id, &end);
        !stopped
    }

    /// Subagent `agent` began what `p` (`item/started`) says.
    pub(super) fn subagent_calls(&mut self, agent: &str, p: &Value) {
        let Some(entry) = work::entry_of(p) else {
            return;
        };
        let What::Tool { name, .. } = &entry.what else {
            return;
        };
        let call = p.pointer("/item/id").and_then(Value::as_str);
        self.e()
            .agent_calls(&self.sid, agent, call.unwrap_or_default(), name);
        let doing = self.tasks.doing.entry(agent.to_owned()).or_default();
        doing.retain(|e| e.id != entry.id);
        if doing.len() < OVER {
            doing.push(entry);
        }
    }

    /// Its item `call` is over.
    pub(super) fn subagent_called(&mut self, agent: &str, call: &str) {
        self.e().agent_called(&self.sid, agent, call);
        if let Some(doing) = self.tasks.doing.get_mut(agent) {
            doing.retain(|e| e.id.rsplit('/').next() != Some(call));
        }
    }

    /// Turn `turn` of subagent `agent` ended.
    pub(super) fn subagent_turn_over(&mut self, agent: &str, turn: &Value) {
        let state = match turn.get("status").and_then(Value::as_str) {
            Some("interrupted") => "stopped",
            Some("failed") => "failed",
            _ => "done",
        };
        if self.tasks.turns.len() >= OVER {
            let running = &self.running;
            self.tasks.turns.retain(|id, _| running.contains_key(id));
        }
        self.tasks.turns.insert(agent.to_owned(), state);
        for e in self.tasks.doing.remove(agent).into_iter().flatten() {
            let call = e.id.rsplit('/').next().unwrap_or_default();
            self.e().agent_called(&self.sid, agent, call);
        }
    }

    /// What `list`, just read, shows as running beside the turn: not what the turn waits for,
    /// nor what it only now started.
    pub(super) fn beside_the_turn(&self, list: &[Value]) -> Vec<Value> {
        let of = |t: &Value, k: &str| t.get(k).and_then(Value::as_str).map(str::to_owned);
        let whose = self.whose();
        let turn = self.turn.as_ref().and_then(|t| t.id.clone());
        let waits = |id: &str| {
            let mut front = self.tasks.front.iter();
            front.any(|(t, f)| f == id && turn.as_ref() == Some(t))
        };
        list.iter()
            .filter(|t| {
                let id = of(t, "id").unwrap_or_default();
                let known = of(t, "top").is_some()
                    || self.work.iter().any(|w| w.id == id)
                    || self.running.contains_key(&id);
                !self.tasks.over.contains(&id)
                    && !self.tasks.waited.contains(&id)
                    && (self.turn.is_none() || known && !waits(&id))
            })
            .map(|t| {
                let id = of(t, "id").unwrap_or_default();
                let mut t = t.clone();
                if let Some((_, Some(at))) = self.tasks.outputs.get(&id) {
                    t["started_at"] = json!(at);
                }
                match whose.owner(&of(&t, "top").unwrap_or(id)) {
                    WorkOwner::Ours => {}
                    WorkOwner::Mac => t["by"] = json!("mac"),
                    WorkOwner::Unsure => t["by"] = json!("unsure"),
                }
                t
            })
            .collect()
    }

    /// Keeps what `list`, which devices are shown, says of each subagent.
    pub(super) fn note_agents(&mut self, list: &[Value]) {
        let s = |v: &Value| v.as_str().map(str::to_owned);
        let agents = list.iter().filter(|t| t.get("top").is_some());
        self.tasks.agents = agents
            .filter_map(|t| {
                let items = t.get("items").and_then(Value::as_array);
                let shown = work::Shown {
                    turn: t.get("turn").and_then(s),
                    items: items.into_iter().flatten().filter_map(s).collect(),
                };
                Some((t.get("id").and_then(s)?, shown))
            })
            .collect();
    }

    /// The engine is told that the subagents in what ran (`self.running`) and not in `list`
    /// have ended, and what each did is read.
    pub(super) fn subagents_over(&mut self, list: &[Value]) {
        let listed = |id: &str| list.iter().any(|t| t.get("id") == Some(&json!(id)));
        let over: Vec<String> = self
            .running
            .iter()
            .filter(|(id, command)| command.is_none() && !listed(id))
            .map(|(id, _)| id.clone())
            .collect();
        for id in over {
            let end = Ended {
                state: self.tasks.turns.get(&id).copied().unwrap_or("done"),
                ..Ended::default()
            };
            self.e().task_ended(&self.sid, self.run, &id, &end);
            let (tx, engine, sid) = (self.ev_tx.clone(), self.engine.clone(), self.sid.clone());
            let redactor = self.e().redactor().clone();
            tokio::spawn(async move {
                if let Some(raw) = work::said(&work::Rpc::Driver(tx), &id, &redactor).await {
                    let output = crate::tasks::show(&redactor, &raw);
                    super::lock(&engine).task_wrote(&sid, &id, output);
                }
            });
        }
    }

    /// `self.running` was read again: the stops of what no longer runs are answered, and what
    /// is kept of commands that are gone goes.
    pub(super) fn tasks_settled(&mut self) {
        for (ids, answer) in std::mem::take(&mut self.tasks.stops) {
            // A subagent that does other work by now has ended what was stopped.
            let runs = |(id, turn): &(String, Option<String>)| {
                self.running.contains_key(id)
                    && self.tasks.agents.get(id).is_none_or(|a| a.turn == *turn)
            };
            if !ids.iter().any(runs) {
                let _ = answer.send(());
            } else if !answer.is_closed() {
                self.tasks.stops.push((ids, answer));
            }
        }
        if self.turn.is_none() {
            let running = &self.running;
            self.tasks.outputs.retain(|id, _| running.contains_key(id));
            self.tasks.ending.retain(|id| running.contains_key(id));
        }
    }

    pub(super) fn task_ask(&mut self, ask: TaskAsk) {
        if !self.open || self.leaving() {
            // Dropped unanswered.
            return;
        }
        let rpc = work::Rpc::Driver(self.ev_tx.clone());
        match ask {
            TaskAsk::Output { id, answer } => {
                if let Some((tail, _)) = self.tasks.outputs.get(&id) {
                    let _ = answer.send(tail.raw().clone());
                    return;
                }
                match self.running.get(&id) {
                    // It wrote nothing since the daemon follows it.
                    Some(Some(_)) => {
                        let _ = answer.send(Tail::from_middle().raw().clone());
                    }
                    Some(None) => {
                        let redactor = self.e().redactor().clone();
                        tokio::spawn(async move {
                            if let Some(raw) = work::said(&rpc, &id, &redactor).await {
                                let _ = answer.send(raw);
                            }
                        });
                    }
                    None => {}
                }
            }
            TaskAsk::Log {
                id,
                page,
                runs,
                answer,
            } => {
                let redactor = self.e().redactor().clone();
                let doing = self.tasks.doing.get(&id).cloned().unwrap_or_default();
                tokio::spawn(async move {
                    if let Some(log) = work::log(&rpc, &id, doing, &page, runs, &redactor).await {
                        let _ = answer.send(log);
                    }
                });
            }
            TaskAsk::Stop { ids, mac, answer } => {
                self.tasks.ending.extend(ids.iter().cloned());
                let (tx, thread, sid) = (self.ev_tx.clone(), self.thread.clone(), self.sid.clone());
                // Unless the user means the Mac's too: only while it is the session's.
                let known =
                    || work::Known::new(self.engine.clone(), Some(tx.clone()), self.whose());
                let mut known = (!mac).then(known);
                let shown = self.tasks.agents.clone();
                tokio::spawn(async move {
                    let stop: Stop = ids
                        .iter()
                        .map(|id| (id.clone(), shown.get(id).and_then(|a| a.turn.clone())))
                        .collect();
                    let r = work::stop_tasks(&rpc, &thread, &ids, shown, known.as_mut()).await;
                    if let Err(why) = &r {
                        tracing::debug!(sid, %why, "a stopped background task may still run");
                    }
                    // Else dropped unanswered.
                    let answer = r.is_ok().then_some(answer);
                    let _ = tx.send(Event::TasksStopped(stop, answer));
                });
            }
            // Codex has none.
            TaskAsk::CancelWakeups => {}
        }
    }

    /// The stop of background tasks `ids` is over: with `answer`, nothing of them, or under them,
    /// was left, and it is answered once the list says so too. Else what ends later does by
    /// itself.
    pub(super) fn tasks_stopped(&mut self, stop: Stop, answer: Option<oneshot::Sender<()>>) {
        match answer {
            Some(answer) => self.tasks.stops.push((stop, answer)),
            None => {
                let its = |id: &String| stop.iter().any(|(i, _)| i == id);
                self.tasks.ending.retain(|id| !its(id));
            }
        }
        self.ask_work(false);
    }

    /// `items`, which the stopped turn waited for, are ended on purpose, and aren't shown as
    /// what runs on.
    pub(super) fn ending(&mut self, items: &[String]) {
        self.tasks.ending.extend(items.iter().cloned());
        self.tasks.waited = items.to_vec();
    }

    /// They couldn't be, or the turn wasn't stopped: they are.
    pub(super) fn not_ended(&mut self) {
        self.tasks.waited.clear();
    }
}
