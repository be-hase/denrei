//! The rows of a session's timeline. What a row shows goes to the app once, as the row is made;
//! what is kept here is what the rules need of it.

use std::collections::{HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};

use serde::Serialize;
use serde_json::Value;

use crate::event::{PromptCommand, Raw};
use crate::json::Object;
use crate::layout::{Edit, Layout, Splice, Touched};
use crate::session::about;
use crate::text::{Text, composed, same};

/// The timeline keeps the latest rows; older ones are on the Mac.
const MOST: usize = 2000;

/// One row, as the app gets it.
#[derive(Debug, Serialize)]
pub(crate) struct Row {
    /// The event's sequence number, or a local id for rows made on this device.
    pub id: String,
    pub at: i64,
    #[serde(flatten)]
    pub kind: Kind,
    /// A device's instruction: its command, whose delivery the row shows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command_id: Option<String>,
    /// An instruction that runs a slash command (its text is what the agent got).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<PromptCommand>,
    #[serde(flatten)]
    pub fate: Fate,
}

impl Row {
    pub fn new(id: String, at: i64, kind: Kind) -> Self {
        Self {
            id,
            at,
            kind,
            command_id: None,
            command: None,
            fate: Fate::default(),
        }
    }
}

/// What became of an instruction.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct Fate {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery: Option<Delivery>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<Failure>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    User {
        text: String,
        device: bool,
        /// Typed at the Mac. Neither, when the Mac says something else of it.
        mac: bool,
        attachments: Vec<Value>,
    },
    Assistant {
        markdown: String,
        #[serde(rename = "final")]
        last: bool,
        /// The files it names that can be opened, and the event that says so.
        #[serde(skip_serializing_if = "Option::is_none")]
        files: Option<Files>,
    },
    Tool(Box<Tool>),
    Notice {
        text: Text,
        level: String,
        /// For one that can be acted on.
        #[serde(skip_serializing_if = "Option::is_none")]
        next: Option<NextStep>,
    },
    /// What a command the Mac's denrei ran said, with the question it answers.
    Output {
        name: String,
        text: String,
        title: Option<String>,
        format: Option<String>,
    },
}

#[derive(Debug, Serialize)]
pub(crate) struct Files {
    pub seq: i64,
    pub files: Vec<Value>,
}

/// A notice with a short title, what to do next, and the command for it.
#[derive(Debug, Serialize)]
pub(crate) struct NextStep {
    pub title: Text,
    pub next: Text,
    pub hint: Option<String>,
}

/// What it has nothing of is left out: a long history is mostly these.
#[derive(Debug, Serialize)]
pub(crate) struct Tool {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: Text,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<Raw>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff_detail: Option<Object>,
    /// A subagent's, which can go on after the turn.
    #[serde(skip)]
    pub subagent: bool,
    #[serde(flatten)]
    pub end: ToolEnd,
}

/// How a tool call went; nothing while it runs.
#[derive(Debug, Default, Serialize)]
pub(crate) struct ToolEnd {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ok: Option<bool>,
    /// It doesn't run any more, and nothing tells how it went.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub untold: bool,
    /// Its approval was denied, so it never ran (`ok` is false).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub denied: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
    /// An image the agent read, or the tool returned.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<Value>,
}

/// How far an instruction sent from a device got.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Delivery {
    Sending,
    Queued(Option<i32>),
    /// Codex: delivered once it goes on with it.
    Sent,
    Delivered,
    /// Handed to the agent, with no sign it got it.
    Unconfirmed,
    /// It never reached the agent.
    NotDelivered,
}

/// An instruction the Mac refused or discarded after it was handed over: its row says why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Failure {
    pub reason: Option<Text>,
    /// How many times.
    pub count: u32,
    pub images: i32,
    pub partial: bool,
}

/// A change of the rows, for the app to make in its own.
#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Change {
    Add(Row),
    /// In place of the one at that index.
    Set(usize, Row),
    /// The tool call at that index is over.
    Tool(usize, ToolEnd),
    /// The instruction at that index got that far.
    Fate(usize, Fate),
    Remove(usize),
    /// Takes that many from the start.
    Drop(usize),
}

/// What is kept of a row.
pub(crate) struct Kept {
    pub id: String,
    at: i64,
    command_id: Option<String>,
    fate: Fate,
    pub kind: KeptKind,
}

