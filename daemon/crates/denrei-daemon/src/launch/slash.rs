//! Slash commands from devices (docs/spec/02-agent-adapters.md#slash-commands): what a
//! session offers (`commands.list`), read from the agent itself and cached per directory,
//! and the agent's commands that run the built-ins the daemon carries out (`/context`,
//! `/usage`, and the `-p` step of `/compact`).
//!
//! Claude Code lists its commands, skills and models in its answer to the SDK's
//! `initialize` request, which `claude -p` with stream-json input answers without calling a
//! model; it doesn't say which ones the model may invoke, so the daemon reads that from the
//! command's file where it finds it. Codex lists its skills over `codex app-server`
//! (`skills/list`).

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use denrei_proto::{Agent, AgentModel, SlashCommand, Text};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
use tokio::time::Instant;

use super::Bins;

/// How long a list is used before a device's request reads it again.
pub const FRESH: Duration = Duration::from_secs(10 * 60);
/// How long a failed read is kept before a request tries again.
pub const RETRY: Duration = Duration::from_secs(30);
/// How long reading a list may take, the wait for a place to run and the reading of the
/// commands' files included.
pub const LIST_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a request for a list may take in all, the wait for another read included.
pub const LOOKUP_TIMEOUT: Duration = Duration::from_secs(30);
/// How long `/context` or `/usage` may take.
pub const REPORT_TIMEOUT: Duration = Duration::from_secs(60);
/// How long the `-p` step of `/compact` may take: the model writes the summary.
pub const COMPACT_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// The most entries offered, the longest description and hint, and the most bytes of the
/// list as sent.
pub const MAX_ENTRIES: usize = 200;
pub const MAX_DESCRIPTION: usize = 200;
pub const MAX_HINT: usize = 100;
pub const MAX_LIST_BYTES: usize = 128 * 1024;
/// The longest command name taken.
pub const MAX_NAME: usize = 128;
/// The longest arguments taken, in characters.
pub const MAX_ARGS: usize = 2000;
/// The most characters of a command's output kept (`command.output`).
pub const MAX_OUTPUT_TEXT: usize = 32 * 1024;
/// The most (agent, directory) lists kept.
const MAX_CACHED: usize = 64;
/// The longest line of an agent's output read; a longer one is skipped.
const MAX_LINE: usize = 16 * 1024 * 1024;
/// The most bytes of a command's file read for its front matter.
const MAX_FRONT_MATTER: u64 = 64 * 1024;
/// How many reads of the agents' lists, and `/context` or `/usage` runs, go at once. They
/// have places of their own, so they never hold the runner's, which stops and resumes need.
pub const MAX_READS: usize = 2;
pub static READ_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(MAX_READS);
/// How many `/compact` runs go at once. A restart that compacts takes one before it stops
/// the session, and keeps it until the compaction is over: a compaction never waits for a
/// place with the session stopped, and never holds one of the runner's.
pub const MAX_COMPACTIONS: usize = 2;
pub static COMPACT_SLOTS: tokio::sync::Semaphore =
    tokio::sync::Semaphore::const_new(MAX_COMPACTIONS);
/// What a built-in the daemon ran says (`command.output`): its text, and what the text is
/// (`format`; `None` for Markdown).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    pub text: String,
    pub format: Option<&'static str>,
}

impl Output {
    pub fn markdown(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            format: None,
        }
    }

    /// A unified diff (`format: diff`).
    pub fn diff(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            format: Some("diff"),
        }
    }
}

/// How many `/btw` and Codex `/review` runs go at once; others wait for a place. Both call
/// a model, so each may take minutes: they don't take the places of the list reads.
pub const MAX_ASKS: usize = 2;
pub static ASK_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(MAX_ASKS);
/// How long `/btw` has, the wait for its place included.
pub const ASK_TIMEOUT: Duration = Duration::from_secs(3 * 60);

/// The settings every `claude -p` the daemon runs gets: no hook fires (the denrei plugin's
/// would take the run for a session of its own).
pub const NO_HOOKS: &str = r#"{"disableAllHooks":true}"#;

/// How a command runs from a device (`SlashCommand::run`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Run {
    /// Sent as an instruction (`prompt.send` with `command`): the model invokes it.
    Agent,
    /// Carried out by the daemon (`session.command`).
    Daemon,
    /// The device changes the session's settings (`launch.settings`).
    Settings,
    /// The device ends the session and launches another in its place.
    NewSession,
}

impl Run {
    pub fn as_str(self) -> &'static str {
        match self {
            Run::Agent => "agent",
            Run::Daemon => "daemon",
            Run::Settings => "settings",
            Run::NewSession => "new_session",
        }
    }
}

/// A built-in command devices are offered: how it runs, and whether only a session
/// launched from a device can run it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Builtin {
    pub name: &'static str,
    pub run: Run,
    pub launched_only: bool,
    /// Its description and argument hint when the agent gives none.
    pub description: &'static str,
    pub hint: Option<&'static str>,
}

const fn builtin(
    name: &'static str,
    run: Run,
    launched_only: bool,
    description: &'static str,
    hint: Option<&'static str>,
) -> Builtin {
    Builtin {
        name,
        run,
        launched_only,
        description,
        hint,
    }
}

/// Claude Code's built-ins devices are offered, in the order shown. The daemon runs
/// `compact`, `context`, `usage`, `diff` and `btw`; `model`, `effort`, `plan` and `clear`
/// are the device's own (settings, a new session). The rest are skills Claude Code bundles, which its model
/// invokes like a custom one (those of Claude Code 2.1.353 that its Skill tool lists).
/// Any other built-in isn't offered: typed into the agent as text it would do nothing.
pub const CLAUDE_BUILTINS: &[Builtin] = &[
    builtin(
        "compact",
        Run::Daemon,
        true,
        "Free up context by summarizing the conversation so far",
        Some("<optional custom summarization instructions>"),
    ),
    builtin(
        "context",
        Run::Daemon,
        false,
        "Show current context usage",
        None,
    ),
    builtin("usage", Run::Daemon, false, "Show plan usage limits", None),
    builtin("diff", Run::Daemon, false, DIFF_DESCRIPTION, None),
    builtin(
        "btw",
        Run::Daemon,
        false,
        "Ask a side question without adding it to the conversation",
        Some("<question>"),
    ),
    builtin(
        "model",
        Run::Settings,
        true,
        "Set the AI model for Claude Code",
        Some("<model>"),
    ),
    builtin(
        "effort",
        Run::Settings,
        true,
        "Set the model's effort level",
        Some("<low|medium|high|xhigh|max>"),
    ),
    // The device sets the permission mode `plan` (`launch.settings`).
    builtin(
        "plan",
        Run::Settings,
        true,
        "Switch to plan mode: Claude plans before it changes anything",
        None,
    ),
    builtin(
        "clear",
        Run::NewSession,
        true,
        "Start a new session with empty context",
        None,
    ),
    builtin("code-review", Run::Agent, false, "", None),
    builtin("simplify", Run::Agent, false, "", None),
    builtin("security-review", Run::Agent, false, "", None),
    builtin("init", Run::Agent, false, "", None),
    builtin("fewer-permission-prompts", Run::Agent, false, "", None),
    builtin("loop", Run::Agent, false, "", None),
    builtin("schedule", Run::Agent, false, "", None),
    builtin("update-config", Run::Agent, false, "", None),
    builtin("keybindings-help", Run::Agent, false, "", None),
    builtin("claude-api", Run::Agent, false, "", None),
    builtin("claude-approvals", Run::Agent, false, "", None),
    builtin("dataviz", Run::Agent, false, "", None),
    builtin("eval-builder", Run::Agent, false, "", None),
    builtin("workflow-authoring", Run::Agent, false, "", None),
    builtin("plugin-authoring", Run::Agent, false, "", None),
    builtin("run", Run::Agent, false, "", None),
];

