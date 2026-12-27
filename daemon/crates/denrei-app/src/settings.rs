//! What an agent runs with: its model, effort and permission mode, as the pickers have them.
//!
//! The app keeps a [`Draft`] while its pickers are open, and hands it over with each question
//! ([`Ask`]): nothing of it is kept here.

use serde::{Deserialize, Serialize};
use serde_json::{Error, Value};

use crate::json::{Object, Read};
use crate::may::Mac;
use crate::text::{Text, say, tr};

const CLAUDE: &str = "claude";
const CODEX: &str = "codex";

/// What a launched session runs with: each one left out is the agent's own default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Choice {
    pub model: Option<String>,
    effort: Option<String>,
    mode: Option<String>,
}

impl Choice {
    pub fn of(o: &Object) -> Self {
        Self {
            model: o.string("model"),
            effort: o.string("effort"),
            mode: o.string("mode"),
        }
    }

    /// Adds them to a request for a launch.
    pub fn put_in(&self, request: &mut Value) {
        for (key, value) in [
            ("model", &self.model),
            ("effort", &self.effort),
            ("mode", &self.mode),
        ] {
            request[key] = value.clone().into();
        }
    }

    /// Without a value that isn't one.
    pub fn checked(o: &Object) -> Self {
        let is = |key: &str, valid: fn(&str) -> bool| {
            o.str(key).filter(|value| valid(value)).map(str::to_owned)
        };
        Self {
            model: is("model", valid_model),
            effort: is("effort", valid_effort),
            mode: is("mode", valid_mode),
        }
    }
}

/// Whether `s` is of 1 to `most` characters, each of them `rest`, and the first `first` too.
fn named(s: &str, most: usize, first: fn(u8) -> bool, rest: fn(u8) -> bool) -> bool {
    s.len() <= most && s.bytes().next().is_some_and(first) && s.bytes().all(rest)
}

fn valid_model(s: &str) -> bool {
    let of_name = |c: u8| c.is_ascii_alphanumeric() || b"._:[]-".contains(&c);
    named(s, 64, |c| c != b'-', of_name)
}

fn valid_effort(s: &str) -> bool {
    let of_name = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'-';
    named(s, 32, |c| c != b'-', of_name)
}

fn valid_mode(s: &str) -> bool {
    named(s, 32, |_| true, |c| c.is_ascii_alphabetic())
}

/// A model of an agent's catalog (docs/spec/05-protocol.md#models).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Model {
    model: String,
    name: String,
    #[serde(default)]
    default_effort: Option<String>,
    #[serde(default)]
    efforts: Vec<String>,
    /// The agent runs it when none is chosen, as far as its catalog says.
    #[serde(default)]
    default: bool,
    /// An earlier one, listed apart from those the agent recommends.
    #[serde(default)]
    older: bool,
}

impl Model {
    fn of(o: &Object) -> Option<Self> {
        let model = o.string("model").filter(|m| valid_model(m))?;
        let name = o.string("name").filter(|n| !n.trim().is_empty());
        let mut efforts = Vec::new();
        for effort in o.list("efforts").iter().filter_map(Value::as_str) {
            if valid_effort(effort) && !has(&efforts, effort) {
                efforts.push(effort.to_owned());
            }
        }
        Some(Self {
            name: name.unwrap_or_else(|| model.clone()),
            default_effort: o.string("default_effort").filter(|e| efforts.contains(e)),
            default: o.on("default"),
            older: o.on("older"),
            model,
            efforts,
        })
    }
}

fn has(list: &[String], one: &str) -> bool {
    list.iter().any(|s| s == one)
}

/// What the Mac said it takes for an agent (`launch.models`).
#[derive(PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Catalog {
    models: Vec<Model>,
    modes: Vec<String>,
}

fn catalog(agent: &str, data: &Object) -> Catalog {
    let mut models: Vec<Model> = Vec::new();
    for mut model in data.objects("models").filter_map(Model::of) {
        if models.iter().any(|m| m.model == model.model) {
            continue;
        }
        // Only the first is the default.
        model.default &= !models.iter().any(|m| m.default);
        models.push(model);
    }
    let mut modes = Vec::new();
    if data.get("permission_modes").is_some_and(Value::is_array) {
        let listed = data.list("permission_modes").iter();
        for mode in listed.filter_map(Value::as_str).filter(|m| valid_mode(m)) {
            if mode != BYPASS && !has(&modes, mode) {
                modes.push(mode.to_owned());
            }
        }
    } else {
        modes = modes_of(agent);
    }
    Catalog { models, modes }
}

