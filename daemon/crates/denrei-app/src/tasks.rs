//! Background Tasks (docs/spec/07-ios-app.md#background-tasks): what runs in a session beside its
//! turn, what is scheduled in it and what ended last, with what a subagent was told, did and said.
//! The Mac is asked only while the sheet is open. Until it has answered, and on a Mac too old to,
//! there is what the session's summary names.

use std::collections::{BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::event::{Raw, Summary, raw};
use crate::json::{self, Object, Read as _};
use crate::layout::Entry;
use crate::may::Section;
use crate::rows::{Kind as RowKind, Row, Tool, ToolEnd};
use crate::text::{Hole, Text, say, tr};

/// The most that is kept of a subagent's log: the latest.
const MOST: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Command,
    Subagent,
    Schedule,
    /// One this version doesn't know.
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    Running,
    Scheduled,
    Done,
    Failed,
    Stopped,
    /// How it ended isn't known; or a state this version doesn't know.
    Ended,
}

impl State {
    fn of(state: Option<&str>) -> Self {
        match state {
            Some("running") => Self::Running,
            Some("scheduled") => Self::Scheduled,
            Some("done") => Self::Done,
            Some("failed") => Self::Failed,
            Some("stopped") => Self::Stopped,
            _ => Self::Ended,
        }
    }
}

/// Who started it, when it isn't the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Starter {
    Mac,
    /// It may have been the Mac.
    Unsure,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Cancel {
    /// With every other schedule that says so.
    Together,
    /// The agent is asked to, in a turn.
    Ask,
}

/// A command or subagent the agent runs beside its turn, one that did, or a prompt it scheduled.
/// The app says the times, and how long it runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Task {
    id: String,
    kind: Kind,
    state: State,
    /// Its title, or what it is.
    name: Text,
    /// What it is, in a word or two.
    what: Text,
    /// How it goes, or how it ended.
    goes: Text,
    #[serde(skip_serializing_if = "Option::is_none")]
    started_by: Option<Text>,
    /// A subagent that runs: how many tools it has called, and the one that runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    work: Option<Text>,
    /// The command line, when it is more than the title says.
    #[serde(skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    started_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ended_at: Option<i64>,
    /// A schedule: when it comes next, and whether it comes again and again.
    #[serde(skip_serializing_if = "Option::is_none")]
    next_at: Option<i64>,
    recurring: bool,
    can_stop: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    by: Option<Starter>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cancel: Option<Cancel>,
    /// The other schedules that go with it when it is cancelled.
    together: usize,
    /// Stop All ends it: it runs, and the Mac didn't start it.
    stop_all: bool,
    /// What stopping or cancelling it does besides.
    #[serde(skip_serializing_if = "Option::is_none")]
    effect: Option<Text>,
    /// It is asked about before that.
    asks: bool,
    /// ...with these words.
    #[serde(skip_serializing_if = "Option::is_none")]
    question: Option<Text>,
}

impl Task {
    fn new(id: &str, kind: Kind, state: State, title: &str, agent_type: Option<&str>) -> Self {
        let what = match (kind, agent_type) {
            (Kind::Command, _) => tr("Command"),
            (Kind::Subagent, Some(of)) => say("Subagent (%@)", [of.into()]),
            (Kind::Subagent, None) => tr("Subagent"),
            (Kind::Schedule, _) => tr("Scheduled"),
            (Kind::Other, _) => tr("Background task"),
        };
        let name = if title.is_empty() {
            what.clone()
        } else {
            title.into()
        };
        let goes = tr(match state {
            State::Running => "Running",
            State::Scheduled => "Scheduled",
            State::Done => "Done",
            State::Failed => "Failed",
            State::Stopped => "Stopped",
            State::Ended => "Ended",
        });
        Self {
            id: id.to_owned(),
            kind,
            state,
            name,
            what,
            goes,
            started_by: None,
            work: None,
            command: None,
            agent_type: agent_type.map(str::to_owned),
            started_at: None,
            ended_at: None,
            next_at: None,
            recurring: false,
            can_stop: false,
            by: None,
            cancel: None,
            together: 0,
            stop_all: false,
            effect: None,
            asks: false,
            question: None,
        }
    }

