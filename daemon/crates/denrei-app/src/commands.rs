//! Slash commands: those a session offers, which of them the `/` palette lists while a name is
//! typed, and what the composer's text asks for.

use std::sync::Arc;

use serde::Serialize;

use crate::event::PromptCommand;
use crate::json::{Object, Read};
use crate::text::{Text, composed, same, tr};

const CODEX: &str = "codex";
const BUILTIN: &str = "builtin";

/// How long the Mac keeps a list, in milliseconds.
const KEPT: i64 = 600_000;

/// How a command runs when it is chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Run {
    /// Sent to the agent as an instruction.
    Agent,
    /// Run by the Mac's denrei, or by the app itself.
    Daemon,
    /// Changes the session's settings.
    Settings,
    /// Ends the session and launches a new one in its place.
    NewSession,
    /// Shown but not offered. So is one that runs in a way this version doesn't know.
    None,
}

/// A command as the Mac lists it.
struct Command {
    /// Without `/` or `$`.
    name: String,
    description: String,
    hint: Option<String>,
    /// `builtin`, `custom` or `skill`.
    kind: String,
    source: Option<String>,
    run: Run,
    /// Why it doesn't run.
    why: Option<String>,
}

impl Command {
    fn of(o: &Object) -> Option<Self> {
        Some(Self {
            name: o.some("name")?.to_owned(),
            description: o.text("description"),
            hint: o.string("hint"),
            kind: o.str("kind").unwrap_or("custom").to_owned(),
            source: o.string("source"),
            run: match o.str("run") {
                Some("agent") => Run::Agent,
                Some("daemon") => Run::Daemon,
                Some("settings") => Run::Settings,
                Some("new_session") => Run::NewSession,
                _ => Run::None,
            },
            why: o.string("why"),
        })
    }

    /// Those in the Mac's answer, each name once.
    fn list(data: &Object) -> Vec<Self> {
        let mut out: Vec<Self> = Vec::new();
        for command in data.objects("commands").filter_map(Self::of) {
            if out.iter().all(|c| !same(&c.name, &command.name)) {
                out.push(command);
            }
        }
        out
    }

    /// Where it comes from, in a word.
    fn tag(&self) -> Option<Text> {
        let source = self.source.as_deref().filter(|_| self.kind != BUILTIN)?;
        Some(match source {
            "project" => tr("Project"),
            "user" => tr("User"),
            "synced" => tr("Synced"),
            "repo" => tr("Repository"),
            "system" => tr("System"),
            "admin" => tr("Admin"),
            _ => source.strip_prefix("plugin:").unwrap_or(source).into(),
        })
    }

    /// What its row says under the name: what the app does with it, or why it can't.
    fn about(&self, case: &Case) -> Text {
        match self.run {
            Run::None => tr(match self.why.as_deref() {
                Some("launched_only") => "Only in sessions started from the app",
                Some("user_only") => "Can be run only at the Mac",
                _ => "Can't be run from here",
            }),
            Run::Settings if self.name != "plan" => tr("Opens the session's settings"),
            Run::Settings => tr(if case.agent == CODEX {
                "Switch to Plan mode from the next turn"
            } else if case.in_place {
                "Switch to Plan mode"
            } else {
                "Switch to Plan mode; Claude Code restarts"
            }),
            Run::NewSession => tr("Ends this session and starts a new one here"),
            Run::Agent | Run::Daemon => self.description.as_str().into(),
        }
    }

    fn offered(&self, case: &Case) -> Offered {
        let codex = case.agent == CODEX;
        let sigil = if codex && self.kind != BUILTIN {
            '$'
        } else {
            '/'
        };
        Offered {
            written: format!("{sigil}{}", self.name),
            section: match self.kind.as_str() {
                BUILTIN => Section::BuiltIn,
                "skill" => Section::Skills,
                // Codex lists skills only.
                _ if codex => Section::Skills,
                _ => Section::Commands,
            },
            tag: self.tag(),
            about: self.about(case),
            hint: self
                .hint
                .as_deref()
                .filter(|h| !h.is_empty())
                .map(Text::from),
            run: self.run,
            app: false,
            // `/btw` of a Mac without side chats needs its question.
            waits: self.run == Run::Agent || self.run == Run::Daemon && self.name == "btw",
            now: matches!(self.run, Run::Daemon | Run::Settings | Run::NewSession),
            name: self.name.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Commands,
    Skills,
    BuiltIn,
}

/// A command the session offers, as it is shown.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Offered {
    name: String,
    /// ...with `/`, or the `$` of a Codex skill.
    written: String,
    #[serde(skip)]
    section: Section,
    tag: Option<Text>,
    about: Text,
    /// What it takes.
    hint: Option<Text>,
    run: Run,
    /// The app runs it itself.
    app: bool,
    /// Choosing it writes it into the field, for what it takes, rather than running it.
    waits: bool,
    /// The app or the Mac's denrei runs it at once: it doesn't wait for the turn.
    now: bool,
}

/// Those the app runs itself. `side`: the Mac answers side questions.
fn own(side: bool) -> impl Iterator<Item = Offered> {
    let btw = (
        "btw",
        "Ask beside the conversation, in Side Chat",
        Some("[question]"),
    );
    let always = [
        ("copy", "Copy the last reply", None),
        ("export", "Share the conversation as Markdown", None),
        ("rename", "Rename this session", Some("[name]")),
    ];
    let own = side.then_some(btw).into_iter().chain(always);
    own.map(|(name, about, hint)| Offered {
        name: name.to_owned(),
        written: format!("/{name}"),
        section: Section::BuiltIn,
        tag: None,
        about: tr(about),
        hint: hint.map(tr),
        run: Run::Daemon,
        app: true,
        waits: false,
        now: true,
    })
}

/// What the commands offered depend on beside the Mac's list.
#[derive(Default, PartialEq, Eq)]
pub(crate) struct Case {
    pub agent: String,
    /// Something can go on in the conversation: not in a Codex thread another Codex has, or an
    /// archived one.
    pub goes_on: bool,
    pub side: bool,
    /// Claude Code takes a new mode without a restart.
    pub in_place: bool,
}

/// How far the Mac's list is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    #[default]
    NotLoaded,
    Loading,
    Loaded,
    /// The Mac is too old to list them.
    Unsupported,
    Failed(Text),
}

