//! What the Mac says of a session: its summary, and the events of its log.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::json::{Object, Read, reads_back};
use crate::launches::Launch;
use crate::rules;
use crate::settings::Choice;
use crate::text::{MacText, Text, same};
use crate::unseen::Unseen;

pub(crate) mod turn {
    pub const IDLE: &str = "idle";
    pub const RUNNING: &str = "running";
    pub const AWAITING_APPROVAL: &str = "awaiting_approval";
    pub const STOPPING: &str = "stopping";
}

/// A session's state, in `welcome` and in `session.updated`, as the Mac sent it: the app reads the
/// rest of it. Values of an open set are kept as the texts they are.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(transparent)]
pub(crate) struct Summary(Arc<Object>);

/// Another Codex or a terminal at the Mac has the conversation, and works in it or waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AtMac {
    Busy,
    Waiting,
}

impl Summary {
    /// None without an id.
    pub fn of(o: &Object) -> Option<Self> {
        o.str("id")?;
        Some(Self(Arc::new(o.clone())))
    }

    pub fn id(&self) -> &str {
        self.0.str("id").unwrap_or_default()
    }

    pub fn agent(&self) -> &str {
        self.0.str("agent").unwrap_or_default()
    }

    pub fn cwd(&self) -> &str {
        self.0.str("cwd").unwrap_or_default()
    }

    pub fn label(&self) -> Option<&str> {
        self.0.str("label")
    }

    pub fn title(&self) -> Option<&str> {
        self.0.str("title")
    }

    pub fn turn(&self) -> &str {
        self.0.str("turn").unwrap_or_default()
    }

    pub fn turn_gen(&self) -> Option<i64> {
        self.0.long("turn_gen")
    }

    /// The turn only shows that a background subagent asks for something: there is none to stop.
    pub fn aside(&self) -> bool {
        self.0.on("aside")
    }

    pub fn turn_at_mac(&self) -> bool {
        self.0.on("turn_at_mac")
    }

    /// Used from devices.
    pub fn rc(&self) -> bool {
        self.0.on("rc")
    }

    pub fn active(&self) -> bool {
        self.0.str("status") == Some("active")
    }

    /// How many instructions wait in the Mac's queue.
    pub fn queue(&self) -> usize {
        self.0
            .int("queue")
            .and_then(|n| n.try_into().ok())
            .unwrap_or(0)
    }

    pub fn closed(&self) -> bool {
        self.0.str("status") == Some("closed")
    }

    /// How it began: `launched` from a device, or something open at the Mac.
    pub fn surface(&self) -> &str {
        self.0.str("surface").unwrap_or_default()
    }

    /// Where a launched conversation is, of the places this version knows.
    pub fn held(&self) -> Option<&str> {
        let places = ["daemon", "releasing", "released", "mac", "leftover"];
        let held = self.0.obj("launch")?.str("held")?;
        places.contains(&held).then_some(held)
    }

    pub fn archived(&self) -> bool {
        self.0.obj("launch").is_some_and(|l| l.on("archived"))
    }

    /// What it runs with, chosen or not. While its conversation is open at the Mac, the model the
    /// last reply came from.
    pub fn running(&self) -> Choice {
        self.0
            .obj("launch")
            .map(Choice::checked)
            .unwrap_or_default()
    }

    /// What was chosen for it.
    pub fn chosen(&self) -> Choice {
        let settings = self.0.obj("launch").and_then(|l| l.obj("settings"));
        settings.map(Choice::of).unwrap_or_default()
    }

    /// Something at the Mac has it, with settings of its own.
    pub fn runs_at_mac(&self) -> bool {
        self.held() == Some("mac") || self.mac().is_some()
    }

    /// It restarts to take new settings.
    pub fn restarting(&self) -> bool {
        self.0.obj("launch").is_some_and(|l| l.on("restarting"))
    }

    /// What runs in it in the background: its kind, and whether the Mac started it.
    pub fn background(&self) -> impl Iterator<Item = (&str, bool)> {
        self.in_background().map(|(_, t)| {
            (
                t.str("kind").unwrap_or_default(),
                t.str("by") == Some("mac"),
            )
        })
    }

    /// ...with its id, and all that is said of it.
    pub fn in_background(&self) -> impl Iterator<Item = (&str, &Object)> {
        let tasks = self.0.objects("background");
        tasks.filter_map(|t| Some((t.str("id")?, t)))
    }

