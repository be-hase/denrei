//! Claude Code's background tasks, as a device looks at them and ends them
//! (docs/spec/02-agent-adapters.md#background-tasks-on-a-device).

use std::collections::HashMap;

use denrei_proto::Text;
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::{Driver, initialize_request, lock};
use crate::tasks::{Ended, Raw, TaskAsk};

/// The most commands kept by their tasks' ids: those of tasks not heard to end go.
const MAX_COMMANDS: usize = 256;

/// What the driver keeps of the background tasks besides what runs.
#[derive(Default)]
pub(super) struct Tasks {
    /// The command line of each command, by its task's id.
    pub commands: HashMap<String, String>,
    /// `get_task_output` requests under way, by id: the task, and who asked. No one: the task
    /// ended, and what it wrote is kept.
    outputs: HashMap<String, (String, Option<oneshot::Sender<Raw>>)>,
    /// The tasks a device stopped, until none of them runs.
    stops: Vec<(Vec<String>, oneshot::Sender<()>)>,
    /// The wakeups are cancelled once no turn runs.
    cancel_due: bool,
    /// The `interrupt` that cancels them, then the `initialize` that lists what is left.
    listing: Option<String>,
}

impl Driver {
    pub(super) async fn task_ask(&mut self, ask: TaskAsk) {
        match ask {
            TaskAsk::Output { id, answer } => self.ask_output(id, Some(answer)).await,
            // All are the session's.
            TaskAsk::Stop { ids, answer, .. } => {
                for id in &ids {
                    // An unknown id is no error: that one ended is told by the list.
                    self.control(json!({"subtype": "stop_task", "task_id": id}), None)
                        .await;
                }
                self.tasks.stops.push((ids, answer));
                self.stops_settled();
            }
            // Read from its transcript.
            TaskAsk::Log { .. } => {}
            // Sent once no turn runs (`cancel_wakeups`).
            TaskAsk::CancelWakeups => self.tasks.cancel_due = true,
        }
    }

    /// Asks for what command `task` wrote.
    async fn ask_output(&mut self, task: String, answer: Option<oneshot::Sender<Raw>>) {
        let ask = json!({"subtype": "get_task_output", "task_id": task});
        let id = self.control(ask, None).await;
        // Those given up on may never be answered.
        self.tasks
            .outputs
            .retain(|_, (_, asked)| asked.as_ref().is_none_or(|a| !a.is_closed()));
        if self.tasks.outputs.len() >= MAX_COMMANDS {
            self.tasks.outputs.clear();
        }
        self.tasks.outputs.insert(id, (task, answer));
    }

    /// Answers the stops of tasks that no longer run.
    pub(super) fn stops_settled(&mut self) {
        let runs = |id: &String| {
            self.background
                .iter()
                .chain(&self.waiting)
                .any(|t| &t.id == id)
        };
        for (ids, answer) in std::mem::take(&mut self.tasks.stops) {
            if !ids.iter().any(runs) {
                let _ = answer.send(());
            } else if !answer.is_closed() {
                self.tasks.stops.push((ids, answer));
            }
        }
    }

    /// Whether the wakeups are to be cancelled, and no turn is known to run. (One of its own
    /// starts a command before it says so, `init`.)
    pub(super) fn wakeups_due(&self) -> bool {
        self.tasks.cancel_due && !self.turn && self.commands.is_empty() && !self.closing
    }

    /// Cancels the wakeups if that is due and no turn runs. Claude Code has no request for this
    /// alone: it goes with an interrupt, which would end a turn that begins just now. So all it
    /// wrote is read first, and what is left is a turn it begins before it reads this.
    pub(super) async fn cancel_wakeups(&mut self) {
        if self.wakeups_due() {
            self.tasks.cancel_due = false;
            let ask = json!({"subtype": "interrupt", "cancel_loop_wakeups": true});
            self.tasks.listing = Some(self.control(ask, None).await);
        }
    }