/// The commands of a session.
#[derive(Default)]
pub(crate) struct Commands {
    listed: Vec<Command>,
    pub state: State,
    /// When the list came.
    at: i64,
    offered: Arc<Vec<Offered>>,
    /// What `offered` was made for; none once the list is another.
    case: Option<Case>,
}

impl Commands {
    /// Whether the Mac is to be asked for the list, which is on its way then. `old`: only if there
    /// is none, or it is older than the Mac keeps one.
    pub fn load(&mut self, old: bool, now: i64) -> bool {
        let there = matches!(self.state, State::Loaded | State::Unsupported);
        let keeps = old && there && now.saturating_sub(self.at) <= KEPT;
        if keeps || self.state == State::Loading {
            return false;
        }
        self.state = State::Loading;
        true
    }

    pub fn listed(&mut self, data: &Object, now: i64) {
        self.take(Command::list(data), State::Loaded, now);
    }

    /// The Mac can't list them: those such a one runs.
    pub fn unsupported(&mut self, launched: bool, now: i64) {
        let model = Command {
            name: "model".to_owned(),
            description: String::new(),
            hint: None,
            kind: BUILTIN.to_owned(),
            source: None,
            run: Run::Settings,
            why: None,
        };
        let list = launched.then_some(model).into_iter().collect();
        self.take(list, State::Unsupported, now);
    }

    fn take(&mut self, listed: Vec<Command>, state: State, now: i64) {
        (self.listed, self.state, self.at) = (listed, state, now);
        self.case = None;
    }

    /// An earlier list stays.
    pub fn failed(&mut self, why: Text) {
        self.state = State::Failed(why);
    }

    /// Any of the session's own is known.
    pub fn known(&self) -> bool {
        !self.listed.is_empty()
    }

    /// As last made.
    pub fn latest(&self) -> &[Offered] {
        &self.offered
    }

    /// The session's with the app's own, which stand in for any of the same name.
    pub fn offered(&mut self, case: Case) -> Arc<Vec<Offered>> {
        if self.case.as_ref() != Some(&case) {
            let own: Vec<_> = own(case.side).collect();
            let listed = self.listed.iter();
            let mut offered: Vec<_> = listed
                .filter(|c| case.goes_on || c.name != "compact")
                .filter(|c| own.iter().all(|own| own.name != c.name))
                .map(|c| c.offered(&case))
                .collect();
            offered.extend(own);
            self.offered = Arc::new(offered);
            self.case = Some(case);
        }
        self.offered.clone()
    }
}

fn sigil(text: &str, agent: &str) -> bool {
    text.starts_with('/') || agent == CODEX && text.starts_with('$')
}

/// The command `draft` names at its start, by its place among `offered`, and what follows it.
fn named<'a>(draft: &'a str, offered: &[Offered], agent: &str) -> Option<(usize, &'a str)> {
    let text = draft.trim();
    if !sigil(text, agent) {
        return None;
    }
    let text = &text[1..];
    let (name, args) = text.split_at(text.find(char::is_whitespace).unwrap_or(text.len()));
    let at = offered.iter().position(|c| same(&c.name, name))?;
    Some((at, args.trim()))
}

/// The command `draft` names that the app or the Mac's denrei runs at once, by its place among
/// `offered`, and its arguments.
pub(crate) fn runs_now(draft: &str, offered: &[Offered], agent: &str) -> Option<(usize, String)> {
    let (at, args) = named(draft, offered, agent)?;
    offered[at].now.then(|| (at, args.to_owned()))
}