/// What `/diff` says it does.
const DIFF_DESCRIPTION: &str = "Show the uncommitted changes in the session's repository";

/// Codex's built-ins devices are offered. The daemon runs `compact`, `review` and `diff`;
/// `model`, `plan` and `new` are the device's own (settings, a new session).
pub const CODEX_BUILTINS: &[Builtin] = &[
    builtin(
        "model",
        Run::Settings,
        true,
        "Choose what model and reasoning effort to use",
        None,
    ),
    // The device sets the permission mode `plan`, Codex's plan mode (`launch.settings`).
    builtin(
        "plan",
        Run::Settings,
        true,
        "Switch to plan mode: Codex plans before it changes anything",
        None,
    ),
    builtin(
        "compact",
        Run::Daemon,
        true,
        "Summarize the conversation to free up context",
        None,
    ),
    builtin(
        "review",
        Run::Daemon,
        false,
        "Review the uncommitted changes and list what to fix",
        Some("<optional instructions>"),
    ),
    builtin("diff", Run::Daemon, false, DIFF_DESCRIPTION, None),
    builtin(
        "new",
        Run::NewSession,
        true,
        "Start a new chat in the same place",
        None,
    ),
];

/// The built-ins of `agent`.
pub fn builtins(agent: Agent) -> &'static [Builtin] {
    match agent {
        Agent::Claude => CLAUDE_BUILTINS,
        Agent::Codex => CODEX_BUILTINS,
    }
}

/// The built-in `name` of `agent` that the daemon runs (`session.command`).
pub fn daemon_builtin(agent: Agent, name: &str) -> Option<&'static Builtin> {
    builtins(agent)
        .iter()
        .find(|b| b.name == name && b.run == Run::Daemon)
}

/// A command as the agent lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub name: String,
    pub description: String,
    pub hint: Option<String>,
    /// For a custom one, where it comes from; `None` for a built-in.
    pub source: Option<String>,
    /// A custom one the model can't invoke (`disable-model-invocation`).
    pub user_only: bool,
}

/// What was read for an agent in a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub items: Vec<Item>,
    /// When it was read, ms since the Unix epoch.
    pub at: i64,
}

/// Whether `name` can be a command's name: 1 to 128 ASCII letters, digits and `-_.:`, not
/// starting with `-`. It goes after a `/` or `$` in what is delivered.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

/// Whether `args` can be a command's arguments: at most `MAX_ARGS` characters, no control
/// characters. They go as one argument, never through a shell.
pub fn valid_args(args: &str) -> bool {
    args.chars().count() <= MAX_ARGS && !args.chars().any(char::is_control)
}

/// What is delivered for command `name` of `agent` with `args`: `/name args` (Claude Code)
/// or `$name args` (a Codex skill).
pub fn command_text(agent: Agent, name: &str, args: &str) -> String {
    denrei_proto::PromptCommand {
        name: name.to_owned(),
        args: args.to_owned(),
    }
    .text(agent)
}

/// One line, cut to `max` characters: control characters become spaces.
fn shown(text: &str, max: usize) -> String {
    let one: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let one = one.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= max {
        return one;
    }
    let mut cut: String = one.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// The commands a session of `agent` offers devices, from what the agent lists: built-ins
/// first, in their order, then custom ones in the agent's. `launched`: the session was
/// launched from a device.
pub fn offer(agent: Agent, items: &[Item], launched: bool) -> Vec<SlashCommand> {
    let mut out: Vec<SlashCommand> = Vec::new();
    let none = |why: &str| ("none".to_owned(), Some(why.to_owned()));
    for b in builtins(agent) {
        let listed = items
            .iter()
            .find(|i| i.source.is_none() && i.name == b.name);
        // A skill Claude Code bundles is offered only if it lists it; the others always
        // (the device's own, or the daemon's).
        if b.run == Run::Agent && listed.is_none() {
            continue;
        }
        let (run, why) = if b.launched_only && !launched {
            none("launched_only")
        } else {
            (b.run.as_str().to_owned(), None)
        };
        let description = listed
            .map(|i| i.description.clone())
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| b.description.to_owned());
        let hint = match listed {
            Some(i) => i.hint.clone(),
            None => b.hint.map(str::to_owned),
        };
        out.push(SlashCommand {
            name: b.name.to_owned(),
            description: shown(&description, MAX_DESCRIPTION),
            hint: hint.map(|h| shown(&h, MAX_HINT)).filter(|h| !h.is_empty()),
            kind: "builtin".to_owned(),
            source: None,
            run,
            why,
        });
    }
    for i in items {
        let Some(source) = &i.source else { continue };
        if out.len() >= MAX_ENTRIES {
            break;
        }
        let (run, why) = if i.user_only {
            none("user_only")
        } else {
            ("agent".to_owned(), None)
        };
        out.push(SlashCommand {
            name: i.name.clone(),
            description: shown(&i.description, MAX_DESCRIPTION),
            hint: i
                .hint
                .as_deref()
                .map(|h| shown(h, MAX_HINT))
                .filter(|h| !h.is_empty()),
            kind: "custom".to_owned(),
            source: Some(source.clone()),
            run,
            why,
        });
    }
    out.truncate(MAX_ENTRIES);
    // At most `MAX_LIST_BYTES` as sent: the last ones go first.
    while serde_json::to_vec(&out).map_or(0, |v| v.len()) > MAX_LIST_BYTES {
        out.pop();
    }
    out
}

/// Whether command `name` runs through the agent (`run: agent`) for a session of `agent`.
pub fn runs_in_agent(agent: Agent, items: &[Item], name: &str) -> bool {
    offer(agent, items, true)
        .iter()
        .any(|c| c.name == name && c.run == "agent")
}