/// The entry of `models` that the model a reply came from is: the agent may name it without what
/// the catalog's id has around it (`[1m]`, a cloud provider's prefix).
fn of_replying<'a>(id: &str, models: &'a [Model]) -> Option<&'a Model> {
    fn bare(id: &str) -> &str {
        id.split('[').next().unwrap_or(id)
    }
    let after_dot = format!(".{}", bare(id));
    let find = |is: &dyn Fn(&str) -> bool| models.iter().find(|m| is(&m.model));
    find(&|m| m == id)
        .or_else(|| find(&|m| bare(m) == bare(id)))
        .or_else(|| find(&|m| bare(m).ends_with(&after_dot)))
}

fn name_of_replying(id: &str, models: &[Model]) -> String {
    of_replying(id, models)
        .map(|m| m.name.clone())
        .or_else(|| claude_name(id))
        .unwrap_or_else(|| id.to_owned())
}

/// "Opus 5.6" for `claude-opus-5-6`, whatever surrounds it.
fn claude_name(id: &str) -> Option<String> {
    /// One or two digits, the longer first.
    fn number(s: &str) -> impl Iterator<Item = (&str, &str)> {
        let digits = s.bytes().take(2).take_while(u8::is_ascii_digit).count();
        (1..=digits).rev().map(|n| s.split_at(n))
    }
    fn ends(s: &str) -> bool {
        s.is_empty() || s.starts_with(['-', '@', ':', '['])
    }
    let starts = id.match_indices("claude-").map(|(i, _)| i);
    for at in starts.filter(|&i| i == 0 || id.as_bytes()[i - 1] == b'.') {
        let rest = &id[at + "claude-".len()..];
        let Some((family, rest)) = rest.split_once('-') else {
            continue;
        };
        let Some(first) = family.chars().next() else {
            continue;
        };
        if !family.bytes().all(|c| c.is_ascii_lowercase()) {
            continue;
        }
        let family = format!("{}{}", first.to_ascii_uppercase(), &family[1..]);
        for (major, rest) in number(rest) {
            let minor = rest.strip_prefix('-').into_iter().flat_map(number);
            if let Some((minor, _)) = minor.into_iter().find(|(_, rest)| ends(rest)) {
                return Some(format!("{family} {major}.{minor}"));
            }
            if ends(rest) {
                return Some(format!("{family} {major}"));
            }
        }
    }
    None
}

// Efforts and modes

/// The levels offered for a model the catalog doesn't have.
fn efforts_of(agent: &str) -> Vec<String> {
    let levels = if agent == CLAUDE {
        ["low", "medium", "high", "xhigh", "max"]
    } else {
        ["minimal", "low", "medium", "high", "xhigh"]
    };
    levels.map(str::to_owned).into()
}

fn effort_name(effort: &str) -> Text {
    tr(match effort {
        "none" => "None",
        "minimal" => "Minimal",
        "low" => "Low",
        "medium" => "Medium",
        "high" => "High",
        "xhigh" => "Extra High",
        "max" => "Max",
        "ultra" => "Ultra",
        "persistent" => "Persistent",
        _ => return Text::Plain(effort.to_owned()),
    })
}

/// Never offered.
const BYPASS: &str = "bypassPermissions";

/// The modes offered when the Mac doesn't list them.
fn modes_of(agent: &str) -> Vec<String> {
    let modes: &[&str] = if agent == CLAUDE {
        &["manual", "acceptEdits", "plan", "auto", "dontAsk"]
    } else {
        &[]
    };
    modes.iter().map(|&mode| mode.to_owned()).collect()
}

/// Those the Mac listed, or None: not asked yet.
fn modes_offered(agent: &str, listed: Option<&[String]>) -> Vec<String> {
    let mut offered = Vec::new();
    for mode in listed.map_or_else(|| modes_of(agent), <[_]>::to_vec) {
        if mode != BYPASS && !offered.contains(&mode) {
            offered.push(mode);
        }
    }
    offered
}

fn mode_name(mode: &str, agent: &str) -> Text {
    tr(match (agent, mode) {
        (CODEX, "manual") => "Ask for Approval",
        (CODEX, "auto") => "Auto-review",
        (_, "manual") => "Ask",
        (_, "acceptEdits") => "Accept Edits",
        (_, "auto") => "Auto",
        (_, "plan") => "Plan",
        (_, "dontAsk") => "Don't Ask",
        _ => return Text::Plain(mode.to_owned()),
    })
}