    /// An entry of the Mac's list. None for one that can't be read.
    fn of(o: &Object) -> Option<Self> {
        let kind = match o.str("kind")? {
            "shell" => Kind::Command,
            "subagent" => Kind::Subagent,
            "schedule" => Kind::Schedule,
            _ => Kind::Other,
        };
        let state = State::of(Some(o.str("state")?));
        let title = o.str("title").unwrap_or_default();
        let mut task = Self::new(o.str("id")?, kind, state, title, o.str("agent_type"));
        if let (State::Failed, Some(code)) = (state, o.long("exit")) {
            task.goes = say("Failed (exit code %lld)", [Hole::Number(code)]);
        }
        if let (State::Running, Some(calls @ 1..)) = (state, o.long("calls")) {
            let mut work = vec![say("%lld tools", [Hole::Number(calls)])];
            work.extend(o.str("tool").map(|tool| say("Running %@", [tool.into()])));
            task.work = Some(Text::Joined(work));
        }
        (task.by, task.started_by) = match o.str("by") {
            None => (None, None),
            Some("mac") => (Some(Starter::Mac), Some(tr("Started at the Mac"))),
            Some(_) => {
                let text = tr("May have been started at the Mac");
                (Some(Starter::Unsure), Some(text))
            }
        };
        task.command = o.string("command");
        task.started_at = o.long("started_at");
        task.ended_at = o.long("ended_at");
        task.next_at = o.long("next_at");
        task.recurring = o.on("recurring");
        task.can_stop = o.on("can_stop");
        task.stop_all = state == State::Running && task.can_stop && task.by.is_none();
        task.cancel = match o.str("cancel") {
            Some("together") => Some(Cancel::Together),
            Some("ask") => Some(Cancel::Ask),
            _ => None,
        };
        Some(task)
    }

    /// `together`: the schedules that are cancelled together.
    fn ends(&mut self, together: &HashSet<String>, claude: bool) {
        if self.cancel == Some(Cancel::Together) {
            self.together = together.iter().filter(|id| **id != self.id).count();
        }
        let others = Hole::Number(self.together.try_into().unwrap_or(i64::MAX));
        self.effect = match self.cancel {
            Some(Cancel::Together) => (self.together > 0).then(|| {
                let key = "Claude Code cancels the ones it set itself all together: this one and %lld more.";
                say(key, [others])
            }),
            Some(Cancel::Ask) => Some(tr(
                "Claude is asked to cancel it, as an instruction in the session.",
            )),
            None if !self.can_stop => None,
            None if self.by.is_some() => Some(tr("Stopping it here stops it at the Mac too.")),
            // A subagent's or command's end goes to Claude, which may go on with it.
            None => claude.then(|| tr("Claude is told, and may answer.")),
        };
        self.asks = self.by.is_some() || self.together > 0;
        self.question = match (self.cancel, self.by) {
            (Some(_), _) => {
                let all = self.together.saturating_add(1);
                let all = Hole::Number(all.try_into().unwrap_or(i64::MAX));
                Some(say("Cancel %lld schedules?", [all]))
            }
            (None, Some(Starter::Mac)) => Some(tr("Stop what was started at the Mac?")),
            (None, Some(Starter::Unsure)) => {
                Some(tr("Stop what may have been started at the Mac?"))
            }
            (None, None) => None,
        };
    }
}

/// The Mac's list, in its order.
fn listed(data: &Object, claude: bool) -> Vec<Task> {
    let mut tasks: Vec<_> = data.objects("tasks").filter_map(Task::of).collect();
    let together = tasks
        .iter()
        .filter(|t| t.state == State::Scheduled && t.cancel == Some(Cancel::Together))
        .map(|t| t.id.clone())
        .collect();
    for task in &mut tasks {
        task.ends(&together, claude);
    }
    tasks
}

/// What a session's summary names: its background tasks and schedules, and the subagents its
/// running turn waits for.
pub(crate) fn named(summary: &Summary) -> Vec<Task> {
    if Section::of(summary) == Section::Ended {
        return Vec::new();
    }
    let background: Vec<_> = summary.in_background().collect();
    let mut tasks: Vec<_> = background
        .iter()
        .map(|(id, o)| {
            let (kind, state) = match o.str("kind") {
                Some("schedule") => (Kind::Schedule, State::Scheduled),
                Some("subagent") => (Kind::Subagent, State::Running),
                _ => (Kind::Command, State::Running),
            };
            let title = o.str("description").unwrap_or_default();
            Task::new(id, kind, state, title, o.str("agent_type"))
        })
        .collect();
    let subagents = summary.subagents();
    tasks.extend(
        subagents
            .filter(|(id, _)| background.iter().all(|(known, _)| known != id))
            .map(|(id, o)| Task::new(id, Kind::Subagent, State::Running, "", o.str("agent_type"))),
    );
    tasks
}