/// Claude Code's `initialize` answer (`response.response`): its commands, each one's file
/// (and the directory it must be inside) looked up by `find` (the name and its source) for
/// whether the model may invoke it.
/// `None`: not an answer with a list of commands.
pub fn parse_claude(
    answer: &Value,
    find: impl Fn(&str, &str) -> Option<(PathBuf, PathBuf)>,
) -> Option<Vec<Item>> {
    let list = answer.get("commands")?.as_array()?;
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for c in list {
        let Some(name) = c.get("name").and_then(Value::as_str) else {
            continue;
        };
        if !valid_name(name) || name.starts_with("__") || !seen.insert(name.to_owned()) {
            continue;
        }
        let text = |k: &str| c.get(k).and_then(Value::as_str).unwrap_or_default();
        let mut description = text("description").to_owned();
        if let Some(end) = c.get("descriptionEnding").and_then(Value::as_str)
            && let Some(d) = description.strip_suffix(end)
        {
            description = d.to_owned();
        }
        let hint = Some(text("argumentHint").trim().to_owned()).filter(|h| !h.is_empty());
        let builtin = c.get("builtin").and_then(Value::as_bool) == Some(true);
        let source = c.get("source").and_then(Value::as_str);
        if builtin {
            // A workflow isn't a command the model runs.
            if source.is_some() {
                continue;
            }
            let menu = text("menuDescription");
            out.push(Item {
                name: name.to_owned(),
                description: if menu.is_empty() {
                    description
                } else {
                    menu.to_owned()
                },
                hint,
                source: None,
                user_only: false,
            });
            continue;
        }
        let source = match source {
            Some("workflow") => continue,
            Some(s) => s.to_owned(),
            // A plugin's command: `<plugin>:<name>`, described as `(<plugin>) …`.
            None => {
                let Some((plugin, _)) = name.split_once(':') else {
                    continue;
                };
                // denrei's own: they act on the connection the device uses.
                if plugin == "denrei" {
                    continue;
                }
                if let Some(d) = description.strip_prefix(&format!("({plugin}) ")) {
                    description = d.to_owned();
                }
                format!("plugin:{plugin}")
            }
        };
        let user_only = find(name, &source)
            .and_then(|(path, root)| front_matter(&path, &root))
            .is_some_and(|fm| fm.disable_model_invocation);
        out.push(Item {
            name: name.to_owned(),
            description,
            hint,
            source: Some(source),
            user_only,
        });
    }
    Some(out)
}

/// Claude Code's models in its `initialize` answer (`response.response.models`), for
/// `launch.models`: each one's full model id (`resolvedModel`), its name, and the effort
/// levels it takes among those denrei passes. Its `default` entry isn't a model of its own:
/// the model it resolves to is marked as the default. Older models it lists apart
/// (`overflow`) are left out. `None`: no list of models.
pub fn parse_claude_models(answer: &Value) -> Option<Vec<AgentModel>> {
    let list = answer.get("models")?.as_array()?;
    let mut out: Vec<AgentModel> = Vec::new();
    let mut default = None;
    for m in list {
        let text = |k: &str| m.get(k).and_then(Value::as_str);
        let Some(value) = text("value") else { continue };
        if value == "default" {
            default = default.or(text("resolvedModel"));
            continue;
        }
        // Past the cap, only the default is looked for.
        if out.len() >= super::models::MAX_MODELS
            || m.get("overflow").and_then(Value::as_bool) == Some(true)
        {
            continue;
        }
        let model = text("resolvedModel").unwrap_or(value);
        if !super::settings::valid_model(model) || out.iter().any(|o| o.model == model) {
            continue;
        }
        let name = text("displayName")
            .map(super::models::shown_name)
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| model.to_owned());
        let efforts: Vec<String> = m
            .get("supportedEffortLevels")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|e| super::settings::CLAUDE_EFFORTS.contains(e))
            .map(str::to_owned)
            .collect();
        out.push(AgentModel {
            model: model.to_owned(),
            name,
            default_effort: None,
            efforts,
            default: false,
        });
    }
    if let Some(m) = default.and_then(|d| out.iter_mut().find(|m| m.model == d)) {
        m.default = true;
    }
    Some(out)
}

/// Codex's `skills/list` result: its enabled skills, as custom commands. denrei's own are
/// left out. `None`: not a list of skills.
pub fn parse_codex(result: &Value) -> Option<Vec<Item>> {
    let groups: Vec<&Value> = match result.get("data").and_then(Value::as_array) {
        Some(d) => d.iter().collect(),
        None => vec![result],
    };
    let mut found = false;
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for g in groups {
        let Some(skills) = g.get("skills").and_then(Value::as_array) else {
            continue;
        };
        found = true;
        for s in skills {
            let text = |k: &str| s.get(k).and_then(Value::as_str);
            let Some(name) = text("name") else { continue };
            if s.get("enabled").and_then(Value::as_bool) == Some(false)
                || !valid_name(name)
                || !seen.insert(name.to_owned())
            {
                continue;
            }
            let plugin = text("pluginId").map(|p| p.split('@').next().unwrap_or(p));
            if plugin == Some("denrei") {
                continue;
            }
            let source = match plugin {
                Some(p) => format!("plugin:{p}"),
                None => text("scope").unwrap_or("user").to_owned(),
            };
            let description = s
                .pointer("/interface/shortDescription")
                .and_then(Value::as_str)
                .or_else(|| text("description"))
                .unwrap_or_default();
            out.push(Item {
                name: name.to_owned(),
                description: description.to_owned(),
                hint: None,
                source: Some(source),
                user_only: false,
            });
        }
    }
    found.then_some(out)
}

/// What a command's front matter says that matters here.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct FrontMatter {
    pub disable_model_invocation: bool,
}

/// The front matter of the Markdown file at `path` under directory `root`, if it has one
/// and is a regular file there (`open_under`); at most `MAX_FRONT_MATTER` bytes are read.
pub fn front_matter(path: &Path, root: &Path) -> Option<FrontMatter> {
    use std::io::Read;
    let file = open_under(root, path)?;
    let mut bytes = Vec::new();
    file.take(MAX_FRONT_MATTER).read_to_end(&mut bytes).ok()?;
    parse_front_matter(&String::from_utf8_lossy(&bytes))
}

/// Opens the regular file at `path` for reading, which must lie under directory `root`:
/// `root` is opened as it is, and each part of `path` after it, from the directory before
/// it, without following a link. So no link on the way, nor one swapped in meanwhile, leads
/// out of `root`. Opened without blocking, so a pipe in its place can't hold the read.
pub fn open_under(root: &Path, path: &Path) -> Option<std::fs::File> {
    open_under_with(root, path, 0)
}

/// Like `open_under`, for a root with no link on its way (a resolved directory): a link put
/// in its place isn't followed either.
pub fn open_under_strictly(root: &Path, path: &Path) -> Option<std::fs::File> {
    open_under_with(root, path, libc::O_NOFOLLOW)
}