pub(crate) enum KeptKind {
    User,
    Assistant {
        last: bool,
        /// The text of one that isn't the last, by its hash: it is only compared.
        text: Option<u64>,
    },
    Tool {
        id: Option<String>,
        name: Text,
        ok: Option<bool>,
        untold: bool,
        denied: bool,
        subagent: bool,
        /// When it has a diff.
        edit: Option<Edit>,
    },
    Notice {
        text: Text,
        level: String,
    },
    Output,
}

impl KeptKind {
    pub fn runs(&self) -> bool {
        matches!(
            self,
            Self::Tool {
                ok: None,
                untold: false,
                ..
            }
        )
    }
}

/// Of what it reads as, whichever way its accents are written.
fn hash(text: &str) -> u64 {
    let mut h = DefaultHasher::new();
    composed(text.trim()).hash(&mut h);
    h.finish()
}

#[derive(Default)]
pub(crate) struct Rows {
    kept: VecDeque<Kept>,
    changes: Vec<Change>,
    touched: Touched,
    layout: Layout,
}

impl Rows {
    pub fn take_changes(&mut self) -> Vec<Change> {
        std::mem::take(&mut self.changes)
    }

    /// What of the layout is another, with the rows as they are now. `running`: the last turn
    /// hasn't ended.
    pub fn lay(&mut self, running: bool) -> Vec<Splice> {
        let touched = std::mem::take(&mut self.touched);
        self.layout.lay(&self.kept, touched, running)
    }

    /// The tool calls whose details show, and the folds that are open.
    pub fn opens(&mut self, open: HashSet<String>) {
        self.layout.opens(open);
    }

    /// Nothing was said yet, as far as these tell.
    pub fn unbegun(&self) -> bool {
        !self.is_empty()
            && self.kept.iter().all(|row| match row.kind {
                KeptKind::Assistant { .. } | KeptKind::Tool { .. } => false,
                KeptKind::User => row.id.starts_with("failed-"),
                _ => !row.id.starts_with("gap-"),
            })
    }

    pub fn is_empty(&self) -> bool {
        self.kept.is_empty()
    }

    fn keep(row: &Row) -> Kept {
        Kept {
            id: row.id.clone(),
            at: row.at,
            command_id: row.command_id.clone(),
            fate: row.fate.clone(),
            kind: match &row.kind {
                Kind::User { .. } => KeptKind::User,
                Kind::Assistant { markdown, last, .. } => KeptKind::Assistant {
                    last: *last,
                    text: (!last).then(|| hash(markdown)),
                },
                Kind::Tool(t) => KeptKind::Tool {
                    id: t.id.clone(),
                    name: t.name.clone(),
                    ok: t.end.ok,
                    untold: t.end.untold,
                    denied: t.end.denied,
                    subagent: t.subagent,
                    edit: t.diff.as_deref().map(|diff| {
                        let about = match &t.name {
                            Text::Plain(name) => about(name, &t.summary),
                            _ => &t.summary,
                        };
                        Edit::new(about, diff)
                    }),
                },
                Kind::Notice { text, level, .. } => KeptKind::Notice {
                    text: text.clone(),
                    level: level.clone(),
                },
                Kind::Output { .. } => KeptKind::Output,
            },
        }
    }

    pub fn add(&mut self, row: Row) {
        self.touched.at(self.kept.len());
        self.kept.push_back(Self::keep(&row));
        self.changes.push(Change::Add(row));
        if self.kept.len() > MOST {
            let over = self.kept.len() - MOST;
            self.kept.drain(..over);
            self.touched.drop(over);
            self.changes.push(Change::Drop(over));
        }
    }

    pub fn clear(&mut self) {
        let all = self.kept.len();
        self.kept.clear();
        self.touched.drop(all);
        self.changes.push(Change::Drop(all));
    }

    /// Removes those whose id `goes` names.
    pub fn remove(&mut self, goes: impl Fn(&str) -> bool) {
        for i in (0..self.kept.len()).rev() {
            if goes(&self.kept[i].id) {
                self.kept.remove(i);
                self.touched.at(i);
                self.changes.push(Change::Remove(i));
            }
        }
    }