/// What it does, in a line. None is the agent's default, as set up on the Mac.
fn mode_about(mode: Option<&str>, agent: &str) -> Option<Text> {
    Some(tr(match (agent, mode) {
        (CLAUDE, None) => "As Claude Code is set up on the Mac.",
        (CODEX, None) => "As Codex is set up on the Mac.",
        (CODEX, Some("manual")) => {
            "Always asks before editing files outside the project or using the internet."
        }
        (CODEX, Some("auto")) => {
            "Codex's reviewer on the Mac decides on approvals, not this device."
        }
        (_, Some("manual")) => "Asks before edits and most commands.",
        (_, Some("acceptEdits")) => "Edits and deletes files in the project without asking.",
        (_, Some("plan")) => "Looks into it before editing, and proposes a plan.",
        (_, Some("auto")) => "Runs what it judges low-risk and blocks the rest; it rarely asks.",
        (_, Some("dontAsk")) => "Never asks: whatever isn't allowed beforehand is refused.",
        _ => return None,
    }))
}

/// Codex can't take a running session back to its default, so there only while it is that.
fn mode_default_offered(agent: &str, current: Option<&str>, running: bool) -> bool {
    agent == CLAUDE || !running || current.is_none()
}

/// One of a picker's rows. Without an id it is the default.
#[derive(Debug, PartialEq, Serialize)]
struct Pick {
    id: Option<String>,
    name: Text,
    #[serde(skip_serializing_if = "Option::is_none")]
    about: Option<Text>,
}

impl Pick {
    fn new(id: &str, name: Text) -> Self {
        Self {
            id: Some(id.to_owned()),
            name,
            about: None,
        }
    }

    fn mode(mode: Option<&str>, agent: &str, default: &Text) -> Self {
        Self {
            id: mode.map(str::to_owned),
            name: mode.map_or_else(|| default.clone(), |mode| mode_name(mode, agent)),
            about: mode_about(mode, agent),
        }
    }
}

// The pickers

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Picked {
    #[default]
    Standard,
    Named(String),
    /// Typed in.
    Other,
}

/// The settings of a launch, or of a launched session, as a form has them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Draft {
    agent: String,
    model: Picked,
    /// The model typed in, for [`Picked::Other`].
    typed: String,
    effort: Option<String>,
    mode: Option<String>,
    /// The modes the Mac listed; None: not asked yet.
    listed_modes: Option<Vec<String>>,
    /// What a running session has now; None for a launch.
    current: Option<Choice>,
    /// ...and what it runs with, chosen or not.
    runs: Choice,
    /// What the agent runs with when nothing is chosen; None when the Mac hasn't said, or can't.
    defaults: Option<Choice>,
    /// The Mac is still to say.
    awaits_defaults: bool,
    /// A past conversation goes on: with none chosen, in the model it last ran with (`runs`, as far
    /// as it is known), and for Codex with its effort.
    continues: bool,
    catalog: Vec<Model>,
    /// The model was picked or typed in here.
    edited: bool,
}

/// A change of a [`Draft`].
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Change {
    /// It begins with these.
    Begin(Choice),
    /// The model picked: an effort it doesn't take goes back to the default.
    Pick(Picked),
    Type(String),
    /// The catalog the Mac gave: a model the form began with is picked by its name then.
    Use(Vec<Model>),
    /// The running session's settings changed meanwhile: what wasn't changed here follows.
    Follow {
        now: Choice,
        before: Choice,
    },
}

/// What the pickers show of a [`Draft`], and what is sent.
#[derive(Serialize)]
struct Shown {
    /// What is chosen, else what runs then; the default only when that isn't known.
    model: Picked,
    effort: Option<String>,
    mode: Option<String>,
    /// Those the agent recommends, and the earlier ones it lists apart.
    models: Vec<Pick>,
    older: Vec<Pick>,
    efforts: Vec<Pick>,
    /// None but the default where the Mac lists none: then there is no picker of them.
    modes: Vec<Pick>,
    /// Codex can't take the session back to its default model or effort, and the Mac doesn't say
    /// what they are.
    no_way_back: bool,
    /// What is wrong with the model typed in.
    problem: Option<Text>,
    /// None while it can't be sent.
    settings: Option<Choice>,
    /// What of `settings` isn't the Mac's default.
    own: Choice,
    /// What isn't changed here, and is the session's to keep.
    kept: Vec<&'static str>,
    changed: bool,
    /// The settings in a line, one after the other.
    summary: Vec<Text>,
}