fn open_under_with(root: &Path, path: &Path, root_flags: libc::c_int) -> Option<std::fs::File> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Component;
    let parts = path
        .strip_prefix(root)
        .ok()?
        .components()
        .map(|c| match c {
            Component::Normal(p) => CString::new(p.as_bytes()).ok(),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    let (last, dirs) = parts.split_last()?;
    let open = |dir: Option<&OwnedFd>, name: &std::ffi::CStr, flags: libc::c_int| {
        let flags = flags | libc::O_CLOEXEC | libc::O_NOCTTY;
        // SAFETY: `name` is a C string; the descriptor returned is owned here.
        let fd = unsafe {
            match dir {
                Some(d) => libc::openat(d.as_raw_fd(), name.as_ptr(), flags),
                None => libc::open(name.as_ptr(), flags),
            }
        };
        // SAFETY: a descriptor just opened, owned by nothing else.
        (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
    };
    let root = CString::new(root.as_os_str().as_bytes()).ok()?;
    let mut dir = open(None, &root, libc::O_RDONLY | libc::O_DIRECTORY | root_flags)?;
    for p in dirs {
        dir = open(
            Some(&dir),
            p,
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
        )?;
    }
    let fd = open(
        Some(&dir),
        last,
        libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW,
    )?;
    let file = std::fs::File::from(fd);
    file.metadata().ok()?.is_file().then_some(file)
}

/// The front matter at the start of `text` (between a first line `---` and the next line
/// `---` or `...`), read as YAML: `None` without one, or when it isn't YAML. Only the
/// parser's events are read, so no alias is expanded; a key's value counts only as a
/// scalar of the top-level mapping: a YAML true (`true`, `True`, `TRUE`) or the string
/// `true`.
pub fn parse_front_matter(text: &str) -> Option<FrontMatter> {
    use yaml_rust2::parser::{Event, Parser};
    use yaml_rust2::scanner::TScalarStyle;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.split_inclusive('\n');
    if lines.next()?.trim_end() != "---" {
        return None;
    }
    let mut yaml = String::new();
    let mut closed = false;
    for line in lines {
        if matches!(line.trim_end(), "---" | "...") {
            closed = true;
            break;
        }
        yaml.push_str(line);
    }
    if !closed {
        return None;
    }
    let mut fm = FrontMatter::default();
    let mut parser = Parser::new_from_str(&yaml);
    // Nesting: 1 inside the top-level mapping. `key`: at depth 1, whether the next node is a
    // key, and the key whose value comes next.
    let mut depth = 0usize;
    let mut expect_key = true;
    let mut key: Option<String> = None;
    loop {
        let (event, _) = parser.next_token().ok()?;
        let at_top = depth == 1;
        match event {
            Event::StreamEnd => break,
            Event::StreamStart | Event::DocumentStart | Event::DocumentEnd | Event::Nothing => {}
            Event::MappingStart(..) | Event::SequenceStart(..) => {
                if depth == 0 && !matches!(event, Event::MappingStart(..)) {
                    // Not a mapping: nothing to read.
                    return Some(fm);
                }
                // A node of the top-level mapping: a key (whose value then counts for
                // nothing), or a value.
                if at_top {
                    key = None;
                    expect_key = !expect_key;
                }
                depth += 1;
            }
            Event::MappingEnd | Event::SequenceEnd => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    // Only the first document.
                    break;
                }
            }
            Event::Scalar(value, style, ..) if at_top => {
                if expect_key {
                    key = Some(value);
                } else {
                    if key.as_deref() == Some("disable-model-invocation") {
                        // A YAML true, or the string `true`.
                        fm.disable_model_invocation = value == "true"
                            || (style == TScalarStyle::Plain
                                && matches!(value.as_str(), "True" | "TRUE"));
                    }
                    key = None;
                }
                expect_key = !expect_key;
            }
            Event::Alias(_) if at_top => {
                key = None;
                expect_key = !expect_key;
            }
            Event::Scalar(..) | Event::Alias(_) => {}
        }
    }
    Some(fm)
}

/// Where Claude Code's command or skill `name` of `source` is, for a session in `cwd`, and
/// the directory it must be inside (the project directory that holds the `.claude`, Claude
/// Code's configuration directory, the plugin's): `.claude/commands/<a>/<b>.md` (for `a:b`) or
/// `.claude/skills/<name>/SKILL.md` of the project (`cwd` or a directory above it), of the
/// user (`claude_config`), or of the plugin (its `installPath`). Synced skills aren't
/// looked up.
pub fn claude_file(
    cwd: &Path,
    claude_config: &Path,
    name: &str,
    source: &str,
) -> Option<(PathBuf, PathBuf)> {
    let in_dir = |root: &Path, base: &Path, name: &str| -> Option<(PathBuf, PathBuf)> {
        let parts: Vec<&str> = name.split(':').collect();
        if parts
            .iter()
            .any(|p| p.is_empty() || *p == "." || *p == ".." || p.contains('/'))
        {
            return None;
        }
        let (last, dirs) = parts.split_last()?;
        let mut command = base.join("commands");
        for p in dirs {
            command.push(p);
        }
        // `.md` after the whole name: `v1.2` is `v1.2.md`.
        command.push(format!("{last}.md"));
        if command.is_file() {
            return Some((command, root.to_owned()));
        }
        let skill = base.join("skills").join(name).join("SKILL.md");
        (parts.len() == 1 && skill.is_file()).then(|| (skill, root.to_owned()))
    };
    match source {
        "project" => cwd
            .ancestors()
            .find_map(|d| in_dir(d, &d.join(".claude"), name)),
        "user" => in_dir(claude_config, claude_config, name),
        s => {
            let plugin = s.strip_prefix("plugin:")?;
            let rest = name.strip_prefix(plugin)?.strip_prefix(':')?;
            plugin_dirs(claude_config, plugin)
                .iter()
                .find_map(|d| in_dir(d, d, rest))
        }
    }
}

/// The directories plugin `plugin` is installed in (`plugins/installed_plugins.json`).
fn plugin_dirs(claude_config: &Path, plugin: &str) -> Vec<PathBuf> {
    use std::io::Read;
    let path = claude_config.join("plugins").join("installed_plugins.json");
    // A regular file only, opened without blocking: a pipe in its place can't hold the read.
    let Some(file) = path.to_str().and_then(crate::util::open_regular) else {
        return Vec::new();
    };
    let mut text = String::new();
    if file.take(4 << 20).read_to_string(&mut text).is_err() {
        return Vec::new();
    }
    let Ok(v) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    let Some(plugins) = v.get("plugins").and_then(Value::as_object) else {
        return Vec::new();
    };
    plugins
        .iter()
        .filter(|(k, _)| k.split('@').next() == Some(plugin))
        .flat_map(|(_, list)| list.as_array().into_iter().flatten())
        .filter_map(|e| e.get("installPath").and_then(Value::as_str))
        .map(PathBuf::from)
        .collect()
}