/// What the sheet shows beside the logs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
struct Sheet {
    /// As the Mac last listed them; none until it has.
    listed: Option<Vec<Task>>,
    /// The Mac only names what runs: it shows no output, and stops nothing by itself.
    unsupported: bool,
    /// Being stopped, or cancelled, until the Mac says how that went.
    ending: BTreeSet<String>,
    /// The Mac is too old to send logs: a subagent's page shows its output, as a command's does.
    logs_unsupported: bool,
}

/// Which part of a log is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Part {
    /// What came since.
    New,
    /// All of the latest page, whatever there is.
    Latest,
    /// What comes before what there is.
    Earlier,
}

/// What the Mac is asked for of a log: what comes after an item (or the latest), or right before
/// one. The app gives it back with the answer.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Asked {
    task: String,
    n: u64,
    earlier: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    after: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    before: Option<String>,
}

/// The end of what a task wrote: plain text, masked by the Mac.
#[derive(Debug, Serialize)]
pub(crate) struct Output {
    text: String,
    /// There was more before it.
    truncated: bool,
    /// It isn't text.
    binary: bool,
    /// The task's state as it was read.
    state: State,
}

/// What came of asking for an output or a log.
#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Read {
    Output(Output),
    /// The log was taken in; the subagent's state as it was read.
    Logged(State),
    /// The Mac has none.
    None,
    /// Not now: asked again.
    Failed,
}

/// What of a log is another: other rows in place of `gone` of them from `at` on, and how all of
/// them are laid out. What the subagent was told is a user's row.
#[derive(Debug, Serialize)]
pub(crate) struct LogChange {
    at: usize,
    gone: usize,
    then: Vec<Row>,
    layout: Vec<Entry>,
    /// There is more before the first item, and room for it.
    earlier: bool,
}

/// What is done in the sheet, or came of what the Mac was asked.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TasksDo {
    Closed {},
    Listed {
        #[serde(default)]
        data: Object,
    },
    NotListed {
        code: Option<String>,
    },
    Output {
        #[serde(default)]
        data: Object,
    },
    NoOutput {
        code: Option<String>,
    },
    AskLog {
        task: String,
        part: Part,
    },
    Log {
        asked: Asked,
        /// The answer's JSON as a text: a number in a tool's input keeps its digits.
        #[serde(default)]
        data: String,
    },
    NoLog {
        code: Option<String>,
    },
    /// A subagent's page is closed.
    LogClosed {
        task: String,
    },
    Ending {
        ids: Vec<String>,
    },
    Ended {
        ids: Vec<String>,
    },
}

/// The answer: what the sheet shows, when that is another now, and what was asked for.
#[derive(Debug, Default, Serialize)]
pub(crate) struct Said {
    #[serde(skip_serializing_if = "Option::is_none")]
    sheet: Option<Sheet>,
    #[serde(skip_serializing_if = "Option::is_none")]
    asked: Option<Asked>,
    #[serde(skip_serializing_if = "Option::is_none")]
    read: Option<Read>,
    #[serde(skip_serializing_if = "Option::is_none")]
    log: Option<LogChange>,
}

/// The sheet of one session, while it is open.
#[derive(Default)]
pub(crate) struct Tasks {
    /// How many were opened: what is said of one that is closed changes nothing.
    opened: u64,
    open: Option<Open>,
}

#[derive(Default)]
struct Open {
    sheet: Sheet,
    logs: HashMap<String, Log>,
    /// Reads of the logs so far, and the last of each log's latest taken in: one that comes after
    /// a later one is past.
    asks: u64,
    taken: HashMap<String, u64>,
}

impl Tasks {
    /// Its number, by which the app says what is done in it.
    pub fn open(&mut self) -> u64 {
        self.opened += 1;
        self.open = Some(Open::default());
        self.opened
    }

    /// `claude`: whose session it is.
    pub fn does(&mut self, n: u64, what: TasksDo, claude: bool) -> Said {
        if n != self.opened {
            return Said::default();
        }
        if let TasksDo::Closed {} = what {
            self.open = None;
        }
        let Some(open) = &mut self.open else {
            return Said::default();
        };
        let was = open.sheet.clone();
        let mut said = open.does(what, claude);
        said.sheet = (open.sheet != was).then(|| open.sheet.clone());
        said
    }
}