    pub fn has(&self, command_id: &str) -> bool {
        self.kept
            .iter()
            .rev()
            .any(|r| r.command_id.as_deref() == Some(command_id))
    }

    /// The instruction `command_id` got that far, or nothing is known of it any more.
    pub fn fate(&mut self, command_id: &str, change: impl Fn(&mut Fate)) {
        for (i, row) in self.kept.iter_mut().enumerate() {
            if row.command_id.as_deref() != Some(command_id) {
                continue;
            }
            let mut fate = row.fate.clone();
            change(&mut fate);
            if fate != row.fate {
                row.fate = fate.clone();
                self.changes.push(Change::Fate(i, fate));
            }
        }
    }

    /// The last row but for notices, when it is the text `markdown` said during a turn.
    pub fn said(&self, markdown: &str) -> Option<usize> {
        let (i, row) = self
            .kept
            .iter()
            .enumerate()
            .rev()
            .find(|(_, r)| !matches!(r.kind, KeptKind::Notice { .. }))?;
        match row.kind {
            KeptKind::Assistant {
                text: Some(text), ..
            } if text == hash(markdown) => Some(i),
            _ => None,
        }
    }

    /// Another `kind` for the row at `i`, which keeps its id and its time.
    pub fn set(&mut self, i: usize, kind: Kind) {
        let row = Row::new(self.kept[i].id.clone(), self.kept[i].at, kind);
        self.kept[i] = Self::keep(&row);
        self.touched.at(i);
        self.changes.push(Change::Set(i, row));
    }

    /// The latest running call of tool use `id`.
    pub fn running_tool(&self, id: Option<&str>) -> Option<usize> {
        self.kept.iter().rposition(|r| {
            matches!(&r.kind, KeptKind::Tool { id: tool, ok: None, untold: false, .. }
                if tool.as_deref() == id)
        })
    }

    /// The call of tool use `id` that runs, or one taken for over without a result that has one
    /// after all.
    pub fn unended_tool(&self, id: Option<&str>) -> Option<usize> {
        self.running_tool(id).or_else(|| {
            self.kept.iter().rposition(|r| {
                matches!(&r.kind, KeptKind::Tool { id: tool, ok: None, untold: true, .. }
                    if id.is_some() && tool.as_deref() == id)
            })
        })
    }

    /// The calls shown as running are over, and how they went isn't known. Those of subagents
    /// too with `subagents`.
    pub fn end_running_tools(&mut self, subagents: bool) {
        let running: Vec<usize> = (0..self.kept.len())
            .filter(|&i| {
                matches!(
                    self.kept[i].kind,
                    KeptKind::Tool { ok: None, untold: false, subagent, .. }
                        if subagents || !subagent
                )
            })
            .collect();
        for i in running {
            let end = ToolEnd {
                untold: true,
                ..ToolEnd::default()
            };
            self.end_tool(i, end);
        }
    }

    /// The latest call `id` of the tool `name` whose end isn't known.
    pub fn open_tool(&self, id: Option<&str>, name: &str) -> Option<usize> {
        self.kept.iter().rposition(|r| {
            matches!(&r.kind, KeptKind::Tool { id: tool, name: Text::Plain(n), ok: None, .. }
                if tool.as_deref() == id && same(n, name))
        })
    }

    pub fn end_tool(&mut self, i: usize, end: ToolEnd) {
        if let KeptKind::Tool {
            ok, untold, denied, ..
        } = &mut self.kept[i].kind
        {
            (*ok, *untold, *denied) = (end.ok, end.untold, end.denied);
        }
        self.touched.at(i);
        self.changes.push(Change::Tool(i, end));
    }

    /// The last row is the call of tool use `id`, and it runs.
    pub fn ends_with_running(&self, id: Option<&str>) -> bool {
        self.running_tool(id)
            .is_some_and(|i| i + 1 == self.kept.len())
    }

    /// The last row is a notice that says `text`: takes it away.
    pub fn unsay(&mut self, said: &Text) {
        if let Some(Kept {
            kind: KeptKind::Notice { text, .. },
            ..
        }) = self.kept.back()
            && text.same(said)
        {
            self.kept.pop_back();
            self.touched.at(self.kept.len());
            self.changes.push(Change::Remove(self.kept.len()));
        }
    }
}