/// Whether the read a request asked for is still wanted: asked once it may start, after
/// its waits, and while the agent runs.
pub type Wanted = Arc<dyn Fn() -> bool + Send + Sync>;

/// What a read no longer wanted ends with. It isn't a failure: nothing is kept of it.
pub const WITHDRAWN: &str = "withdrawn";

/// Reads the list of `agent`'s commands in a directory, while `Wanted` says so.
pub type ListFetch = Arc<
    dyn Fn(Agent, String, Wanted) -> Pin<Box<dyn Future<Output = Result<Vec<Item>, String>> + Send>>
        + Send
        + Sync,
>;

struct Cached {
    listed: Option<Arc<Listed>>,
    /// When it was last read, and whether that worked.
    read: (Instant, bool),
    /// When `listed` was read.
    ok_at: Option<Instant>,
}

/// The lists of commands, by agent and directory, as last read. Shared by the engine, which
/// checks a command sent against them under its lock, and the requests that read them
/// again, which run off it.
pub struct Lists {
    fetch: ListFetch,
    state: Mutex<HashMap<(Agent, String), Cached>>,
    /// One read at a time: requests that come meanwhile wait for its result.
    reading: tokio::sync::Mutex<()>,
}

impl Lists {
    /// The lists the agents' commands `bins` names give.
    pub fn new(bins: Bins) -> Self {
        let bins = Arc::new(bins);
        Self::with_fetch(Arc::new(move |agent, cwd, wanted| {
            let bins = bins.clone();
            Box::pin(async move { read_list(&bins, agent, &cwd, wanted).await })
        }))
    }

    pub fn with_fetch(fetch: ListFetch) -> Self {
        Self {
            fetch,
            state: Mutex::default(),
            reading: tokio::sync::Mutex::new(()),
        }
    }

    /// No lists ever.
    pub fn none() -> Self {
        Self::with_fetch(Arc::new(|_, _, _| {
            Box::pin(async { Err("no list".to_owned()) })
        }))
    }

    /// Lists read just now: `items` for each agent and directory (tests).
    #[cfg(test)]
    pub fn with_items(lists: Vec<(Agent, &str, Vec<Item>)>) -> Self {
        let l = Self::none();
        {
            let mut st = l.state();
            for (agent, cwd, items) in lists {
                st.insert(
                    (agent, cwd.to_owned()),
                    Cached {
                        listed: Some(Arc::new(Listed { items, at: 1 })),
                        read: (Instant::now(), true),
                        ok_at: Some(Instant::now()),
                    },
                );
            }
        }
        l
    }

    fn state(&self) -> std::sync::MutexGuard<'_, HashMap<(Agent, String), Cached>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn fresh(&self, key: &(Agent, String)) -> bool {
        self.state()
            .get(key)
            .is_some_and(|c| c.read.0.elapsed() < if c.read.1 { FRESH } else { RETRY })
    }

    /// The list as last read, however old, without reading it again.
    pub fn cached(&self, agent: Agent, cwd: &str) -> Option<Arc<Listed>> {
        self.state()
            .get(&(agent, cwd.to_owned()))
            .and_then(|c| c.listed.clone())
    }

    /// The list, if it was read less than `FRESH` ago: what a command sent is checked
    /// against.
    pub fn usable(&self, agent: Agent, cwd: &str) -> Option<Arc<Listed>> {
        self.state()
            .get(&(agent, cwd.to_owned()))
            .filter(|c| c.ok_at.is_some_and(|at| at.elapsed() < FRESH))
            .and_then(|c| c.listed.clone())
    }

    /// The list, read again first if it is older than `FRESH` (or failed more than `RETRY`
    /// ago), within `LOOKUP_TIMEOUT` in all. A failed read keeps the list read before, if
    /// any. `wanted` (none: always) is asked again once the read may start, and while it
    /// runs: a read no longer wanted ends (`WITHDRAWN`), and changes nothing kept.
    pub async fn get(
        &self,
        agent: Agent,
        cwd: &str,
        wanted: Option<Wanted>,
    ) -> Result<Arc<Listed>, String> {
        let wanted = wanted.unwrap_or_else(|| Arc::new(|| true));
        match tokio::time::timeout(LOOKUP_TIMEOUT, self.get_unbounded(agent, cwd, wanted)).await {
            Ok(r) => r,
            Err(_) => self
                .cached(agent, cwd)
                .ok_or_else(|| "it took too long".to_owned()),
        }
    }

    async fn get_unbounded(
        &self,
        agent: Agent,
        cwd: &str,
        wanted: Wanted,
    ) -> Result<Arc<Listed>, String> {
        let key = (agent, cwd.to_owned());
        if self.fresh(&key) {
            return self
                .cached(agent, cwd)
                .ok_or_else(|| "it failed".to_owned());
        }
        let _reading = self.reading.lock().await;
        if self.fresh(&key) {
            return self
                .cached(agent, cwd)
                .ok_or_else(|| "it failed".to_owned());
        }
        if !wanted() {
            return Err(WITHDRAWN.to_owned());
        }
        let read = (self.fetch)(agent, cwd.to_owned(), wanted.clone()).await;
        // Checked again once the helper answered: the request may have gone meanwhile.
        if read.as_ref().is_err_and(|e| e == WITHDRAWN) || !wanted() {
            return Err(WITHDRAWN.to_owned());
        }
        let mut st = self.state();
        if st.len() >= MAX_CACHED && !st.contains_key(&key) {
            // The one read longest ago makes room.
            if let Some(old) = st
                .iter()
                .min_by_key(|(_, c)| c.read.0)
                .map(|(k, _)| k.clone())
            {
                st.remove(&old);
            }
        }
        let entry = st.entry(key).or_insert(Cached {
            listed: None,
            read: (Instant::now(), false),
            ok_at: None,
        });
        match read {
            Ok(items) => {
                let listed = Arc::new(Listed {
                    items,
                    at: crate::util::now_ms(),
                });
                entry.listed = Some(listed.clone());
                entry.read = (Instant::now(), true);
                entry.ok_at = Some(Instant::now());
                Ok(listed)
            }
            Err(why) => {
                tracing::warn!(agent = agent.as_str(), reason = %why, "the agent's commands couldn't be read");
                entry.read = (Instant::now(), false);
                entry.listed.clone().ok_or(why)
            }
        }
    }
}

/// Reads `agent`'s commands for a session in `cwd`, within `LIST_TIMEOUT` in all. The
/// directory is checked before the agent runs and again once its list is read.
async fn read_list(
    bins: &Bins,
    agent: Agent,
    cwd: &str,
    wanted: Wanted,
) -> Result<Vec<Item>, String> {
    let read = read_list_unbounded(bins, agent, cwd, wanted);
    let items = tokio::time::timeout(LIST_TIMEOUT, read)
        .await
        .unwrap_or_else(|_| Err("it took too long".to_owned()))?;
    if super::resolve_dir(cwd).as_deref() != Ok(cwd) {
        return Err("the session's directory changed".to_owned());
    }
    Ok(items)
}