impl Open {
    fn does(&mut self, what: TasksDo, claude: bool) -> Said {
        let mut said = Said::default();
        match what {
            TasksDo::Closed {} => {}
            TasksDo::Listed { data } => {
                self.sheet.listed = Some(listed(&data, claude));
                self.sheet.unsupported = false;
            }
            TasksDo::NotListed { code } => {
                // Otherwise what is shown stays; the connection says what is wrong with it.
                if code.as_deref() == Some("unsupported") {
                    self.sheet.listed = None;
                    self.sheet.unsupported = true;
                }
            }
            TasksDo::Output { data } => {
                said.read = Some(match data.string("text") {
                    Some(text) => Read::Output(Output {
                        text,
                        truncated: data.on("truncated"),
                        binary: data.on("binary"),
                        state: State::of(data.str("state")),
                    }),
                    None => Read::Failed,
                });
            }
            TasksDo::NoOutput { code } => {
                said.read = Some(match code.as_deref() {
                    Some("no_output" | "not_found") => Read::None,
                    _ => Read::Failed,
                });
            }
            TasksDo::AskLog { task, part } => said.asked = Some(self.ask(task, part)),
            TasksDo::Log { asked, data } => {
                said.read = Some(Read::Failed);
                let past = !asked.earlier && self.taken.get(&asked.task) >= Some(&asked.n);
                if let Some(page) = Page::of(&data).filter(|_| !past) {
                    if !asked.earlier {
                        self.taken.insert(asked.task.clone(), asked.n);
                    }
                    said.read = Some(Read::Logged(page.state));
                    let log = self.logs.entry(asked.task.clone()).or_default();
                    said.log = Some(log.take(page, &asked));
                }
            }
            TasksDo::NoLog { code } => {
                let code = code.as_deref();
                self.sheet.logs_unsupported |= code == Some("unsupported");
                said.read = Some(match code {
                    Some("unsupported" | "unavailable" | "not_found") => Read::None,
                    _ => Read::Failed,
                });
            }
            TasksDo::LogClosed { task } => {
                self.logs.remove(&task);
            }
            TasksDo::Ending { ids } => self.sheet.ending.extend(ids),
            TasksDo::Ended { ids } => self.sheet.ending.retain(|id| !ids.contains(id)),
        }
        said
    }

    fn ask(&mut self, task: String, part: Part) -> Asked {
        self.asks += 1;
        let log = self.logs.get(&task);
        let first = || Some(log?.items.first()?.id.clone());
        Asked {
            n: self.asks,
            earlier: part == Part::Earlier,
            after: log.filter(|_| part == Part::New).and_then(Log::last_done),
            before: (part == Part::Earlier).then(first).flatten(),
            task,
        }
    }
}