impl Draft {
    pub fn begin(agent: &str, with: Choice) -> Self {
        let mut draft = Self {
            agent: agent.to_owned(),
            ..<Self as Default>::default()
        };
        draft.change(Change::Begin(with));
        draft
    }

    /// Takes what is known of the Mac by now, for a launch in `path`.
    pub fn fit(&mut self, mac: &Mac, path: Option<&str>, continues: bool) {
        if let Some(catalog) = mac.catalog(&self.agent) {
            self.take(catalog);
            self.listed_modes = Some(catalog.modes.clone());
        }
        self.leave_to(mac, path);
        self.continues = continues;
    }

    /// What the conversation last ran with, chosen or not.
    pub fn ran_with(&mut self, runs: Choice) {
        self.runs = runs;
    }

    fn take(&mut self, catalog: &Catalog) {
        if catalog.models != self.catalog {
            self.change(Change::Use(catalog.models.clone()));
        }
    }

    /// What isn't chosen is the Mac's to say.
    fn leave_to(&mut self, mac: &Mac, path: Option<&str>) {
        self.defaults = mac.defaults(&self.agent, path).cloned();
        self.awaits_defaults = mac.awaits_defaults(&self.agent, path);
    }

    /// What of `settings`, launched with in `path`, isn't the Mac's default there: the next New
    /// Session starts from it.
    pub fn own(agent: &str, settings: Choice, mac: &Mac, path: &str) -> Choice {
        let mut draft = Self::begin(agent, settings);
        if let Some(catalog) = mac.catalog(agent) {
            draft.take(catalog);
        }
        draft.leave_to(mac, Some(path));
        draft.shown().own
    }

    fn pick_named(&mut self, model: Option<String>) {
        (self.model, self.typed) = match model {
            None => (Picked::Standard, String::new()),
            Some(m) if self.listed(&m).is_some() => (Picked::Named(m), String::new()),
            Some(m) => (Picked::Other, m),
        };
    }

    fn listed(&self, model: &str) -> Option<&Model> {
        self.catalog.iter().find(|m| m.model == model)
    }

    pub fn change(&mut self, change: Change) {
        match change {
            Change::Begin(with) => {
                self.pick_named(with.model);
                self.effort = with.effort;
                self.mode = with.mode;
            }
            Change::Pick(model) => self.pick(model),
            Change::Type(text) => {
                self.typed = text;
                self.edited = true;
            }
            Change::Use(catalog) => {
                self.catalog = catalog;
                let typed = self.typed.trim().to_owned();
                if !self.edited && self.model == Picked::Other && self.listed(&typed).is_some() {
                    self.model = Picked::Named(typed);
                    self.typed.clear();
                }
            }
            Change::Follow { now, before } => self.follow(now, &before),
        }
    }

    fn pick(&mut self, model: Picked) {
        if model == self.shown_model() {
            return;
        }
        let other = model == Picked::Other;
        self.model = model;
        self.edited = true;
        let offered = self.efforts_offered();
        let Some(effort) = &self.effort else { return };
        if other || offered.contains(effort) {
            return;
        }
        if self.effort_default_offered() {
            self.effort = None;
            return;
        }
        let own = if self.agent == CODEX && self.model == Picked::Standard {
            self.catalog.first().and_then(|m| m.default_effort.clone())
        } else {
            self.default_effort().map(str::to_owned)
        };
        if let Some(effort) = own.or_else(|| offered.into_iter().next()) {
            self.effort = Some(effort);
        }
    }

    fn follow(&mut self, now: Choice, before: &Choice) {
        if self.settings().as_ref() == Some(before) {
            self.change(Change::Begin(now.clone()));
            self.edited = false;
        } else {
            let kept = self.kept();
            if kept.contains(&"model") {
                self.pick_named(now.model.clone());
            }
            if kept.contains(&"effort") {
                self.effort.clone_from(&now.effort);
            }
            self.mode.clone_from(&now.mode);
        }
        self.current = Some(now);
    }

    /// What the running session has of `what`, if there is one and it has it.
    fn current(&self, what: fn(&Choice) -> &Option<String>) -> Option<&str> {
        self.current.as_ref().and_then(|c| what(c).as_deref())
    }

    fn default(&self, what: fn(&Choice) -> &Option<String>) -> Option<&str> {
        self.defaults.as_ref().and_then(|c| what(c).as_deref())
    }