async fn read_list_unbounded(
    bins: &Bins,
    agent: Agent,
    cwd: &str,
    wanted: Wanted,
) -> Result<Vec<Item>, String> {
    let unwanted = move || !wanted();
    let bin = bins
        .get(agent)
        .ok_or_else(|| format!("the {} command wasn't found", agent.as_str()))?;
    // Only the directory the session runs in, as it is: `-p` skips Claude Code's trust
    // dialog, so a directory the agent wasn't already run in is never read.
    if super::resolve_dir(cwd).as_deref() != Ok(cwd) {
        return Err("the session's directory changed".to_owned());
    }
    match agent {
        Agent::Claude => {
            let answer = claude_initialize(&bin, Path::new(cwd), Some(&unwanted)).await?;
            let (cwd, config) = (PathBuf::from(cwd), bins.claude_config.clone());
            tokio::task::spawn_blocking(move || {
                parse_claude(&answer, |name, source| {
                    claude_file(&cwd, &config, name, source)
                })
            })
            .await
            .ok()
            .flatten()
            .ok_or_else(|| "not a list of commands".to_owned())
        }
        Agent::Codex => {
            let result = codex_skills(&bin, cwd, Some(&unwanted)).await?;
            parse_codex(&result).ok_or_else(|| "not a list of skills".to_owned())
        }
    }
}

/// Claude Code's answer to `initialize` (`response.response`), from `claude -p` in `cwd`:
/// no model is called, no session is written, no hook fires and no MCP server starts.
/// `cancel` ends it (`WITHDRAWN`) before it starts or while it runs.
pub async fn claude_initialize(
    bin: &Path,
    cwd: &Path,
    cancel: Option<&(dyn Fn() -> bool + Send + Sync)>,
) -> Result<Value, String> {
    let args: Vec<String> = [
        "-p",
        "--no-session-persistence",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--strict-mcp-config",
        "--settings",
        NO_HOOKS,
    ]
    .map(str::to_owned)
    .to_vec();
    let request = json!({"type": "control_request", "request_id": "r1", "request": {"subtype": "initialize"}});
    let mut answer = None;
    run_lines(
        bin,
        &args,
        cwd,
        vec![request.to_string()],
        LIST_TIMEOUT,
        Some(&READ_SLOTS),
        cancel,
        |v| {
            let r = v.get("response");
            if v.get("type").and_then(Value::as_str) == Some("control_response")
                && r.and_then(|r| r.get("request_id")).and_then(Value::as_str) == Some("r1")
            {
                answer = r.and_then(|r| r.get("response")).cloned();
                return Flow::Done;
            }
            Flow::Next
        },
    )
    .await?;
    answer.ok_or_else(|| "claude didn't answer initialize".to_owned())
}

/// Codex's `skills/list` result for `cwd`, over a `codex app-server` of its own.
pub async fn codex_skills(
    bin: &Path,
    cwd: &str,
    cancel: Option<&(dyn Fn() -> bool + Send + Sync)>,
) -> Result<Value, String> {
    let client = json!({"name": "denrei", "version": env!("CARGO_PKG_VERSION")});
    let init = json!({"jsonrpc": "2.0", "id": 0, "method": "initialize",
        "params": {"clientInfo": client, "capabilities": null}});
    let mut result = None;
    let mut error = None;
    run_lines(
        bin,
        &["app-server".to_owned()],
        Path::new("/"),
        vec![init.to_string()],
        LIST_TIMEOUT,
        Some(&READ_SLOTS),
        cancel,
        |v| match v.get("id").and_then(Value::as_u64) {
            Some(0) => {
                if let Some(e) = v.get("error") {
                    error = Some(format!("initialize: {e}"));
                    return Flow::Done;
                }
                Flow::Send(vec![
                    json!({"jsonrpc": "2.0", "method": "initialized"}).to_string(),
                    json!({"jsonrpc": "2.0", "id": 1, "method": "skills/list",
                        "params": {"cwds": [cwd]}})
                    .to_string(),
                ])
            }
            Some(1) => {
                if let Some(e) = v.get("error") {
                    error = Some(format!("skills/list: {e}"));
                } else {
                    result = v.get("result").cloned();
                }
                Flow::Done
            }
            _ => Flow::Next,
        },
    )
    .await?;
    if let Some(e) = error {
        return Err(e);
    }
    result.ok_or_else(|| "codex app-server didn't answer skills/list".to_owned())
}

/// What `/context` or `/usage` says, from `claude -p`: `/context` of the session `resume`
/// names, on a fork of it that isn't written (in `cwd`, where its project is), `/usage` from
/// `/`. Neither calls a model, and nothing of the session changes.
pub async fn claude_report(
    bin: &Path,
    name: &str,
    resume: Option<&str>,
    cwd: &str,
) -> Result<String, Text> {
    let mut args: Vec<String> = [
        "-p",
        "--no-session-persistence",
        "--output-format",
        "json",
        "--strict-mcp-config",
        "--settings",
        NO_HOOKS,
    ]
    .map(str::to_owned)
    .to_vec();
    let dir = match resume {
        Some(uuid) => {
            if !super::is_uuid(uuid) {
                return Err(Text::session_not_uuid());
            }
            if super::resolve_dir(cwd).as_deref() != Ok(cwd) {
                return Err(Text::session_moved());
            }
            args.extend([
                "--resume".to_owned(),
                uuid.to_owned(),
                "--fork-session".to_owned(),
            ]);
            cwd
        }
        None => "/",
    };
    args.push(format!("/{name}"));
    let mut result: Option<Value> = None;
    let ran = run_lines(
        bin,
        &args,
        Path::new(dir),
        Vec::new(),
        REPORT_TIMEOUT,
        Some(&READ_SLOTS),
        None,
        |v| {
            if v.get("type").and_then(Value::as_str) == Some("result") {
                result = Some(v);
            }
            Flow::Next
        },
    )
    .await;
    report_result(result, ran)
}

/// What `/btw` asks the model: the question, as a side question about the conversation.
/// It starts with a word, so it is never read as a slash command or an option.
fn side_question(question: &str) -> String {
    format!(
        "A side question about this conversation. Answer it briefly from what you already \
         know, without tools; the conversation goes on afterwards as before:\n\n{}",
        question.trim()
    )
}

