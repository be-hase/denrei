//! What runs in the background of a session, and what did (`tasks.list`, `task.output`,
//! docs/spec/05-protocol.md#background-tasks).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The `data` of a `tasks.list` result.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TasksList {
    /// What runs, oldest first; what is scheduled; and what has ended, the latest first.
    pub tasks: Vec<TaskInfo>,
}

/// A command or subagent the agent runs beside its turn, or a prompt it scheduled. `kind`,
/// `state`, `by` and `cancel` are open sets: a device shows a value it doesn't know plainly.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TaskInfo {
    pub id: String,
    /// `shell`, `subagent` or `schedule`.
    pub kind: String,
    /// `running`, `scheduled`, `done`, `failed`, `stopped`, or `ended` when how it ended isn't
    /// known.
    pub state: String,
    /// What the agent said it does; a command without that, its command line; a schedule's
    /// prompt.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// The command line, when it is more than `title` says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// A subagent's type, such as `Explore`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
    /// When it started and ended (ms since the Unix epoch), as far as the daemon knows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<i64>,
    /// A command's exit code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<i64>,
    /// `mac` for one started at the Mac, `unsure` for one that may have been. Absent for the
    /// session's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// It runs, and `task.stop` ends it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_stop: bool,
    /// A schedule: when it comes next (ms since the Unix epoch), and whether it comes again
    /// and again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_at: Option<i64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recurring: bool,
    /// A schedule: what `schedule.cancel` does. `together` cancels every schedule that says so
    /// at once; `ask` has the agent cancel it, in a turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel: Option<String>,
    /// A subagent that runs: how many tools it has called, if the daemon saw it start, and the
    /// one it waits for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calls: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
}

/// The `data` of a `task.output` result: the end of what it wrote.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TaskOutput {
    /// Plain text, masked, with no escape sequences.
    pub text: String,
    /// There was more before it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    /// It isn't text: `text` is empty.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub binary: bool,
    /// The task's state, as in `tasks.list`.
    pub state: String,
}

/// The `data` of a `task.log` result: what a subagent was told, did and said, oldest first.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TaskLog {
    pub items: Vec<LogItem>,
    /// There is more before the first item.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub earlier: bool,
    /// Asked with `after`: these don't follow it. What the device has is replaced by them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub gap: bool,
    /// The task's state, as in `tasks.list`.
    pub state: String,
}

/// One thing a subagent was told, did or said. `kind` is an open set: a device leaves out one
/// it doesn't know.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct LogItem {
    /// Names it in the next `task.log`, and says nothing else.
    pub id: String,
    /// `prompt` (what it was told), `text` (what it said, Markdown) or `tool`.
    pub kind: String,
    /// ms since the Unix epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// A tool's, as in `tool.started` and `tool.finished`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_detail: Option<Value>,
    /// Absent while it runs, and when how it went isn't known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ok: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
    /// It still runs: the item is sent again as it changes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub open: bool,
}