/// What a subagent was told, did and said, as far as this device has it, page by page.
#[derive(Default)]
struct Log {
    items: Vec<Item>,
    /// There is more before the first item, as the Mac says.
    more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Item {
    id: String,
    at: i64,
    content: Content,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Content {
    Told(String),
    Said(String),
    Tool(Box<Call>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Call {
    name: String,
    summary: String,
    input: Option<Raw>,
    diff: Option<String>,
    diff_detail: Option<Object>,
    ok: Option<bool>,
    excerpt: Option<String>,
    /// It still runs.
    open: bool,
}

/// The Mac's answer.
struct Page {
    items: Vec<Item>,
    earlier: bool,
    /// What was asked for has more than fits: what there is is replaced.
    gap: bool,
    state: State,
}

/// The fields of `json` that can be read, but for `apart`, which is given as it is written there.
fn read<'a>(json: &'a str, apart: &str) -> (Object, Option<&'a str>) {
    let (mut o, mut sent) = (Object::new(), None);
    for (key, value) in json::fields(json) {
        if key == apart {
            sent = Some(value);
        } else if let Ok(value) = serde_json::from_str::<Value>(value) {
            o.insert(key, value);
        }
    }
    (o, sent)
}

impl Page {
    /// None without a list of items. One of a kind this version doesn't know is left out.
    fn of(data: &str) -> Option<Self> {
        let (o, items) = read(data, "items");
        let items = items.filter(|items| items.starts_with('['))?;
        Some(Self {
            items: json::elements(items)
                .into_iter()
                .filter_map(Item::of)
                .collect(),
            earlier: o.on("earlier"),
            gap: o.on("gap"),
            state: State::of(o.str("state")),
        })
    }
}

impl Item {
    fn of(json: &str) -> Option<Self> {
        let (o, input) = read(json, "input");
        let content = match o.str("kind")? {
            "prompt" => Content::Told(o.text("text")),
            "text" => Content::Said(o.text("text")),
            "tool" => Content::Tool(Box::new(Call {
                name: o.text("name"),
                summary: o.text("summary"),
                input: raw(input),
                diff: o.string("diff"),
                diff_detail: o.obj("diff_detail").cloned(),
                ok: o.get("ok").and_then(Value::as_bool),
                excerpt: o.string("excerpt"),
                open: o.on("open"),
            })),
            _ => return None,
        };
        Some(Self {
            id: o.string("id")?,
            at: o.long("at").unwrap_or(0),
            content,
        })
    }

    fn open(&self) -> bool {
        matches!(&self.content, Content::Tool(call) if call.open)
    }

    /// `last`: nothing comes after it. The last thing it said is its final reply.
    fn row(&self, last: bool) -> Row {
        let kind = match &self.content {
            Content::Told(text) => RowKind::User {
                text: text.clone(),
                device: false,
                mac: true,
                attachments: Vec::new(),
            },
            Content::Said(text) => RowKind::Assistant {
                markdown: text.clone(),
                last,
                files: None,
            },
            Content::Tool(call) => RowKind::Tool(Box::new(Tool {
                id: Some(self.id.clone()),
                name: Text::Plain(call.name.clone()),
                summary: call.summary.clone(),
                input: call.input.clone(),
                diff: call.diff.clone(),
                diff_detail: call.diff_detail.clone(),
                end: ToolEnd {
                    ok: call.ok,
                    untold: call.ok.is_none() && !call.open,
                    excerpt: call.excerpt.clone(),
                    ..ToolEnd::default()
                },
            })),
        };
        Row::new(self.id.clone(), self.at, kind)
    }
}

impl Log {
    /// The item to go on after: the last before the first that may still change.
    fn last_done(&self) -> Option<String> {
        let done = self.items.iter().take_while(|item| !item.open());
        done.last().map(|item| item.id.clone())
    }

    /// Takes in the answer to `asked`.
    fn take(&mut self, page: Page, asked: &Asked) -> LogChange {
        let place = |id: &str| self.items.iter().position(|item| item.id == id);
        let first = page.items.first();
        let (known, more) = match (&asked.before, &asked.after) {
            // Asked for before the items were replaced: past.
            (Some(before), _) if place(before) != Some(0) => return self.shown(None),
            (Some(_), _) => {
                let items = page.items.into_iter().chain(self.items.iter().cloned());
                return self.shown(Some((items.collect(), page.earlier)));
            }
            (None, Some(after)) if !page.gap => match place(after) {
                None => return self.shown(None),
                Some(last) => (last + 1, self.more),
            },
            // Earlier pages stay where the latest one goes on from them.
            _ => match first.filter(|_| !page.gap).and_then(|item| place(&item.id)) {
                Some(same) => (same, self.more),
                None => (0, page.earlier),
            },
        };
        // One that comes in another place by now is there once.
        let new: HashSet<_> = page.items.iter().map(|item| &*item.id).collect();
        let known = self.items[..known].iter();
        let mut items: Vec<_> = known
            .filter(|item| !new.contains(&*item.id))
            .cloned()
            .collect();
        items.extend(page.items);
        self.shown(Some((items, more)))
    }

    /// Goes on with these items, if any: what is shown is another by that.
    fn shown(&mut self, now: Option<(Vec<Item>, bool)>) -> LogChange {
        let was = match now {
            Some((mut items, more)) => {
                items.drain(..items.len().saturating_sub(MOST));
                self.more = more;
                std::mem::replace(&mut self.items, items)
            }
            None => self.items.clone(),
        };
        let (from, to) = (was.len(), self.items.len());
        let same = was
            .iter()
            .zip(&self.items)
            .enumerate()
            .take_while(|(i, (was, now))| {
                // What was the last thing it said may be followed by another now.
                was == now
                    && (!matches!(now.content, Content::Said(_))
                        || (i + 1 == from) == (i + 1 == to))
            })
            .count();
        let after = was[same..]
            .iter()
            .rev()
            .zip(self.items[same..].iter().rev())
            .take_while(|(was, now)| was == now)
            .count();
        LogChange {
            at: same,
            gone: from - same - after,
            then: (same..to - after)
                .map(|i| self.items[i].row(i + 1 == to))
                .collect(),
            layout: self.layout(),
            earlier: self.more && to < MOST,
        }
    }

    /// Tool calls next to each other share one box. Nothing folds.
    fn layout(&self) -> Vec<Entry> {
        let mut out = Vec::new();
        for item in &self.items {
            match (&item.content, out.last_mut()) {
                (Content::Tool(_), Some(Entry::Tools(tools))) => *tools += 1,
                (Content::Tool(_), _) => out.push(Entry::Tools(1)),
                _ => out.push(Entry::Row),
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn object(o: Value) -> Object {
        serde_json::from_value(o).unwrap()
    }

    fn summary(more: Value) -> Summary {
        let mut o = object(
            json!({"id": "claude:a", "agent": "claude", "status": "active", "rc": true,
            "background": [{"id": "b1", "kind": "shell", "description": "Serve"},
                {"id": "w1", "kind": "schedule", "description": "Go on"}, {"kind": "shell"}],
            "subagents": [{"id": "a1", "agent_type": "Explore"}, {"id": "b1"}]}),
        );
        o.extend(object(more));
        Summary::of(&o).unwrap()
    }

    fn list() -> TasksDo {
        TasksDo::Listed {
            data: object(json!({"tasks": [
                {"id": "b1", "kind": "shell", "state": "running", "title": "Serve", "can_stop": true},
                {"id": "m1", "kind": "shell", "state": "running", "title": "make", "can_stop": true, "by": "mac"},
                {"id": "u1", "kind": "shell", "state": "running", "title": "make", "can_stop": true, "by": "pc"},
                {"id": "a1", "kind": "subagent", "state": "running", "calls": 7, "tool": "Grep"},
                {"id": "w1", "kind": "schedule", "state": "scheduled", "title": "Go on", "cancel": "together"},
                {"id": "w2", "kind": "schedule", "state": "scheduled", "title": "Then", "cancel": "together"},
                {"id": "c1", "kind": "schedule", "state": "scheduled", "title": "Daily", "cancel": "ask"},
                {"id": "b0", "kind": "shell", "state": "failed", "title": "Test", "exit": 2},
                {"id": "x", "kind": "shell"},
            ]})),
        }
    }

    fn texts(texts: &[Option<Text>]) -> Vec<String> {
        let texts = texts.iter().map(|text| text.as_ref().map(Text::to_string));
        texts.map(Option::unwrap_or_default).collect()
    }

    #[test]
    fn what_the_summary_names() {
        let named_as: Vec<_> = named(&summary(json!({})))
            .iter()
            .map(|t| format!("{} {}: {}", t.id, t.name, t.goes))
            .collect();
        let whole = [
            "b1 Serve: Running",
            "w1 Go on: Scheduled",
            "a1 Subagent (Explore): Running",
        ];
        assert_eq!(named_as, whole);
        assert!(named(&summary(json!({"rc": false}))).is_empty());
    }

    #[test]
    fn what_the_mac_lists() {
        let mut tasks = Tasks::default();
        let n = tasks.open();
        let sheet = tasks.does(n, list(), true).sheet.unwrap();
        let of = sheet.listed.unwrap();
        assert_eq!(of.len(), 8);
        let all: Vec<_> = of.iter().filter(|t| t.stop_all).map(|t| &*t.id).collect();
        // Stop All leaves the Mac's, and the subagent the turn waits for.
        assert_eq!(all, ["b1"]);
        assert_eq!(
            of[3].work.clone().unwrap().to_string(),
            "7 tools · Running Grep"
        );
        assert_eq!(of[7].goes.to_string(), "Failed (exit code 2)");
        let together: Vec<_> = of.iter().map(|t| t.together).collect();
        assert_eq!(together, [0, 0, 0, 0, 1, 1, 0, 0]);
        let effects: Vec<_> = of.iter().map(|t| t.effect.clone()).collect();
        assert_eq!(
            texts(&effects),
            [
                "Claude is told, and may answer.",
                "Stopping it here stops it at the Mac too.",
                "Stopping it here stops it at the Mac too.",
                "",
                "Claude Code cancels the ones it set itself all together: this one and 1 more.",
                "Claude Code cancels the ones it set itself all together: this one and 1 more.",
                "Claude is asked to cancel it, as an instruction in the session.",
                "",
            ]
        );
        let asked = of.iter().map(|t| t.question.clone().filter(|_| t.asks));
        let questions: Vec<_> = asked.collect();
        assert_eq!(
            texts(&questions),
            [
                "",
                "Stop what was started at the Mac?",
                "Stop what may have been started at the Mac?",
                "",
                "Cancel 2 schedules?",
                "Cancel 2 schedules?",
                "",
                "",
            ]
        );
        // The same again is nothing new, and what couldn't be asked leaves what there is.
        assert!(tasks.does(n, list(), true).sheet.is_none());
        let failed = |code: Option<&str>| TasksDo::NotListed {
            code: code.map(str::to_owned),
        };
        assert!(tasks.does(n, failed(None), true).sheet.is_none());
        let sheet = tasks.does(n, failed(Some("unsupported")), true).sheet;
        assert!(sheet.is_some_and(|sheet| sheet.unsupported && sheet.listed.is_none()));
        // A Codex session's says nothing to Claude.
        let sheet = tasks.does(n, list(), false).sheet.unwrap();
        assert!(sheet.listed.unwrap()[0].effect.is_none());
    }

    #[test]
    fn a_closed_sheet_changes_nothing() {
        let mut tasks = Tasks::default();
        let first = tasks.open();
        let ending = |ids: &[&str]| TasksDo::Ending {
            ids: ids.iter().map(|id| (*id).to_owned()).collect(),
        };
        let sheet = tasks
            .does(first, ending(&["b1", "b2"]), true)
            .sheet
            .unwrap();
        assert_eq!(sheet.ending.len(), 2);
        let ended = TasksDo::Ended {
            ids: vec!["b1".to_owned()],
        };
        let sheet = tasks.does(first, ended, true).sheet.unwrap();
        assert!(sheet.ending.iter().eq(["b2"]));
        tasks.does(first, TasksDo::Closed {}, true);
        assert!(tasks.does(first, list(), true).sheet.is_none());
        let second = tasks.open();
        assert!(tasks.does(first, list(), true).sheet.is_none());
        let sheet = tasks.does(second, ending(&["b3"]), true).sheet.unwrap();
        assert!(sheet.ending.iter().eq(["b3"]) && sheet.listed.is_none());
    }

    /// The log of subagent `a`, as an app has it: the ids of its rows.
    #[derive(Default)]
    struct App {
        tasks: Tasks,
        n: u64,
        rows: Vec<Value>,
        layout: Value,
        earlier: bool,
    }

    impl App {
        fn new() -> Self {
            let mut tasks = Tasks::default();
            let n = tasks.open();
            Self {
                tasks,
                n,
                ..Self::default()
            }
        }

        fn ask(&mut self, part: Part) -> Asked {
            let task = "a".to_owned();
            let said = self
                .tasks
                .does(self.n, TasksDo::AskLog { task, part }, true);
            said.asked.unwrap()
        }

        /// How many rows came with it, or nothing when it was past.
        fn answered(&mut self, asked: Asked, data: &str) -> Option<usize> {
            let data = data.to_owned();
            let said = self.tasks.does(self.n, TasksDo::Log { asked, data }, true);
            let Some(log) = said.log else {
                assert!(matches!(said.read, Some(Read::Failed)));
                return None;
            };
            let then: Vec<_> = log.then.iter().map(|row| json!(row)).collect();
            let came = then.len();
            self.rows.splice(log.at..log.at + log.gone, then);
            (self.layout, self.earlier) = (json!(log.layout), log.earlier);
            Some(came)
        }

        fn read(&mut self, part: Part, data: &str) -> Option<usize> {
            let asked = self.ask(part);
            self.answered(asked, data)
        }

        fn ids(&self) -> Vec<&str> {
            self.rows
                .iter()
                .map(|r| r["id"].as_str().unwrap())
                .collect()
        }
    }

    #[test]
    fn a_log_is_read_on() {
        let mut app = App::new();
        let call = r#""id":"2","kind":"tool","name":"Grep","summary":"Grep x","input":{"n":1.50,"big":18446744073709551617}"#;
        let page = format!(
            r#"{{"state":"running","earlier":true,"items":[{{"id":"1","kind":"text","text":"Looking."}},{{{call},"open":true}}]}}"#
        );
        assert_eq!(app.read(Part::New, &page), Some(2));
        assert!(app.earlier);
        let tool = &app.rows[1]["tool"];
        assert_eq!(tool["input"], r#"{"n":1.50,"big":18446744073709551617}"#);
        assert_eq!(
            (&tool["ok"], &tool["untold"]),
            (&json!(null), &json!(false))
        );

        // It goes on after what can't change any more.
        let asked = app.ask(Part::New);
        assert_eq!(asked.after.as_deref(), Some("1"));
        let page = format!(
            r#"{{"state":"done","items":[{{{call}}},{{"id":"3","kind":"tool","name":"Read","ok":true}},{{"id":"4","kind":"text","text":"Found."}}]}}"#
        );
        assert_eq!(app.answered(asked, &page), Some(3));
        assert_eq!(app.ids(), ["1", "2", "3", "4"]);
        // Over without a word on how it went: it isn't shown as running.
        assert_eq!(app.rows[1]["tool"]["untold"], true);
        assert_eq!(app.layout, json!(["row", {"tools": 2}, "row"]));
        assert_eq!(app.rows[0]["assistant"]["final"], false);
        assert_eq!(app.rows[3]["assistant"]["final"], true);

        let asked = app.ask(Part::Earlier);
        assert_eq!(asked.before.as_deref(), Some("1"));
        let page = r#"{"state":"done","items":[{"id":"0","kind":"prompt","text":"Find x"},{"id":"01","kind":"later"}]}"#;
        assert_eq!(app.answered(asked, page), Some(1));
        assert_eq!(app.ids(), ["0", "1", "2", "3", "4"]);
        assert_eq!(app.rows[0]["user"]["text"], "Find x");
        assert!(!app.earlier);

        // The last text isn't the last any more, so its row is another too.
        let page = r#"{"items":[{"id":"5","kind":"text","text":"More."}]}"#;
        assert_eq!(app.read(Part::New, page), Some(2));
        assert_eq!(app.rows[4]["assistant"]["final"], false);
        // Nothing new.
        assert_eq!(app.read(Part::New, r#"{"items":[]}"#), Some(0));
    }

    #[test]
    fn a_page_out_of_turn_is_past() {
        let mut app = App::new();
        let said = |ids: &[&str], more: &str| {
            let items = ids.iter();
            let items = items.map(|id| format!(r#"{{"id":"{id}","kind":"text","text":"{id}"}}"#));
            format!(
                "{{\"items\":[{}]{more}}}",
                items.collect::<Vec<_>>().join(",")
            )
        };
        app.read(Part::New, &said(&["1", "2"], r#","earlier":true"#));
        let (early, late) = (app.ask(Part::New), app.ask(Part::New));
        let earlier = app.ask(Part::Earlier);
        assert!(app.answered(late, &said(&["3"], "")).is_some());
        assert_eq!(app.answered(early, &said(&[], "")), None);
        assert_eq!(app.ids(), ["1", "2", "3"]);

        // All of the latest page goes on from what there is of it, and what comes late has its place.
        app.read(Part::Latest, &said(&["2", "25", "3"], ""));
        assert_eq!(app.ids(), ["1", "2", "25", "3"]);
        assert!(app.earlier);
        // What was asked for has more than fits: another beginning, that what comes before the last
        // one doesn't belong to.
        app.read(Part::New, &said(&["8", "9"], r#","gap":true"#));
        assert_eq!(app.ids(), ["8", "9"]);
        assert!(!app.earlier);
        assert_eq!(app.answered(earlier, &said(&["0"], "")), Some(0));
        assert_eq!(app.ids(), ["8", "9"]);
        assert_eq!(app.read(Part::New, "null"), None);
        assert_eq!(app.read(Part::New, r#"{"items":{}}"#), None);
    }

    #[test]
    fn a_log_keeps_the_latest() {
        let mut app = App::new();
        let items = |ids: std::ops::Range<usize>| {
            let items = ids.map(|id| format!(r#"{{"id":"{id}","kind":"tool","ok":true}}"#));
            let items = items.collect::<Vec<_>>().join(",");
            format!(r#"{{"earlier":true,"items":[{items}]}}"#)
        };
        app.read(Part::New, &items(500..1499));
        assert!(app.earlier);
        app.read(Part::New, &items(1499..1510));
        assert_eq!((app.rows.len(), app.ids()[0]), (MOST, "510"));
        assert!(!app.earlier);
        app.read(Part::Earlier, &items(400..510));
        assert_eq!((app.rows.len(), app.ids()[0]), (MOST, "510"));
        assert_eq!(app.layout, json!([{"tools": MOST}]));
    }

    #[test]
    fn what_the_mac_cannot_give() {
        let mut tasks = Tasks::default();
        let n = tasks.open();
        let mut no = |log: bool, code: Option<&str>| {
            let code = code.map(str::to_owned);
            let what = if log {
                TasksDo::NoLog { code }
            } else {
                TasksDo::NoOutput { code }
            };
            let said = tasks.does(n, what, true);
            (
                json!(said.read),
                said.sheet.is_some_and(|s| s.logs_unsupported),
            )
        };
        assert_eq!(no(false, Some("no_output")), (json!("none"), false));
        assert_eq!(no(false, None), (json!("failed"), false));
        assert_eq!(no(true, Some("unavailable")), (json!("none"), false));
        assert_eq!(no(true, Some("busy")), (json!("failed"), false));
        assert_eq!(no(true, Some("unsupported")), (json!("none"), true));
    }
}