/// `/btw <question>`: the answer of `claude -p` on a fork of the session `uuid` names that
/// isn't written (in `cwd`, where its project is), with no tools, no hook and no MCP server.
/// It calls the model; nothing of the session changes, so it can run while a turn runs.
pub async fn claude_ask(bin: &Path, uuid: &str, cwd: &str, question: &str) -> Result<String, Text> {
    if !super::is_uuid(uuid) {
        return Err(Text::session_not_uuid());
    }
    if super::resolve_dir(cwd).as_deref() != Ok(cwd) {
        return Err(Text::session_moved());
    }
    let args: Vec<String> = vec![
        "-p".to_owned(),
        "--no-session-persistence".to_owned(),
        "--output-format".to_owned(),
        "json".to_owned(),
        "--strict-mcp-config".to_owned(),
        "--settings".to_owned(),
        NO_HOOKS.to_owned(),
        // One value: `--tools` takes several, and would take the prompt for one.
        "--tools=".to_owned(),
        "--resume".to_owned(),
        uuid.to_owned(),
        "--fork-session".to_owned(),
        side_question(question),
    ];
    let mut result: Option<Value> = None;
    let ran = run_lines(
        bin,
        &args,
        Path::new(cwd),
        Vec::new(),
        ASK_TIMEOUT,
        Some(&ASK_SLOTS),
        None,
        |v| {
            if v.get("type").and_then(Value::as_str) == Some("result") {
                result = Some(v);
            }
            Flow::Next
        },
    )
    .await;
    report_result(result, ran)
}

/// The text of a `claude -p` result, or why there is none.
fn report_result(result: Option<Value>, ran: Result<Ran, String>) -> Result<String, Text> {
    let ran = ran.map_err(Text::plain)?;
    let Some(r) = result else {
        return Err(ran.err.map(Text::plain).unwrap_or_else(|| {
            if ran.ok {
                Text::nothing_said()
            } else {
                Text::it_failed()
            }
        }));
    };
    let text = r.get("result").and_then(Value::as_str).unwrap_or_default();
    if r.get("is_error").and_then(Value::as_bool) == Some(true) || !ran.ok {
        let why = super::first_line(text).or(ran.err);
        return Err(why.map(Text::plain).unwrap_or_else(Text::it_failed));
    }
    if text.trim().is_empty() {
        return Err(Text::nothing_said());
    }
    Ok(text.to_owned())
}

/// The `-p` step of `/compact`: `claude -p --resume <uuid> <settings> "/compact <args>"` in
/// `cwd`, with no hook (the session's own `SessionStart` and `SessionEnd` would come while
/// it restarts) and no MCP server. The caller holds one of `COMPACT_SLOTS`; `cancel` says
/// the restart was withdrawn, which ends it. Compacted only if Claude Code said so (a
/// `compact_boundary`) and its run then ended well for this session; the token counts
/// before and after, when it gave them.
pub async fn claude_compact(
    bin: &Path,
    uuid: &str,
    cwd: &str,
    settings: &denrei_proto::LaunchSettings,
    args: &str,
    cancel: &(dyn Fn() -> bool + Send + Sync),
) -> Result<Option<(u64, u64)>, Text> {
    if !super::is_uuid(uuid) {
        return Err(Text::session_not_uuid());
    }
    let mut argv: Vec<String> = [
        "-p",
        "--resume",
        uuid,
        "--output-format",
        "stream-json",
        "--verbose",
        "--strict-mcp-config",
    ]
    .map(str::to_owned)
    .to_vec();
    argv.extend(super::settings::claude_args(settings));
    argv.extend(["--settings".to_owned(), NO_HOOKS.to_owned()]);
    argv.push(command_text(Agent::Claude, "compact", args));
    let mut counts: Option<Option<(u64, u64)>> = None;
    let mut result: Option<Value> = None;
    let ran = run_lines(
        bin,
        &argv,
        Path::new(cwd),
        Vec::new(),
        COMPACT_TIMEOUT,
        None,
        Some(cancel),
        |v| {
            let kind = v.get("type").and_then(Value::as_str);
            if kind == Some("system")
                && v.get("subtype").and_then(Value::as_str) == Some("compact_boundary")
            {
                let n = |k: &str| {
                    v.pointer(&format!("/compact_metadata/{k}"))
                        .and_then(Value::as_u64)
                };
                counts = Some(n("pre_tokens").zip(n("post_tokens")));
            } else if kind == Some("result") {
                result = Some(v);
            }
            Flow::Next
        },
    )
    .await;
    let finished = result.as_ref().is_some_and(|r| {
        r.get("is_error").and_then(Value::as_bool) != Some(true)
            && r.get("subtype").and_then(Value::as_str) == Some("success")
            && r.get("session_id")
                .and_then(Value::as_str)
                .is_some_and(|id| id.eq_ignore_ascii_case(uuid))
    });
    match (counts, &ran) {
        (Some(c), Ok(r)) if r.ok && finished => Ok(c),
        // Ended before it finished: whatever it wrote isn't taken as a compaction.
        (Some(_), _) => Err(match ran {
            Err(why) => Text::plain(why),
            Ok(r) => r.err.map(Text::plain).unwrap_or_else(Text::it_failed),
        }),
        // Not compacted: what Claude Code said instead (`Not enough messages to compact.`).
        (None, _) => Err(report_result(result, ran)
            .err()
            .unwrap_or_else(|| Text::plain("it didn't compact"))),
    }
}

/// What `run_lines` does after a line of output.
pub enum Flow {
    Next,
    /// Writes these lines to the command's input, then reads on.
    Send(Vec<String>),
    /// Done: the command is ended.
    Done,
}

/// How a command `run_lines` ran ended.
pub struct Ran {
    /// It exited 0, or was ended once done.
    pub ok: bool,
    /// The last line of its error output, if it failed.
    pub err: Option<String>,
}

/// How often `run_lines` asks whether it was cancelled.
const CANCEL_POLL: Duration = Duration::from_millis(500);