    /// Takes the answer to request `id`, if it is one made here.
    pub(super) async fn task_answered(&mut self, id: &str, r: &Value) -> bool {
        let answer = r.get("response").unwrap_or(&Value::Null);
        if self.tasks.listing.as_deref() == Some(id) {
            self.tasks.listing = None;
            if answer.get("work_in_flight").is_some() {
                self.note_schedules(Some(answer));
            } else {
                if r.get("subtype").and_then(Value::as_str) == Some("error") {
                    lock(&self.engine).owned_notice(
                        &self.sid,
                        "schedule.cancel_failed",
                        Text::schedule_not_cancelled(),
                    );
                }
                self.tasks.listing = Some(self.control(initialize_request(), None).await);
            }
            return true;
        }
        let Some((task, asked)) = self.tasks.outputs.remove(id) else {
            return false;
        };
        let Some(text) = answer.get("output").and_then(Value::as_str) else {
            // Refused: whoever asked is told by the answer that never comes.
            return true;
        };
        let raw = Raw {
            text: without_note(text).to_owned(),
            cut: answer.get("truncated").and_then(Value::as_bool) == Some(true),
        };
        match asked {
            Some(answer) => {
                let _ = answer.send(raw);
            }
            None => {
                let mut e = lock(&self.engine);
                let output = crate::tasks::show(e.redactor(), &raw);
                e.task_wrote(&self.sid, &task, output);
            }
        }
        true
    }

    /// A task started: a command's line is known from the call that started it.
    pub(super) fn note_command(&mut self, task: &str, tool_use: &str) {
        let Some(command) = self
            .tools
            .get(tool_use)
            .and_then(|(_, input)| input.get("command"))
            .and_then(Value::as_str)
        else {
            return;
        };
        if self.tasks.commands.len() >= MAX_COMMANDS {
            let runs = |id: &String| self.background.iter().any(|t| &t.id == id);
            self.tasks.commands.retain(|id, _| runs(id));
        }
        self.tasks
            .commands
            .insert(task.to_owned(), command.to_owned());
        if self.background.iter().any(|t| t.id == task) {
            // Listed before its start was told.
            self.show_background();
        }
    }

    /// Task `task` ended, as `msg` (`task_notification`) says: what it wrote is kept.
    pub(super) async fn note_ended(&mut self, task: &str, msg: &Value) {
        self.tasks.commands.remove(task);
        let Some(kind) = self
            .background
            .iter()
            .chain(&self.waiting)
            .find(|t| t.id == task)
            .map(|t| t.kind)
        else {
            return;
        };
        let s = |k: &str| msg.get(k).and_then(Value::as_str).unwrap_or("");
        let end = Ended {
            state: end_state(msg),
            exit: (kind == "shell").then(|| exit_code(s("summary"))).flatten(),
            output: None,
        };
        lock(&self.engine).task_ended(&self.sid, self.run, task, &end);
        if kind == "shell" {
            return self.ask_output(task.to_owned(), None).await;
        }
        let (engine, sid, task) = (self.engine.clone(), self.sid.clone(), task.to_owned());
        tokio::spawn(async move {
            let path = lock(&engine).agent_transcript(&sid, &task);
            if let Some(path) = path
                && let Some(output) = crate::tasks::agent_output(&engine, &path).await
            {
                lock(&engine).task_wrote(&sid, &task, output);
            }
        });
    }
}

/// How a task ended, by its `task_notification`.
pub(super) fn end_state(msg: &Value) -> &'static str {
    match msg.get("status").and_then(Value::as_str) {
        Some("completed") => "done",
        Some("failed") => "failed",
        _ => "stopped",
    }
}

/// `Background command "…" completed (exit code 0)`: Claude Code says it in words only.
pub(super) fn exit_code(summary: &str) -> Option<i64> {
    let (_, code) = summary.rsplit_once("exit code ")?;
    let end = code
        .find(|c: char| !c.is_ascii_digit() && c != '-')
        .unwrap_or(code.len());
    code[..end].parse().ok()
}

/// A command's output without the line Claude Code adds as it ends (`[exited with code 0]`,
/// `[killed]`), which its state says.
pub(super) fn without_note(text: &str) -> &str {
    let whole = text.trim_end();
    let Some(at) = whole.rfind("\n[").filter(|_| whole.ends_with(']')) else {
        return text;
    };
    let note = &whole[at + 2..whole.len() - 1];
    if note == "killed" || note.starts_with("exited with code ") {
        &text[..at]
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn how_a_command_ended_is_read_from_what_claude_code_says() {
        assert_eq!(
            exit_code("Background command \"a\" completed (exit code 0)"),
            Some(0)
        );
        assert_eq!(
            exit_code("Background command \"exit code 3\" failed with exit code 127"),
            Some(127)
        );
        assert_eq!(exit_code("Sleep for 300 seconds"), None);
        assert_eq!(without_note("a\n\n[exited with code 0]\n"), "a\n");
        assert_eq!(without_note("\n[killed]\n"), "");
        assert_eq!(without_note("a\n[ok]\n"), "a\n[ok]\n");
        assert_eq!(without_note("a\n"), "a\n");
    }
}
