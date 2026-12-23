//! What runs in the background of a session, and what did (`tasks.list`, `task.output`,
//! docs/spec/05-protocol.md#background-tasks).

use serde::{Deserialize, Serialize};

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