    /// ...or what it runs with, when it has none chosen.
    fn unchosen(&self, what: fn(&Choice) -> &Option<String>) -> Option<&str> {
        let unchosen = self.current.is_some() && self.current(what).is_none();
        what(&self.runs).as_deref().filter(|_| unchosen)
    }

    /// `model` by its id in the catalog, if it is one of its models.
    fn by_id<'a>(&'a self, model: &'a str) -> &'a str {
        of_replying(model, &self.catalog).map_or(model, |m| &m.model)
    }

    /// The model that runs with none chosen: the running session's, or the Mac's default, by its id
    /// in the catalog. None when the Mac doesn't say.
    fn standard_model(&self) -> Option<&str> {
        let model = if self.continues {
            self.runs.model.as_deref()
        } else {
            self.unchosen(|c| &c.model).or(self.default(|c| &c.model))
        };
        model.map(|m| self.by_id(m))
    }

    /// The model the session has.
    fn current_model(&self) -> Option<&str> {
        self.current(|c| &c.model).or(self.standard_model())
    }

    /// The effort that runs with none chosen, with the model picked. None when it isn't known.
    fn standard_effort(&self) -> Option<&str> {
        let picked = self.resolved();
        if let Some(runs) = self.unchosen(|c| &c.effort)
            && picked == self.current_model()
        {
            return Some(runs);
        }
        if self.continues {
            if self.model != Picked::Standard && picked != self.standard_model() {
                return None;
            }
            return if self.agent == CODEX {
                self.runs.effort.as_deref()
            } else {
                self.default(|c| &c.effort)
            };
        }
        // The Mac's is of its default model, left to it: Codex keeps the effort it has with another.
        let default = self.default(|c| &c.model).map(|m| self.by_id(m));
        let is_default = self.model_default_offered()
            && picked.is_some()
            && picked == self.standard_model()
            && picked == default;
        self.default(|c| &c.effort).filter(|_| is_default)
    }

    /// The effort sent for a model other than the one that runs with none chosen, or than the
    /// session's, while none is chosen: the level that runs otherwise, if the model takes it, else
    /// the model's own. None when the Mac doesn't say.
    fn effort_for_model(&self) -> Option<String> {
        // Unchanged, the session's stays what it is, known or not.
        if self.current.is_some() && self.resolved() == self.current_model()
            || self.continues && self.model == Picked::Standard
        {
            return None;
        }
        let runs = if self.continues {
            self.runs.effort.as_deref()
        } else {
            self.unchosen(|c| &c.effort)
        };
        let level = runs.or(self.default(|c| &c.effort))?;
        let offered = self.efforts_offered();
        if has(&offered, level) {
            return Some(level.to_owned());
        }
        let own = self.default_effort().map(str::to_owned);
        own.or_else(|| offered.into_iter().next())
    }

    /// The permission mode that runs with none chosen. None when it isn't known, or is none Denrei
    /// has a name for.
    fn standard_mode(&self) -> Option<&str> {
        self.unchosen(|c| &c.mode).or(self.default(|c| &c.mode))
    }

    /// The id of the model picked: one chosen, or the one that runs with none.
    fn resolved(&self) -> Option<&str> {
        match &self.model {
            Picked::Standard => self.standard_model(),
            Picked::Named(name) => Some(name),
            Picked::Other => Some(self.typed.trim()),
        }
    }

    fn shown_model(&self) -> Picked {
        match (&self.model, self.standard_model()) {
            (Picked::Standard, Some(model)) => Picked::Named(model.to_owned()),
            (model, _) => model.clone(),
        }
    }

    fn shown_effort(&self) -> Option<String> {
        self.effort
            .clone()
            .or_else(|| self.standard_effort().map(str::to_owned))
            .or_else(|| self.effort_for_model())
    }

    fn shown_mode(&self) -> Option<&str> {
        self.mode.as_deref().or(self.standard_mode())
    }

    /// Codex can't take a running session back to its own default once one is set.
    fn model_default_offered(&self) -> bool {
        self.agent != CODEX || self.current(|c| &c.model).is_none()
    }

    fn effort_default_offered(&self) -> bool {
        self.agent != CODEX || self.current(|c| &c.effort).is_none()
    }

    /// Default, as the pickers name it: while the Mac is still to say what it is, "…".
    fn default_name(&self) -> Text {
        if self.awaits_defaults {
            Text::Plain("…".to_owned())
        } else {
            tr("Default")
        }
    }

    /// The catalog's entry of the model picked.
    fn entry(&self) -> Option<&Model> {
        self.listed(self.resolved()?)
    }