    /// The subagents running now, by their ids.
    pub fn subagents(&self) -> impl Iterator<Item = (&str, &Object)> {
        let subagents = self.0.objects("subagents");
        subagents.filter_map(|a| Some((a.str("id")?, a)))
    }

    pub fn has_subagents(&self) -> bool {
        self.subagents().next().is_some()
    }

    /// The launch it runs in.
    pub fn launch_id(&self) -> Option<&str> {
        self.0.obj("launch")?.str("id")
    }

    pub fn attach_hint(&self) -> Option<&str> {
        self.0.obj("launch")?.str("attach_hint")
    }

    pub fn mac(&self) -> Option<&Object> {
        self.0.obj("launch")?.obj("mac")
    }

    /// What has it at the Mac works in it, or waits for an answer.
    pub fn at_mac(&self) -> Option<AtMac> {
        match self.mac()?.str("state")? {
            "busy" => Some(AtMac::Busy),
            "waiting" => Some(AtMac::Waiting),
            _ => None,
        }
    }

    /// A device can go on in a copy of what has it at the Mac.
    pub fn mac_copies(&self) -> bool {
        self.mac().is_some_and(|mac| mac.on("copy"))
    }

    pub fn at_mac_since(&self) -> Option<i64> {
        self.mac()?.long("since")
    }

    fn set(&mut self, fields: impl IntoIterator<Item = (&'static str, Value)>) {
        let o = Arc::make_mut(&mut self.0);
        for (key, value) in fields {
            o.insert(key.to_owned(), value);
        }
    }

    pub fn set_turn(&mut self, state: &str, generation: i64) {
        self.set([
            ("turn", state.into()),
            ("turn_gen", generation.into()),
            ("aside", false.into()),
        ]);
    }

    pub fn close(&mut self) {
        self.set([
            ("status", "closed".into()),
            ("rc", false.into()),
            ("turn", turn::IDLE.into()),
        ]);
    }
}

/// A slash command named in an instruction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PromptCommand {
    pub name: String,
    #[serde(default)]
    pub args: String,
}

impl PromptCommand {
    fn of(o: Option<&Object>) -> Option<Self> {
        let o = o?;
        Some(Self {
            name: o.some("name")?.to_owned(),
            args: o.text("args"),
        })
    }

    /// The same command, with the same after it.
    pub fn same(&self, other: &Self) -> bool {
        same(&self.name, &other.name) && same(&self.args, &other.args)
    }

    /// What a session of `agent` gets for it.
    pub fn text(&self, agent: &str) -> String {
        let mark = if agent == "codex" { '$' } else { '/' };
        let args = self.args.trim();
        let space = if args.is_empty() { "" } else { " " };
        format!("{mark}{}{space}{args}", self.name)
    }
}

/// An approval request, for the card. Its texts are as they are shown: characters that don't show
/// are marked in them ([`Unseen`]).
#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Approval {
    pub n: i64,
    pub tool: String,
    pub summary: String,
    pub input: Option<Raw>,
    /// What Allow for this session adds, a line each; masking may have changed it.
    pub session_rules: Vec<Text>,
    pub session_rules_partial: bool,
    /// All of that is known exactly.
    pub session_rules_known: bool,
    /// Allow for this session can be offered: not next to a rule that isn't shown exactly.
    pub session_exact: bool,
    pub diff: Option<String>,
    pub diff_partial: bool,
    pub diff_detail: Option<Object>,
    pub command: Option<String>,
    pub cwd: Option<String>,
    /// The same as it was sent, to compare with the session's.
    pub cwd_sent: Option<String>,
    /// A text of it has characters that don't show, which are marked.
    pub unseen: bool,
    /// The decisions to offer: of those the Mac takes, not `allow_session` when it adds no rule.
    pub options: Vec<String>,
    pub wait_until: i64,
    pub displayable: bool,
    pub digest: Option<String>,
    /// What is shown of it is all that was sent.
    pub exact: bool,
}

/// JSON as it was sent, as a text for the app to read: a number in it keeps its digits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub(crate) struct Raw(String);

/// The fields of an event that go to the app as they were sent, whatever is in them.
#[derive(Default)]
pub(crate) struct AsSent<'a> {
    pub input: Option<&'a str>,
    pub session_rules: Option<&'a str>,
}

pub(crate) fn raw(sent: Option<&str>) -> Option<Raw> {
    sent.filter(|json| *json != "null")
        .map(|json| Raw(json.to_owned()))
}