/// Runs `<bin> <args>` in `cwd` within `limit`, once one of `slots` is free (`None`: the
/// caller holds a place), the wait included: writes `input` (lines) to it, and hands
/// `on_line` each line of its output that is JSON. Its input stays open until `on_line` is
/// done or the command exits. It runs in a process group of its own. However it ends (its
/// own exit, `on_line` done, the time limit, or `cancel` saying so), the group is killed
/// once its output and error output are closed or given up on, and only then is the
/// command reaped: nothing it started outlives it, and nothing is left reading.
#[allow(clippy::too_many_arguments)]
pub async fn run_lines(
    bin: &Path,
    args: &[String],
    cwd: &Path,
    input: Vec<String>,
    limit: Duration,
    slots: Option<&'static tokio::sync::Semaphore>,
    cancel: Option<&(dyn Fn() -> bool + Send + Sync)>,
    mut on_line: impl FnMut(Value) -> Flow,
) -> Result<Ran, String> {
    let deadline = Instant::now() + limit;
    let _slot = match slots {
        Some(s) => Some(
            tokio::time::timeout_at(deadline, s.acquire())
                .await
                .map_err(|_| "it took too long".to_owned())?
                .map_err(|_| "closed".to_owned())?,
        ),
        None => None,
    };
    if cancel.is_some_and(|c| c()) {
        return Err(WITHDRAWN.to_owned());
    }
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    crate::paths::user_umask(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    // Armed until the child is reaped: dropped before it (on any early return), it kills
    // the group while its leader still names it.
    let mut group = super::models::Group(child.id().and_then(|p| i32::try_from(p).ok()));
    let mut stdin = child.stdin.take();
    let mut err_reader = child
        .stderr
        .take()
        .map(|e| tokio::spawn(async move { super::read_capped(e, true).await }));
    let write = |stdin: &mut Option<tokio::process::ChildStdin>, lines: Vec<String>| {
        let mut data = Vec::new();
        for l in lines {
            data.extend_from_slice(l.as_bytes());
            data.push(b'\n');
        }
        let pipe = stdin.take();
        async move {
            let mut pipe = pipe?;
            pipe.write_all(&data).await.ok()?;
            pipe.flush().await.ok()?;
            Some(pipe)
        }
    };
    if !input.is_empty() {
        stdin = write(&mut stdin, input).await;
    } else {
        stdin = None;
    }
    // Why it was ended early, if it was.
    let mut ended: Option<&'static str> = None;
    let mut done = false;
    if let Some(out) = child.stdout.take() {
        let mut out = tokio::io::BufReader::new(out);
        let mut poll = tokio::time::interval(CANCEL_POLL);
        // What is read of a line stays in it across a tick of `poll`.
        let mut line = Line::default();
        loop {
            let read = tokio::select! {
                r = read_line(&mut out, &mut line) => r,
                () = tokio::time::sleep_until(deadline) => {
                    ended = Some("it took too long");
                    break;
                }
                _ = poll.tick() => {
                    if cancel.is_some_and(|c| c()) {
                        ended = Some(WITHDRAWN);
                        break;
                    }
                    continue;
                }
            };
            let text = std::mem::take(&mut line).text;
            match read {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let Ok(v) = serde_json::from_slice::<Value>(&text) else {
                continue;
            };
            match on_line(v) {
                Flow::Next => {}
                Flow::Send(lines) => stdin = write(&mut stdin, lines).await,
                Flow::Done => {
                    done = true;
                    break;
                }
            }
        }
    }
    drop(stdin);
    // Its error output closes when everything that holds it has exited; what doesn't by the
    // deadline is ended with the group.
    let mut err = Vec::new();
    if ended.is_none()
        && !done
        && let Some(mut reader) = err_reader.take()
    {
        let mut poll = tokio::time::interval(CANCEL_POLL);
        loop {
            tokio::select! {
                r = &mut reader => {
                    err = r.unwrap_or_default();
                    break;
                }
                () = tokio::time::sleep_until(deadline) => {
                    ended = Some("it took too long");
                    err_reader = Some(reader);
                    break;
                }
                _ = poll.tick() => {
                    if cancel.is_some_and(|c| c()) {
                        ended = Some(WITHDRAWN);
                        err_reader = Some(reader);
                        break;
                    }
                }
            }
        }
    }
    // Its outputs closed by themselves: it is given `EXIT_GRACE` to exit by itself too, as
    // it is about to. Seen without reaping it, so its group can still be named.
    if ended.is_none()
        && !done
        && let Some(pid) = group.0
    {
        let by = deadline.min(Instant::now() + EXIT_GRACE);
        let mut poll = tokio::time::interval(EXIT_POLL);
        loop {
            if exited(pid) {
                break;
            }
            if Instant::now() >= by {
                ended = Some("it took too long");
                break;
            }
            if cancel.is_some_and(|c| c()) {
                ended = Some(WITHDRAWN);
                break;
            }
            poll.tick().await;
        }
    }
    // The group goes, whatever is left of it, while its leader (exited or not) is unreaped
    // and still names it; then the leader is reaped, and the reader joined.
    if let Some(pgid) = group.0 {
        // SAFETY: killpg only sends a signal; the leader isn't reaped yet.
        unsafe {
            libc::killpg(pgid, libc::SIGKILL);
        }
    }
    let status = child.wait().await;
    group.0 = None;
    if let Some(reader) = err_reader {
        reader.abort();
        let _ = reader.await;
    }
    if let Some(why) = ended {
        return Err(why.to_owned());
    }
    if done {
        return Ok(Ran {
            ok: true,
            err: None,
        });
    }
    let status = status.map_err(|e| e.to_string())?;
    let err = super::last_line(&String::from_utf8_lossy(&err));
    Ok(Ran {
        ok: status.success(),
        err: (!status.success()).then_some(err).flatten(),
    })
}

/// How long a command whose outputs closed has to exit by itself.
const EXIT_GRACE: Duration = Duration::from_secs(5);
const EXIT_POLL: Duration = Duration::from_millis(20);

/// Whether child `pid`, not yet reaped, has exited. It is left to be reaped.
fn exited(pid: i32) -> bool {
    // SAFETY: a zeroed siginfo_t is a valid value for waitid to fill.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    // SAFETY: with WNOWAIT, waitid only reads the child's state; it stays waitable.
    let r = unsafe {
        libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    #[cfg(target_os = "macos")]
    let pid_seen = info.si_pid;
    // SAFETY: waitid filled the fields of a child's state, or left them zero.
    #[cfg(not(target_os = "macos"))]
    let pid_seen = unsafe { info.si_pid() };
    r == 0 && pid_seen != 0
}

/// A line being read: what `read_line` has read of it so far, kept when a read of it is
/// cancelled.
#[derive(Default)]
struct Line {
    text: Vec<u8>,
    /// Longer than `MAX_LINE`: `text` stays empty.
    long: bool,
    read: usize,
}

/// Reads the rest of a line into `line` (without its end): the line's length read, 0 at
/// the end of the output. A line longer than `MAX_LINE` is read to its end but comes back
/// empty. Cancelled, it loses nothing: what it read stays in `line`, and a next call goes
/// on with it.
async fn read_line(
    r: &mut (impl tokio::io::AsyncBufRead + Unpin),
    line: &mut Line,
) -> std::io::Result<usize> {
    loop {
        let chunk = r.fill_buf().await?;
        if chunk.is_empty() {
            break;
        }
        let (part, end) = match chunk.iter().position(|b| *b == b'\n') {
            Some(i) => (&chunk[..i], Some(i + 1)),
            None => (chunk, None),
        };
        if !line.long && line.text.len() + part.len() <= MAX_LINE {
            line.text.extend_from_slice(part);
        } else {
            line.long = true;
            line.text.clear();
        }
        let used = end.unwrap_or(chunk.len());
        line.read += used;
        r.consume(used);
        if end.is_some() {
            break;
        }
    }
    Ok(line.read)
}

#[cfg(test)]
mod tests;