    fn efforts_offered(&self) -> Vec<String> {
        let entry = if self.model == Picked::Standard
            && self.standard_model().is_none()
            && self.agent == CODEX
        {
            self.catalog.first()
        } else {
            self.entry()
        };
        entry.map_or_else(|| efforts_of(&self.agent), |m| m.efforts.clone())
    }

    /// What the model picked runs with when none is chosen, as its catalog entry says.
    fn default_effort(&self) -> Option<&str> {
        self.entry()?.default_effort.as_deref()
    }

    fn model_name(&self, model: &str) -> String {
        if let Some(listed) = self.listed(model) {
            listed.name.clone()
        } else if self.standard_model() == Some(model) {
            name_of_replying(model, &self.catalog)
        } else {
            model.to_owned()
        }
    }

    /// The modes, with one set that isn't among those offered.
    fn modes(&self) -> Vec<String> {
        let mut modes = modes_offered(&self.agent, self.listed_modes.as_deref());
        // Without modes to offer (an older Mac's Codex), none is picked.
        let shown = if modes.is_empty() {
            self.mode.as_deref()
        } else {
            self.shown_mode()
        };
        if let Some(shown) = shown.filter(|shown| !has(&modes, shown)) {
            modes.push(shown.to_owned());
        }
        modes
    }

    /// What is sent. None while it can't be.
    pub fn settings(&self) -> Option<Choice> {
        let model = match &self.model {
            Picked::Standard => None,
            Picked::Named(name) => Some(&**name),
            Picked::Other => Some(self.typed.trim())
                .filter(|m| valid_model(m))
                .map(Some)?,
        };
        if model.is_none() && !self.model_default_offered() {
            return None;
        }
        let standard = self.standard_effort();
        let effort = self.effort.clone().or_else(|| match standard {
            None => self.effort_for_model(),
            Some(_) => None,
        });
        if effort.is_none() && !self.effort_default_offered() {
            return None;
        }
        // A model or an effort that is the default anyway stays the Mac's, unless it is what the
        // session has.
        let model = model.filter(|&m| {
            !(self.model_default_offered()
                && self.standard_model() == Some(m)
                && self.current(|c| &c.model) != Some(m))
        });
        let effort = effort.filter(|e| {
            !(self.effort_default_offered()
                && model.is_none()
                && standard == Some(e)
                && self.current(|c| &c.effort) != Some(e))
        });
        // A launch names the mode shown, so that it never runs in another.
        let mode = if self.current.is_none() && !self.modes().is_empty() {
            self.shown_mode()
        } else {
            self.mode.as_deref()
        };
        Some(Choice {
            model: model.map(str::to_owned),
            effort,
            mode: mode.map(str::to_owned),
        })
    }