pub(crate) struct Event {
    /// The session, or empty for a host-wide one.
    pub s: String,
    pub seq: i64,
    pub at: i64,
    pub body: Body,
}

pub(crate) enum Body {
    Updated(Summary),
    Connected {
        device: bool,
    },
    Disconnected {
        device: bool,
        reason: MacText,
    },
    User {
        device: bool,
        mac: bool,
        command_id: Option<String>,
        text: String,
        attachments: Vec<Value>,
        command: Option<PromptCommand>,
    },
    Assistant {
        last: bool,
        markdown: String,
        files: Vec<Value>,
    },
    ToolStarted(ToolStarted),
    ToolFinished(ToolFinished),
    ApprovalRequested(Arc<Approval>),
    ApprovalResolved {
        n: i64,
        decision: String,
    },
    Turn {
        state: String,
        generation: i64,
    },
    Prompt(PromptState),
    Notice(Notice),
    Launch(Box<Launch>),
    Output {
        command_id: Option<String>,
        name: String,
        args: Option<String>,
        text: String,
        format: Option<String>,
    },
    Side(SideUpdate),
    /// Of a newer Mac, or one that says nothing of the session.
    Unknown,
}

pub(crate) struct ToolStarted {
    pub id: Option<String>,
    pub name: String,
    pub summary: String,
    pub input: Option<Raw>,
    pub diff: Option<String>,
    pub diff_detail: Option<Object>,
    /// A subagent's.
    pub subagent: bool,
}

pub(crate) struct ToolFinished {
    pub id: Option<String>,
    pub ok: bool,
    pub excerpt: Option<String>,
    pub image: Option<Value>,
    /// How it went isn't known.
    pub lost: bool,
}

pub(crate) struct PromptState {
    pub command_id: String,
    pub state: String,
    pub reason: Option<MacText>,
    pub position: Option<i32>,
    /// What a queued instruction says, the first time.
    pub queued: Option<Queued>,
}

pub(crate) struct Queued {
    pub text: String,
    pub partial: bool,
    pub images: i32,
    pub command: Option<PromptCommand>,
}

pub(crate) struct Notice {
    pub level: String,
    pub code: String,
    pub text: MacText,
    pub command: Option<String>,
    /// The launch it is about.
    pub launch: Option<String>,
}

/// How a question of a side chat stands.
pub(crate) struct SideUpdate {
    pub side: String,
    pub command_id: String,
    pub state: SideState,
}

pub(crate) enum SideState {
    Asking(String),
    Answered(String),
    Failed(MacText),
    Cancelled,
    Cleared,
}

impl Event {
    /// None for one that isn't of a log: without a number, or a session.
    pub fn of(o: &Object, sent: &AsSent, json: &str) -> Option<Self> {
        Some(Self {
            s: o.string("s")?,
            seq: o.long("seq")?,
            at: o.long("at").unwrap_or(0),
            body: body(o, sent, json).unwrap_or(Body::Unknown),
        })
    }
}