/// What the composer's text says of commands, while it begins as one does.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Typed {
    /// The name being typed, while the text is a command's name and nothing else: the palette is
    /// open.
    query: Option<String>,
    /// ...and those that match it, by their places among the commands offered, in sections with
    /// their titles.
    sections: Vec<(Text, Vec<usize>)>,
    /// The command it names, and what follows that.
    command: Option<usize>,
    args: String,
    /// What the command takes, while nothing is written after it.
    hint: Option<Text>,
}

impl Typed {
    pub fn of(draft: &str, offered: &[Offered], agent: &str, closed: bool) -> Option<Self> {
        let query = Some(draft)
            .filter(|d| !closed && sigil(d, agent) && !d.contains(char::is_whitespace))
            .map(|d| d[1..].to_owned());
        let named = named(draft, offered, agent);
        if query.is_none() && named.is_none() {
            return None;
        }
        let hint = named
            .filter(|(at, args)| args.is_empty() && offered[*at].run != Run::None)
            .and_then(|(at, _)| offered[at].hint.clone());
        Some(Self {
            sections: query
                .as_deref()
                .map(|query| sections(offered, query))
                .unwrap_or_default(),
            query,
            command: named.map(|(at, _)| at),
            args: named.map_or("", |(_, args)| args).to_owned(),
            hint,
        })
    }
}

/// Those whose name has `query`, the ones that start with it first.
fn sections(offered: &[Offered], query: &str) -> Vec<(Text, Vec<usize>)> {
    let query = composed(query).to_lowercase();
    let (mut first, mut rest) = (Vec::new(), Vec::new());
    for (at, command) in offered.iter().enumerate() {
        match composed(&command.name).to_lowercase().find(&query) {
            Some(0) => first.push(at),
            Some(_) => rest.push(at),
            None => {}
        }
    }
    first.append(&mut rest);
    let titles = [
        (Section::Commands, "Commands"),
        (Section::Skills, "Skills"),
        (Section::BuiltIn, "Built-in"),
    ];
    let of = |section| {
        let is = first.iter().filter(|&&at| offered[at].section == section);
        is.copied().collect::<Vec<_>>()
    };
    titles
        .map(|(section, title)| (tr(title), of(section)))
        .into_iter()
        .filter(|(_, commands)| !commands.is_empty())
        .collect()
}

/// What the composer's text is sent as. A command the agent runs is named beside it: the Mac checks
/// it, and builds what the agent gets.
#[derive(Serialize)]
pub(crate) struct Instruction {
    pub text: String,
    pub command: Option<PromptCommand>,
}

impl Instruction {
    /// `draft` as words, whatever it begins with.
    pub fn words(draft: &str) -> Self {
        Self {
            text: draft.trim().to_owned(),
            command: None,
        }
    }

    pub fn of(draft: &str, offered: &[Offered], agent: &str) -> Self {
        let command = named(draft, offered, agent)
            .filter(|(at, _)| offered[*at].run == Run::Agent)
            .map(|(at, args)| PromptCommand {
                name: offered[at].name.clone(),
                args: args.to_owned(),
            });
        Self {
            text: command
                .as_ref()
                .map_or_else(|| draft.trim().to_owned(), |c| c.text(agent)),
            command,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_is_kept_ten_minutes() {
        let mut commands = Commands::default();
        assert!(commands.load(true, 0));
        assert!(!commands.load(false, 0), "it is on its way");
        commands.listed(&Object::new(), 0);
        assert!(!commands.load(true, 600_000));
        assert!(commands.load(true, 600_001));
        commands.unsupported(true, 0);
        assert!(!commands.load(true, 1) && commands.load(false, 1));
    }

    /// A skill's folder made in the Finder has the marks of its letters as characters of their own.
    #[test]
    fn a_name_is_found_whichever_way_its_marks_are_written() {
        let (finders, typed) = ("カ\u{3099}イト\u{3099}", "ガイド");
        assert_ne!(finders, typed);
        let mut commands = Commands::default();
        let skill = |name: &str| serde_json::json!({"name": name, "kind": "skill", "run": "agent"});
        let list = serde_json::json!({"commands": [skill(finders), skill(typed)]});
        commands.listed(list.as_object().unwrap(), 0);
        let offered = commands.offered(Case {
            agent: "claude".to_owned(),
            goes_on: true,
            ..Case::default()
        });
        let draft = format!("/{typed}");
        let palette = Typed::of(&draft, &offered, "claude", false).unwrap();
        // It is listed once.
        assert_eq!(
            (palette.sections.len(), palette.sections[0].1.len()),
            (1, 1)
        );
        assert_eq!(palette.command, palette.sections[0].1.first().copied());
        let sent = Instruction::of(&format!("{draft} now"), &offered, "claude");
        // As the Mac names it.
        let command = sent.command.unwrap();
        assert_eq!((&*command.name, &*command.args), (finders, "now"));
    }
}