    /// The mode always: it isn't shown with a running session's.
    fn kept(&self) -> Vec<&'static str> {
        let mut kept = vec!["mode"];
        if let (Some(settings), Some(current)) = (self.settings(), &self.current)
            && settings.model == current.model
        {
            kept.push("model");
            if settings.effort == current.effort {
                kept.push("effort");
            }
        }
        kept
    }

    fn summary(&self, settings: Option<&Choice>, modes: &[String]) -> Vec<Text> {
        if let (None, Some(current)) = (settings, &self.current) {
            return summary(current, &self.agent, &self.catalog);
        }
        let model = match self.shown_model() {
            Picked::Standard => None,
            Picked::Named(name) => Some(name),
            Picked::Other => Some(self.typed.trim().to_owned()).filter(|m| valid_model(m)),
        };
        let mode = self.shown_mode().filter(|_| !modes.is_empty());
        let parts: Vec<_> = [
            model.map(|m| Text::Plain(self.model_name(&m))),
            self.shown_effort().map(|e| effort_name(&e)),
            mode.map(|m| mode_name(m, &self.agent)),
        ]
        .into_iter()
        .flatten()
        .collect();
        if parts.is_empty() {
            vec![self.default_name()]
        } else {
            parts
        }
    }

    fn shown(&self) -> Shown {
        let default = |listed: bool| {
            listed.then(|| Pick {
                id: None,
                name: self.default_name(),
                about: None,
            })
        };
        let model = self.shown_model();
        let effort = self.shown_effort();
        let settings = self.settings();
        let modes = self.modes();
        let of = |older: bool| {
            let listed = self.catalog.iter().filter(move |m| m.older == older);
            listed.map(|m| Pick::new(&m.model, Text::Plain(m.name.clone())))
        };

        let mut models: Vec<_> =
            default(self.model_default_offered() && self.standard_model().is_none())
                .into_iter()
                .chain(of(false))
                .collect();
        if let Picked::Named(picked) = &model
            && self.listed(picked).is_none()
        {
            models.push(Pick::new(picked, Text::Plain(self.model_name(picked))));
        }

        let mut levels = self.efforts_offered();
        if let Some(effort) = effort.as_ref().filter(|e| !levels.contains(e)) {
            levels.push(effort.clone());
        }
        let default_effort = self
            .default_effort()
            .filter(|_| !self.effort_default_offered());
        let label = |effort: &str| {
            let name = effort_name(effort);
            if default_effort == Some(effort) {
                say("%@ (model default)", [name.into()])
            } else {
                name
            }
        };
        let effort_unsaid = effort.is_none()
            || self.default(|c| &c.effort).is_none() && self.standard_effort().is_none();
        let efforts = default(self.effort_default_offered() && effort_unsaid)
            .into_iter()
            .chain(levels.iter().map(|e| Pick::new(e, label(e))))
            .collect();

        let mode_default = mode_default_offered(
            &self.agent,
            self.current(|c| &c.mode),
            self.current.is_some(),
        ) && self.standard_mode().is_none();
        let pick_mode = |mode: Option<&str>| Pick::mode(mode, &self.agent, &self.default_name());
        let mut own = settings.clone().unwrap_or_default();
        if own.mode.as_deref() == self.standard_mode() {
            own.mode = None;
        }
        Shown {
            mode: self.shown_mode().map(str::to_owned),
            models,
            older: of(true).collect(),
            efforts,
            modes: mode_default
                .then(|| pick_mode(None))
                .into_iter()
                .chain(modes.iter().map(|m| pick_mode(Some(m))))
                .collect(),
            no_way_back: self.defaults.is_none()
                && !(self.model_default_offered() && self.effort_default_offered()),
            problem: (self.model == Picked::Other
                && !self.typed.trim().is_empty()
                && !valid_model(self.typed.trim()))
            .then(|| {
                tr("A model name is up to 64 letters, digits and . - _ : [ ], and doesn't start with -.")
            }),
            own,
            kept: self.kept(),
            changed: settings.is_some() && settings != self.current,
            summary: self.summary(settings.as_ref(), &modes),
            settings,
            model,
            effort,
        }
    }
}

/// `settings` in a line, one after the other.
fn summary(settings: &Choice, agent: &str, catalog: &[Model]) -> Vec<Text> {
    let name = |id: &String| {
        let listed = catalog.iter().find(|m| m.model == *id);
        Text::Plain(listed.map_or(id, |m| &m.name).clone())
    };
    let parts: Vec<_> = [
        settings.model.as_ref().map(name),
        settings.effort.as_deref().map(effort_name),
        settings.mode.as_deref().map(|m| mode_name(m, agent)),
    ]
    .into_iter()
    .flatten()
    .collect();
    if parts.is_empty() {
        vec![tr("Default")]
    } else {
        parts
    }
}

// Asked by the app

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Ask {
    /// What the Mac's answer to `launch.models` says.
    Catalog {
        agent: String,
        data: Object,
    },
    /// ...and the `defaults` of its answer to `launch.defaults`.
    Defaults(Object),
    /// What the pickers show of a draft.
    Shown(Draft),
    /// The draft after a change.
    Changed {
        draft: Draft,
        change: Change,
    },
    /// Settings in a line, one after the other.
    Summary {
        settings: Choice,
        agent: String,
        #[serde(default)]
        catalog: Vec<Model>,
    },
    /// The permission modes a running session can be switched to.
    Modes {
        agent: String,
        listed: Option<Vec<String>>,
        /// The one chosen, or the one it runs in with none.
        current: Option<String>,
        /// The Mac doesn't say which the default is.
        unsaid: bool,
    },
    Mode {
        agent: String,
        mode: Option<String>,
    },
    /// The model of a session and its effort, for the chip.
    Label {
        agent: String,
        settings: Choice,
        /// The model it runs with, as the agent names it.
        replying: Option<String>,
        /// ...and the effort.
        running: Option<String>,
        /// The conversation is open at the Mac, which has settings of its own.
        at_mac: bool,
        #[serde(default)]
        catalog: Vec<Model>,
    },
}

#[derive(Debug, PartialEq, Serialize)]
struct Label {
    name: Text,
    effort: Option<Text>,
}