/// None for one this version can't read.
fn body(o: &Object, sent: &AsSent, json: &str) -> Option<Body> {
    let device = |key| o.str(key) == Some("device");
    Some(match o.str("kind")? {
        "session.updated" => {
            o.str("id")?;
            let mut summary = o.clone();
            // The event's own fields, which say nothing of the session.
            for key in ["t", "s", "seq", "at", "kind"] {
                summary.remove(key);
            }
            Body::Updated(Summary(Arc::new(summary)))
        }
        "session.connected" => Body::Connected {
            device: device("by"),
        },
        "session.disconnected" => Body::Disconnected {
            device: device("by"),
            reason: MacText::or_detail(o, "reason"),
        },
        "message.user" => Body::User {
            device: device("origin"),
            mac: o.str("origin") == Some("pc"),
            command_id: o.string("command_id"),
            text: o.string("text")?,
            attachments: o.objects("attachments").filter_map(image).collect(),
            command: PromptCommand::of(o.obj("command")),
        },
        "message.assistant" => Body::Assistant {
            last: o.on("final"),
            markdown: o.string("markdown")?,
            files: o
                .objects("files")
                .filter(|f| opens(f))
                .map(|f| Value::Object(f.clone()))
                .collect(),
        },
        "tool.started" => Body::ToolStarted(ToolStarted {
            id: o.string("tool_use_id"),
            name: o.text("name"),
            summary: o.text("summary"),
            input: raw(sent.input),
            diff: o.string("diff"),
            diff_detail: o.obj("diff_detail").cloned(),
            subagent: o.on("subagent"),
        }),
        "tool.finished" => Body::ToolFinished(ToolFinished {
            id: o.string("tool_use_id"),
            ok: o.on("ok"),
            excerpt: o.string("excerpt"),
            image: o.obj("image").and_then(image),
            lost: o.on("lost"),
        }),
        "approval.requested" => {
            let mut unseen = Unseen::default();
            let rules = sent.session_rules.map(|json| unseen.json(json));
            let input = sent.input.map(|json| unseen.json(json));
            let (session_rules, session_rules_known) = rules::read(rules.as_deref());
            let session_rules_partial = o.on("session_rules_partial");
            // Marking keeps apart what was sent apart.
            let exact = reads_back(json);
            // Without a rule to add, Allow for this session is Allow under a name that says more.
            let adds = !session_rules.is_empty() || !session_rules_known || session_rules_partial;
            Body::ApprovalRequested(Arc::new(Approval {
                n: o.long("n")?,
                tool: unseen.text(&o.text("tool")),
                summary: unseen.text(&o.text("summary")),
                input: raw(input.as_deref()),
                session_exact: session_rules_known && !session_rules_partial && exact,
                session_rules,
                session_rules_partial,
                session_rules_known,
                diff: o.str("diff").map(|text| unseen.text(text)),
                diff_partial: o.on("diff_partial"),
                diff_detail: o.obj("diff_detail").map(|o| unseen.object(o)),
                command: o.str("command").map(|text| unseen.text(text)),
                cwd: o.str("cwd").map(|text| unseen.text(text)),
                cwd_sent: o.string("cwd"),
                unseen: unseen.found,
                options: {
                    let options = o.list("options").iter();
                    options
                        .filter_map(|d| d.as_str().map(str::to_owned))
                        .filter(|d| adds || d != "allow_session")
                        .collect()
                },
                wait_until: o.long("wait_until").unwrap_or(0),
                displayable: o.on("displayable"),
                digest: o.string("digest"),
                exact,
            }))
        }
        "approval.resolved" => Body::ApprovalResolved {
            n: o.long("n")?,
            decision: o.text("decision"),
        },
        "turn.updated" => Body::Turn {
            state: o.text("state"),
            generation: o.long("gen").unwrap_or(0),
        },
        "prompt.state" => Body::Prompt(PromptState {
            command_id: o.string("command_id")?,
            state: o.text("state"),
            reason: MacText::of(o, "reason"),
            position: o.int("position"),
            queued: o.string("text").map(|text| Queued {
                text,
                partial: o.on("partial"),
                images: o.int("images").unwrap_or(0),
                command: PromptCommand::of(o.obj("command")),
            }),
        }),
        "notice" => Body::Notice(Notice {
            level: o.text("level"),
            code: o.text("code"),
            text: MacText::or_detail(o, "text"),
            command: o.string("command_id"),
            launch: o.string("launch"),
        }),
        "launch.updated" => Body::Launch(Box::new(Launch::of(o)?)),
        "command.output" => Body::Output {
            command_id: o.string("command_id"),
            name: o.string("name")?,
            args: o.some("args").map(str::to_owned),
            text: o.string("text")?,
            format: o.string("format"),
        },
        "side.updated" => Body::Side(SideUpdate {
            side: o.string("side")?,
            command_id: o.string("command_id")?,
            state: match o.str("state")? {
                "asking" => SideState::Asking(o.text("question")),
                "answered" => SideState::Answered(o.text("answer")),
                "failed" => SideState::Failed(MacText::of(o, "reason").unwrap_or_default()),
                "cancelled" => SideState::Cancelled,
                "cleared" => SideState::Cleared,
                _ => return None,
            },
        }),
        _ => return None,
    })
}

/// An image of an instruction, or one the agent read: one without an id is none.
fn image(o: &Object) -> Option<Value> {
    o.some("id")?;
    Some(Value::Object(o.clone()))
}

/// A file a reply names that an app can open: a page or an image.
fn opens(f: &Object) -> bool {
    f.some("path").is_some()
        && matches!(
            f.str("mime"),
            Some(
                "text/html"
                    | "image/svg+xml"
                    | "image/png"
                    | "image/jpeg"
                    | "image/gif"
                    | "image/webp"
                    | "image/heic"
            )
        )
}