/// The model set, by its catalog name; or with none set, or while the conversation is open at the
/// Mac, the one it runs with. An alias set (`opus`) shows as the model it stands for. Codex with
/// none set, on a Mac that doesn't say, runs its catalog's default or first. The effort is the one
/// set, the one it runs with, or the model's default one when known.
fn label(
    agent: &str,
    settings: &Choice,
    replying: Option<&str>,
    running: Option<String>,
    at_mac: bool,
    catalog: &[Model],
) -> Label {
    let model = settings.model.as_deref();
    let entry = match model {
        Some(model) => catalog.iter().find(|m| m.model == model),
        None if agent == CODEX => catalog.iter().find(|m| m.default).or(catalog.first()),
        None => None,
    };
    let effort = settings.effort.clone().or(running);
    if let Some(replying) = replying
        && (at_mac || model.is_none_or(|m| entry.is_none() && replying.contains(m)))
    {
        return Label {
            name: Text::Plain(name_of_replying(replying, catalog)),
            // Its effort at the Mac isn't known.
            effort: effort.filter(|_| !at_mac).map(|e| effort_name(&e)),
        };
    }
    let own = || entry?.default_effort.clone();
    Label {
        name: entry
            .map(|m| m.name.as_str())
            .or(model)
            .map_or_else(|| tr("Default"), |name| Text::Plain(name.to_owned())),
        effort: effort.or_else(own).map(|e| effort_name(&e)),
    }
}

pub(crate) fn ask(ask: Ask) -> Result<Value, Error> {
    match ask {
        Ask::Catalog { agent, data } => serde_json::to_value(catalog(&agent, &data)),
        Ask::Defaults(defaults) => serde_json::to_value(Choice::checked(&defaults)),
        Ask::Shown(draft) => serde_json::to_value(draft.shown()),
        Ask::Changed { mut draft, change } => {
            draft.change(change);
            serde_json::to_value(draft)
        }
        Ask::Summary {
            settings,
            agent,
            catalog,
        } => serde_json::to_value(summary(&settings, &agent, &catalog)),
        Ask::Modes {
            agent,
            listed,
            current,
            unsaid,
        } => {
            let current = current.as_deref();
            let mut modes = modes_offered(&agent, listed.as_deref());
            if let Some(current) = current.filter(|c| !has(&modes, c)) {
                modes.push(current.to_owned());
            }
            let default =
                (current.is_none() || unsaid) && mode_default_offered(&agent, current, true);
            let all = default.then_some(None).into_iter();
            let all = all.chain(modes.iter().map(|m| Some(&**m)));
            let picks: Vec<_> = all.map(|m| Pick::mode(m, &agent, &tr("Default"))).collect();
            serde_json::to_value(picks)
        }
        Ask::Label {
            agent,
            settings,
            replying,
            running,
            at_mac,
            catalog,
        } => serde_json::to_value(label(
            &agent,
            &settings,
            replying.as_deref(),
            running,
            at_mac,
            &catalog,
        )),
        Ask::Mode { agent, mode } => {
            serde_json::to_value(Pick::mode(mode.as_deref(), &agent, &tr("Default")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{claude_name, valid_effort, valid_mode, valid_model};

    #[test]
    fn a_claude_model_is_named_from_its_id() {
        let names = [
            ("claude-opus-5-6", Some("Opus 5.6")),
            ("claude-opus-5-6[1m]", Some("Opus 5.6")),
            ("us.anthropic.claude-haiku-5-5@20261001", Some("Haiku 5.5")),
            // A date isn't a version.
            ("claude-sonnet-4-20250514", Some("Sonnet 4")),
            ("claude-opus-10-12:0", Some("Opus 10.12")),
            ("myclaude-opus-5", None),
            ("claude-opus-456", None),
            ("claude-opus-5x", None),
            ("claude-opus", None),
            ("claude--5", None),
            ("claude-Opus-5", None),
            ("claude-é-5", None),
        ];
        for (id, name) in names {
            assert_eq!(claude_name(id).as_deref(), name, "{id}");
        }
    }

    #[test]
    fn a_name_the_mac_takes() {
        assert!(valid_model("claude-opus-5-6[1m]") && valid_model(&"a".repeat(64)));
        assert!(!valid_model("") && !valid_model("-a") && !valid_model(&"a".repeat(65)));
        assert!(!valid_model("a b") && !valid_model("é"));
        assert!(valid_effort("x_high-2") && !valid_effort("High") && !valid_effort("-low"));
        assert!(valid_mode("acceptEdits") && !valid_mode("a1") && !valid_mode(""));
    }
}
