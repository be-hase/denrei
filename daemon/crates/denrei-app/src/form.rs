//! New Session as it is filled in: what is listed, picked and written, and what becomes of what it
//! sends (docs/spec/07-ios-app.md#new-session). The app shows it, loads what it is told to, and has
//! the images.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};
use serde_json::{Error, Value, json};

use crate::Host;
use crate::json::{Object, Read};
use crate::launches::{Request, Settled, Unanswered, changed};
use crate::may::Mac;
use crate::new_id;
use crate::past::{Page, Past, PastList, hold, opens};
use crate::session::file_name;
use crate::settings::{Choice, Draft};
use crate::text::{Text, composed, same, tr};

/// A directory an agent was used in.
#[derive(Debug, Clone, PartialEq, Serialize)]
struct Candidate {
    name: String,
    path: String,
    last_used: i64,
    git: bool,
}

impl Candidate {
    fn of(o: &Object) -> Option<Self> {
        let path = o.string("path")?;
        Some(Self {
            name: o
                .string("name")
                .unwrap_or_else(|| file_name(&path).to_owned()),
            last_used: o.long("last_used").unwrap_or_default(),
            git: o.on("git"),
            path,
        })
    }
}

/// The directories one agent was used in, as the Mac's `launch.candidates` lists them.
#[derive(Deserialize)]
pub(crate) struct UsedIn {
    agent: String,
    #[serde(default)]
    data: Object,
}

/// How many directories New Session has in the form itself: the others are in a list of their own.
const FEW: usize = 3;

/// How many directories a Mac's page has.
const RECENT: usize = 5;

/// The directories agents were used in last, whichever it was, each once, with the agent.
pub(crate) fn recent(lists: &[UsedIn]) -> Vec<Value> {
    let mut all: Vec<(&str, Candidate)> = Vec::new();
    for list in lists {
        let of = list.data.objects("candidates").filter_map(Candidate::of);
        all.extend(of.map(|c| (list.agent.as_str(), c)));
    }
    all.sort_by_key(|(_, c)| std::cmp::Reverse(c.last_used));
    let mut kept: Vec<(&str, Candidate)> = Vec::new();
    for (agent, candidate) in all {
        if kept.len() < RECENT && !kept.iter().any(|(_, k)| same(&k.path, &candidate.path)) {
            kept.push((agent, candidate));
        }
    }
    kept.into_iter()
        .map(|(agent, candidate)| json!({"agent": agent, "directory": candidate}))
        .collect()
}

/// What the Mac does about a terminal there that has the conversation open.
#[derive(Default, Deserialize)]
pub(crate) struct TakeOver {
    hold: String,
    #[serde(default)]
    interrupt: bool,
    #[serde(default)]
    when_idle: bool,
}

impl TakeOver {
    /// It does nothing there: it is closed for this.
    pub fn of(hold: &str) -> Self {
        Self {
            hold: hold.to_owned(),
            ..Self::default()
        }
    }

    pub fn put_in(self, request: &mut Value) {
        request["hold"] = self.hold.into();
        request["interrupt"] = self.interrupt.into();
        request["when_idle"] = self.when_idle.into();
    }
}

/// What the app does with the images, in this order.
#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum ImageDo {
    /// These uploads of a request that is changed are the form's, if it has none.
    Keep(Vec<String>),
    /// These, by their own ids, were written with a launch that failed.
    Take(Vec<String>),
    /// The Mac no longer has these uploads: they are uploaded anew.
    Forget(Vec<String>),
    ForgetAll,
    /// They were sent, or go to the session's composer.
    HandOver,
}

/// The conversation of a request put back in the form, to pick again with its directory.
struct Again {
    agent: String,
    candidate: Candidate,
    past: Past,
}

/// A request on its way to the Mac.
pub(crate) struct Going {
    form: u64,
    attempt: Unanswered,
    /// The one it was sent in place of.
    previous: Option<Unanswered>,
    /// The form was a change of that one.
    editing: bool,
}

#[derive(Default)]
pub(crate) struct Form {
    /// Which of the forms opened so far it is.
    n: u64,
    agent: String,
    query: String,
    candidates: Vec<Candidate>,
    /// The first of the agent's directories, whatever is searched for: one more than the form
    /// shows. `None` until the Mac listed them.
    latest: Option<Vec<Candidate>>,
    cursor: Option<String>,
    loading: bool,
    load_error: Option<Text>,
    /// The Mac's list changed under the cursor, so it is loaded again from the start.
    reloaded: Option<Text>,
    /// Counts the lists asked for: a page that comes back for an older one is dropped.
    generation: u64,
    selected: Option<Candidate>,
    /// Worktree as chosen for each agent and directory.
    worktrees: HashMap<(String, String), bool>,
    prompt: String,
    /// What each agent was last launched with, and what is set here for it.
    remembered: HashMap<String, Choice>,
    drafts: HashMap<String, Draft>,
    /// The conversation picked to go on with. None: a new one.
    picked: Option<Past>,
    past: PastList,
    again: Option<Again>,
    /// The unanswered launch is being changed. It stays kept until another request is sent.
    editing: bool,
    launching: bool,
    /// What is being launched wasn't sent before: there is no answer to miss yet.
    first: bool,
    /// The uploads for the launch were asked for again.
    again_uploaded: bool,
    /// What the conversation picked does at the Mac, while what becomes of that is asked.
    asking: Option<Object>,
    error: Option<Text>,
    /// The launch the Mac took: its screen opens in place of the form.
    launched: Option<String>,
    images: Vec<ImageDo>,
    shown: HashMap<&'static str, Value>,
}

/// What changed in it.
#[derive(Serialize)]
pub(crate) struct FormChanges {
    n: u64,
    set: BTreeMap<&'static str, Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    images: Vec<ImageDo>,
}

/// Something done in New Session, or come of it.
#[derive(Deserialize)]
pub(crate) struct FormCall {
    /// The form it is about. What came of a launch counts when that is closed, too.
    #[serde(default)]
    n: u64,
    /// The images it has, by their own ids.
    #[serde(default)]
    images: Vec<String>,
    #[serde(rename = "do")]
    what: FormDo,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum FormDo {
    Open {
        agent: String,
        remembered: HashMap<String, Choice>,
    },
    /// Given up, not only closed by the lock. The answer: the uploads that stay on the Mac, as a
    /// request that may be sent again has them.
    Cancel {},

    Agent(String),
    Search(String),
    Directory(String),
    /// One picked elsewhere, with its agent: it needn't be listed yet.
    Place {
        agent: String,
        directory: Object,
    },
    Conversation(Option<String>),
    Worktree(bool),
    Write(String),
    Settings(Box<Draft>),
    /// The unanswered request is changed, or sent as it was.
    Change {},
    AsItWas {},

    /// The list from the start.
    Reload {},
    /// The Mac is connected again.
    Connected {},
    /// What to ask the Mac for, with `more` the next page.
    Load {
        more: bool,
    },
    Listed {
        asked: u64,
        #[serde(default)]
        data: Object,
    },
    NotListed {
        asked: u64,
        more: bool,
        code: String,
        why: Text,
    },
    LoadOver {
        asked: u64,
    },
    /// The same for the past conversations.
    History {
        more: bool,
    },
    HistoryListed {
        asked: u64,
        agent: String,
        #[serde(default)]
        data: Object,
    },
    HistoryNotListed {
        asked: u64,
        code: String,
        why: Text,
    },
    HistoryOver {
        asked: u64,
    },

    /// Launch was tapped, or it was chosen what becomes of the terminal at the Mac. The answer: a
    /// `request` to [`FormDo::Send`] once its images are uploaded, or one to `send` as it is.
    Launch {
        take_over: Option<TakeOver>,
    },
    /// ...or not to.
    NotTaken {},
    /// The request can't be sent.
    Unsendable {
        why: Text,
    },
    /// Its images are uploaded now.
    Upload {},
    /// The answer: whether to upload them anew.
    Uploaded {
        ids: Vec<String>,
    },
    /// `why`: None when an image says so itself.
    NotUploaded {
        why: Option<Text>,
    },
    Send {
        request: Request,
    },
    /// The Mac took it.
    Taken {
        command: String,
        launch: String,
    },
    /// The Mac refused it. The answer: the conversation to list again before [`FormDo::Over`].
    Refused {
        command: String,
        /// Empty when the Mac names none.
        #[serde(default)]
        code: String,
        why: Text,
        /// The Codex app has the conversation.
        in_app: bool,
    },
    Over {
        /// What it named is gone: the list as it is now.
        gone: bool,
    },
    /// No answer came. `handed`: the channel took it, so the Mac may have it.
    Lost {
        command: String,
        handed: bool,
        why: Text,
    },
    /// A late answer is there to be shown.
    Settled {},
    /// The refusal, or what went wrong, was read.
    Read {},
}

impl FormDo {
    fn is_about_launches(&self) -> bool {
        matches!(
            self,
            Self::Cancel {}
                | Self::Launch { .. }
                | Self::Send { .. }
                | Self::Taken { .. }
                | Self::Refused { .. }
                | Self::Lost { .. }
                | Self::Settled {}
                | Self::Read {}
        )
    }
}

/// An agent and a directory, as what is chosen for the two is kept by.
fn at(agent: &str, path: &str) -> (String, String) {
    (agent.to_owned(), composed(path).into_owned())
}

impl Form {
    fn draft(&self, mac: &Mac) -> Draft {
        let set = self.drafts.get(&self.agent).cloned();
        let mut draft = set.unwrap_or_else(|| {
            let last = self.remembered.get(&self.agent).cloned();
            Draft::begin(&self.agent, last.unwrap_or_default())
        });
        let path = self.selected.as_ref().map(|c| &*c.path);
        // What a past conversation last ran with isn't known here.
        draft.fit(mac, path, self.picked.is_some());
        draft
    }

    fn worktree(&self) -> bool {
        self.selected
            .as_ref()
            .is_some_and(|c| c.git && self.worktrees.get(&at(&self.agent, &c.path)) == Some(&true))
    }

    /// What has the conversation picked at the Mac.
    fn mac(&self) -> Option<&Object> {
        self.picked.as_ref()?.mac.as_ref()
    }

    fn view(&self, mac: &Mac, unanswered: bool) -> [(&'static str, Value); 28] {
        let resending = unanswered && !self.editing;
        let draft = self.draft(mac);
        let resumes = mac.resumes(&self.agent) && !self.past.unsupported;
        let able = resending || self.selected.is_some() && draft.settings().is_some();
        let (few, further) = self.few();
        [
            ("agent", json!(self.agent)),
            ("query", json!(self.query)),
            ("candidates", json!(self.candidates)),
            ("more", self.cursor.is_some().into()),
            ("loading", self.loading.into()),
            ("load_error", json!(self.load_error)),
            ("reloaded", json!(self.reloaded)),
            ("generation", self.generation.into()),
            ("selected", json!(self.selected)),
            ("apart", json!(self.apart())),
            ("few", json!(few)),
            ("further", further.into()),
            ("known", self.latest.is_some().into()),
            ("worktree", self.worktree().into()),
            ("prompt", json!(self.prompt)),
            ("draft", json!(draft)),
            ("picked", json!(self.picked)),
            ("past", json!(self.past.shown)),
            (
                "shows_history",
                (self.selected.is_some() && (self.picked.is_some() || resumes)).into(),
            ),
            // For a conversation the Mac has open: it is only read here.
            (
                "opens",
                (!resending && self.mac().is_some_and(opens)).into(),
            ),
            ("ready", (mac.online && able).into()),
            // Launch sends the unanswered request again: its choices can't change.
            ("locked", (self.launching || resending).into()),
            ("editing", self.editing.into()),
            ("launching", self.launching.into()),
            // The unanswered request is shown, with what can be done about it.
            (
                "tells_unanswered",
                (unanswered && !(self.launching && self.first)).into(),
            ),
            ("asking", json!(self.asking)),
            ("error", json!(self.error)),
            ("launched", json!(self.launched)),
        ]
    }

    pub fn changes(&mut self, mac: &Mac, unanswered: bool) -> Option<FormChanges> {
        let now = self.view(mac, unanswered);
        let set = changed(&self.shown, now.clone());
        self.shown = now.into();
        let images = std::mem::take(&mut self.images);
        (!set.is_empty() || !images.is_empty()).then_some(FormChanges {
            n: self.n,
            set,
            images,
        })
    }

    /// What is written in it, until a launch is there in its place.
    pub fn unsent(&self) -> Option<&str> {
        let there = self.launched.is_none() && !self.prompt.trim().is_empty();
        there.then_some(&*self.prompt)
    }

    /// A launch started with `words`, maybe while the lock has the form closed.
    pub fn went_out(&mut self, words: &str) {
        if !self.editing && same(self.prompt.trim(), words.trim()) {
            self.prompt.clear();
        }
    }

    // Picking

    /// The directory picked, while the list doesn't have it: it shows above the list, so that what is
    /// launched is always seen.
    fn apart(&self) -> Option<&Candidate> {
        let selected = self.selected.as_ref()?;
        let listed = self
            .candidates
            .iter()
            .any(|c| same(&c.path, &selected.path));
        (!listed).then_some(selected)
    }

    /// The directories in the form itself: the latest, with the one picked before them when it is
    /// none of these. And whether there are others.
    fn few(&self) -> (Vec<&Candidate>, bool) {
        let latest = self.latest.as_deref().unwrap_or_default();
        let mut few: Vec<_> = latest.iter().take(FEW).collect();
        if let Some(picked) = &self.selected
            && !few.iter().any(|c| same(&c.path, &picked.path))
        {
            few.truncate(FEW - 1);
            few.insert(0, picked);
        }
        let in_form = |c: &Candidate| few.iter().any(|f| same(&f.path, &c.path));
        let further = !latest.iter().all(in_form);
        (few, further)
    }

    fn move_to(&mut self, agent: String) {
        if agent != self.agent {
            // A search was among the other agent's.
            self.query.clear();
            self.latest = None;
            self.agent = agent;
            self.reloaded = None;
            self.select(None);
            self.restart();
        }
    }

    fn select(&mut self, candidate: Option<Candidate>) {
        match (&candidate, &mut self.selected) {
            (Some(to), Some(is)) if same(&to.path, &is.path) => {
                // Written as the one in the list, which is ticked by it.
                is.path.clone_from(&to.path);
                return;
            }
            (None, None) => return,
            _ => {}
        }
        if let Some(to) = &candidate {
            // What was picked in another directory can't be resumed here.
            let kept = self.again.take();
            self.again =
                kept.filter(|a| a.agent == self.agent && same(&a.candidate.path, &to.path));
            self.picked = self.again.as_ref().map(|a| a.past.clone());
        } else {
            self.picked = None;
        }
        self.selected = candidate;
        self.past.clear();
    }

    // The lists

    /// Lists from the start. What is picked stays.
    fn restart(&mut self) {
        self.generation += 1;
        self.candidates.clear();
        self.cursor = None;
        self.loading = false;
        self.load_error = None;
    }

    fn load(&mut self, more: bool, online: bool) -> Value {
        if !online {
            self.loading = false;
            self.load_error = Some(tr("Not connected to the Mac."));
            return Value::Null;
        }
        self.loading = true;
        self.load_error = None;
        let query = Some(self.query.trim()).filter(|q| !q.is_empty());
        let cursor = self.cursor.as_ref().filter(|_| more);
        json!({"asked": self.generation, "agent": self.agent, "query": query, "cursor": cursor})
    }

    fn listed(&mut self, data: &Object) {
        for candidate in data.objects("candidates").filter_map(Candidate::of) {
            // A page may repeat one the list has, if the Mac's list changed in between, or if a
            // request put back listed it first.
            let mut listed = self.candidates.iter_mut();
            match listed.find(|c| same(&c.path, &candidate.path)) {
                Some(is) => *is = candidate,
                None => self.candidates.push(candidate),
            }
        }
        self.cursor = data.some("cursor").map(str::to_owned);
        // What is picked is as the Mac lists it: it may be no Git repository any more.
        if let Some(is) = &mut self.selected
            && let Some(listed) = self.candidates.iter().find(|c| same(&c.path, &is.path))
        {
            is.clone_from(listed);
        }
        self.pick_again();
        if self.query.trim().is_empty() {
            let first = self.candidates.iter().take(FEW + 1);
            self.latest = Some(first.cloned().collect());
        }
    }

    /// One not on the pages loaded is listed first: the Mac checks it as any other.
    fn pick_again(&mut self) {
        let Some(again) = &self.again else { return };
        let all = self.query.trim().is_empty();
        if again.agent != self.agent || (all && self.candidates.is_empty()) {
            return;
        }
        let path = &again.candidate.path;
        let mut known = self.candidates.iter().chain(&self.selected);
        let known = known.find(|c| same(&c.path, path)).cloned();
        let candidate = known.unwrap_or_else(|| again.candidate.clone());
        // A search lists only what it finds.
        if all && !self.candidates.iter().any(|c| same(&c.path, path)) {
            self.candidates.insert(0, candidate.clone());
        }
        self.select(Some(candidate));
        // The directory may have been picked already, with another conversation.
        if let Some(again) = &self.again
            && self.picked.as_ref().is_none_or(|p| p.id != again.past.id)
        {
            self.picked = Some(again.past.clone());
        }
    }

    fn history(&mut self, more: bool, mac: &Mac) -> Value {
        let Some(selected) = self.selected.as_ref().filter(|_| mac.resumes(&self.agent)) else {
            self.past.clear();
            return Value::Null;
        };
        if !more && !mac.online {
            self.past.clear();
            self.past.failed(tr("Not connected to the Mac."));
            return Value::Null;
        }
        let path = selected.path.clone();
        let wanted = self.past.load(more);
        wanted.map_or(
            Value::Null,
            |page| json!({"agent": self.agent, "path": path, "page": page}),
        )
    }

    // Launching

    /// The request as the form has it, before its images are uploaded. None while it can't be sent.
    fn request(&self, take_over: Option<TakeOver>, mac: &Mac) -> Option<Request> {
        let directory = self.selected.as_ref()?;
        let settings = self.draft(mac).settings()?;
        let has = self.mac();
        // Open at the Mac, it is opened to be read, and nothing is sent to the agent, also if it is
        // free by the time the Mac opens it.
        let reads = has.is_some_and(opens);
        let text = self.prompt.trim();
        let prompt = if reads { "" } else { text };
        let past = self.picked.as_ref();
        let mut request = json!({
            "agent": self.agent,
            "path": directory.path,
            "name": directory.name,
            "git": directory.git,
            "worktree": self.worktree() && past.is_none(),
            "prompt": prompt,
            "attachments": [],
            "resume": past.map(|p| &p.id),
            "read": has.is_some_and(|mac| mac.on("read")),
            "title": past.and_then(|p| p.title.as_ref()),
            "draft": reads.then_some(text),
        });
        settings.put_in(&mut request);
        if let Some(take) = take_over {
            take.put_in(&mut request);
        }
        Request::of(request)
    }

    /// Puts a request given up back in the form, to change and send anew.
    fn restore(&mut self, request: &Request, images: Vec<String>) {
        let o = request.fields();
        let Some(candidate) = Candidate::of(o) else {
            return;
        };
        let agent = o.text("agent");
        self.worktrees
            .insert(at(&agent, &candidate.path), o.on("worktree"));
        self.drafts
            .insert(agent.clone(), Draft::begin(&agent, Choice::of(o)));
        if self.prompt.trim().is_empty() {
            self.prompt = o.string("draft").unwrap_or_else(|| o.text("prompt"));
        }
        // As uploaded: sent unchanged, the request is still the same one.
        self.images.push(ImageDo::Keep(request.attachments()));
        self.images.push(ImageDo::Take(images));
        self.again = Past::requested(o).map(|past| Again {
            agent: agent.clone(),
            candidate,
            past,
        });
        if agent == self.agent {
            self.pick_again();
        } else {
            self.move_to(agent);
        }
    }
}

impl Host {
    /// Form `n`, while it is open.
    fn form(&mut self, n: u64) -> Option<&mut Form> {
        self.form
            .as_mut()
            .filter(|f| f.n == n && f.launched.is_none())
    }

    pub(crate) fn does_in_form(&mut self, call: FormCall, now: i64) -> Result<Value, Error> {
        let FormCall { n, images, what } = call;
        // What only fills in the form changes nothing of the launches.
        self.launches.touched |= what.is_about_launches();
        match what {
            FormDo::Open { agent, remembered } => {
                self.forms += 1;
                let anew = self.launches.asks_anew();
                let written = anew.then(|| self.drafts.take_new()).flatten();
                self.form = Some(Form {
                    prompt: written.unwrap_or_default(),
                    n: self.forms,
                    agent,
                    remembered,
                    ..Form::default()
                });
                return Ok(Value::Null);
            }
            FormDo::Cancel {} => {
                if self.form(n).is_some() {
                    self.form = None;
                    self.launches.changed_request(false);
                }
                let waiting = self.launches.unanswered.as_ref();
                let keeps = waiting.map(|u| u.request.attachments());
                return Ok(json!(keeps.unwrap_or_default()));
            }
            // What came of a request counts, whether its form is still open or not.
            FormDo::Taken { command, launch } => {
                self.taken(n, &command, launch);
                return Ok(Value::Null);
            }
            FormDo::Refused {
                command,
                code,
                why,
                in_app,
            } => return Ok(self.refused(&command, &code, why, in_app)),
            FormDo::Lost {
                command,
                handed,
                why,
            } => {
                self.lost(&command, handed, why, images);
                return Ok(Value::Null);
            }
            FormDo::HistoryListed { asked, agent, data } => {
                return self.history_listed(n, asked, &agent, &data);
            }
            _ => {}
        }
        if self.form(n).is_none() {
            return Ok(Value::Null);
        }
        match what {
            FormDo::Launch { take_over } => return self.launch(n, take_over, images),
            FormDo::Send { request } => return self.send(n, request, now),
            FormDo::Settled {} => {
                let known = |id: &String| {
                    let mut sessions = self.sessions.values();
                    self.launches.active(id).is_some()
                        || sessions.any(|s| s.session.summary().launch_id() == Some(id))
                };
                let settled = self.launches.settled.clone();
                // One not known yet waits until it can be opened.
                if let Some(settled) = settled.filter(|s| s.launch.as_ref().is_none_or(known))
                    && self.form(n).is_some_and(|f| !f.launching)
                {
                    self.show(n, settled, images);
                }
                return Ok(Value::Null);
            }
            _ => {}
        }
        let (launches, mac) = (&mut self.launches, &self.mac);
        let Some(form) = &mut self.form else {
            return Ok(Value::Null);
        };
        match what {
            FormDo::Agent(agent) => form.move_to(agent),
            FormDo::Search(text) => {
                if !same(&text, &form.query) {
                    form.query = text;
                    form.reloaded = None;
                    form.restart();
                }
            }
            FormDo::Directory(path) => {
                // Those in the form itself stay while the list is loaded again.
                let latest = form.latest.iter().flatten();
                let mut known = form.candidates.iter().chain(latest);
                let candidate = known.find(|c| same(&c.path, &path));
                if let Some(candidate) = candidate.cloned() {
                    form.select(Some(candidate));
                }
            }
            FormDo::Place { agent, directory } => {
                if let Some(candidate) = Candidate::of(&directory) {
                    form.move_to(agent);
                    form.select(Some(candidate));
                }
            }
            FormDo::Conversation(id) => {
                form.picked = id.and_then(|id| form.past.get(&id).cloned());
                form.again = None;
            }
            FormDo::Worktree(on) => {
                if let Some(c) = &form.selected {
                    form.worktrees.insert(at(&form.agent, &c.path), on);
                }
            }
            FormDo::Write(text) => form.prompt = text,
            FormDo::Settings(draft) => {
                form.drafts.insert(form.agent.clone(), *draft);
            }
            FormDo::Change {} => {
                if let Some(unanswered) = &launches.unanswered {
                    // Changed before, until the app ended.
                    if form.prompt.trim().is_empty() {
                        form.prompt = self.drafts.take_new().unwrap_or_default();
                    }
                    form.restore(&unanswered.request, launches.changed_images.clone());
                    form.editing = true;
                }
            }
            FormDo::AsItWas {} => form.editing = false,
            FormDo::Reload {} => form.restart(),
            FormDo::Connected {} => {
                if form.load_error.is_some() {
                    form.restart();
                }
            }
            FormDo::Load { more } => return Ok(form.load(more, mac.online)),
            FormDo::Listed { asked, data } => {
                if asked == form.generation {
                    form.listed(&data);
                }
            }
            FormDo::NotListed {
                asked,
                more,
                code,
                why,
            } => {
                if asked == form.generation {
                    let why = Some(why);
                    if code == "bad_request" && more {
                        form.restart();
                        form.reloaded = why;
                    } else {
                        form.load_error = why;
                    }
                }
            }
            FormDo::LoadOver { asked } => {
                if asked == form.generation {
                    form.loading = false;
                }
            }
            FormDo::History { more } => return Ok(form.history(more, mac)),
            FormDo::HistoryNotListed { asked, code, why } => {
                return serde_json::to_value(form.past.not_listed(asked, &code, why));
            }
            FormDo::HistoryOver { asked } => form.past.over(asked),
            FormDo::NotTaken {} => form.asking = None,
            FormDo::Unsendable { why } => form.error = Some(why),
            FormDo::Upload {} => {
                form.launching = true;
                form.first = false;
                form.again_uploaded = false;
                let refused = launches.refused.iter().cloned().collect();
                form.images.push(ImageDo::Forget(refused));
            }
            FormDo::Uploaded { ids } => {
                // Those a launch was refused for, also while these uploaded, are uploaded anew.
                let again = ids.iter().any(|id| launches.refused.contains(id));
                if again && !form.again_uploaded {
                    form.again_uploaded = true;
                    let refused = launches.refused.iter().cloned().collect();
                    form.images.push(ImageDo::Forget(refused));
                    return Ok(true.into());
                }
                form.launching = false;
                return Ok(false.into());
            }
            FormDo::NotUploaded { why } => {
                form.launching = false;
                if let Some(why) = why {
                    form.error = Some(why);
                }
            }
            FormDo::Over { gone } => {
                if gone {
                    form.again = None;
                    form.select(None);
                    // Not to be picked again from the form, either: that waits for the whole list.
                    form.latest = None;
                    form.query.clear();
                    form.restart();
                }
                form.launching = false;
            }
            FormDo::Read {} => {
                if launches
                    .settled
                    .as_ref()
                    .is_some_and(|s| s.refusal.is_some())
                {
                    launches.settled = None;
                } else {
                    form.error = None;
                }
            }
            _ => {}
        }
        Ok(Value::Null)
    }

    fn history_listed(
        &mut self,
        n: u64,
        asked: u64,
        agent: &str,
        data: &Object,
    ) -> Result<Value, Error> {
        let page = Page::of(data);
        // For the sessions of these conversations that have no title of their own.
        for past in &page.list {
            self.listed(&format!("{agent}:{}", past.id), past.title.clone());
        }
        let Some(form) = self.form(n) else {
            return Ok(Value::Null);
        };
        let (new, next) = form.past.listed(asked, page);
        // As it is now: what has the one picked at the Mac may have changed.
        if let Some(picked) = &mut form.picked
            && new.contains(&picked.id)
            && let Some(is) = form.past.get(&picked.id)
        {
            *picked = is.clone();
        }
        Ok(json!({"new": new, "next": next}))
    }

    /// Decides what Launch sends as it is tapped.
    fn launch(
        &mut self,
        n: u64,
        mut take_over: Option<TakeOver>,
        images: Vec<String>,
    ) -> Result<Value, Error> {
        let waiting = self.launches.unanswered.clone();
        let settled = self.launches.settled.clone();
        let Some(form) = self.form(n).filter(|f| !f.launching) else {
            return Ok(Value::Null);
        };
        let resending = waiting.is_some() && !form.editing;
        form.asking = None;
        if take_over.is_none()
            && !resending
            && let Some(mac) = form.mac().filter(|mac| !opens(mac)).cloned()
            && let Some(hold) = hold(&mac)
        {
            // A terminal at the Mac has the conversation: closed there for this, or once it is
            // done.
            if mac.str("state") != Some("idle") {
                form.asking = Some(mac);
                return Ok(Value::Null);
            }
            take_over = Some(TakeOver::of(hold));
        }
        // Answered just before the tap, which meant sending it again.
        if !form.editing
            && waiting.is_none()
            && let Some(settled) = settled.filter(|s| s.launch.is_some())
        {
            self.show(n, settled, images);
            return Ok(Value::Null);
        }
        if let Some(waiting) = waiting.filter(|_| resending) {
            return self.start(n, waiting, true);
        }
        let form = self.form.as_ref();
        let request = form.and_then(|f| f.request(take_over, &self.mac));
        Ok(json!({"request": request}))
    }

    /// A new request; the unanswered one again if it is the same, given up for this one otherwise.
    fn send(&mut self, n: u64, request: Request, now: i64) -> Result<Value, Error> {
        let waiting = self.launches.unanswered.clone();
        if let Some(mut same) = waiting.filter(|w| w.request.same(&request)) {
            // Only what stays on this device may have changed.
            same.request.draft_of(&request);
            return self.start(n, same, true);
        }
        let new = Unanswered {
            request,
            command: new_id(),
            at: now,
        };
        self.start(n, new, false)
    }

    /// The answer: what to send, and what the agent's next New Session starts from.
    fn start(&mut self, n: u64, attempt: Unanswered, resent: bool) -> Result<Value, Error> {
        let Some(form) = self.form.as_mut().filter(|f| f.n == n) else {
            return Ok(Value::Null);
        };
        let launches = &mut self.launches;
        let command = attempt.command.clone();
        if !resent {
            launches.sent_form(&command);
        }
        let going = Going {
            form: n,
            attempt: attempt.clone(),
            previous: launches.unanswered.clone(),
            editing: std::mem::take(&mut form.editing),
        };
        self.going.insert(command, going);
        let o = attempt.request.fields();
        let agent = o.text("agent");
        let own = Draft::own(&agent, Choice::of(o), &self.mac, &o.text("path"));
        form.remembered.insert(agent, own.clone());
        form.launching = true;
        form.first = !resent;
        let mut send = serde_json::to_value(&attempt)?;
        send["resent"] = resent.into();
        send["own"] = json!(own);
        // Kept until the Mac answers, also if the form closes or the app ends meanwhile.
        launches.keep_unanswered(Some(attempt));
        Ok(json!({"send": send}))
    }

    fn is_waiting(&self, command: &str) -> bool {
        let waiting = self.launches.unanswered.as_ref();
        waiting.is_some_and(|u| u.command == command)
    }

    fn settled_for(&self, command: &str) -> Option<&Settled> {
        let settled = self.launches.settled.as_ref();
        settled.filter(|s| s.command == command)
    }

    fn taken(&mut self, n: u64, command: &str, launch: String) {
        self.going.remove(command);
        if self.settled_for(command).is_some() {
            self.launches.settled = None;
        }
        if self.is_waiting(command) {
            self.launches.keep_unanswered(None);
        }
        self.over(n, launch, command);
    }

    /// Done with the form: the launch opens in its place.
    fn over(&mut self, n: u64, launch: String, command: &str) {
        let taken = self.launches.is_form(command);
        self.launches.changed_request(taken);
        if let Some(form) = self.form(n) {
            // Used by the launch: the Mac keeps them, and this device its copies.
            form.images.push(ImageDo::HandOver);
            form.launched = Some(launch);
        }
    }

    fn refused(&mut self, command: &str, code: &str, why: Text, in_app: bool) -> Value {
        let Some(going) = self.going.remove(command) else {
            return Value::Null;
        };
        let request = going.attempt.request;
        // The Mac keeps that answer for this command, so a new try is a new one.
        if self.is_waiting(command) {
            self.launches.keep_unanswered(None);
            let images = self.launches.changed_images.clone();
            if let Some(form) = self.form(going.form) {
                form.restore(&request, images);
            }
        }
        let attachments_refused = code == "bad_attachment";
        if attachments_refused {
            self.launches.refused.extend(request.attachments());
            if let Some(form) = self.form(going.form) {
                form.images.push(ImageDo::ForgetAll);
            }
        }
        // What has the conversation at the Mac isn't as it was shown.
        let o = request.fields();
        let changed = o.str("hold").is_some() || in_app;
        let again = o.string("resume").filter(|_| changed);
        self.launches.settled = Some(Settled {
            command: command.to_owned(),
            launch: None,
            refusal: Some(why),
            request: Some(request),
            attachments_refused,
        });
        json!(again)
    }

    fn lost(&mut self, command: &str, handed: bool, why: Text, images: Vec<String>) {
        let Some(going) = self.going.remove(command) else {
            return;
        };
        // Never given to the channel: a request it replaced is still the one the Mac may have.
        let replaced = going.previous.as_ref().is_none_or(|p| p.command != command);
        let back = !handed && replaced && self.is_waiting(command);
        if back {
            self.launches.keep_unanswered(going.previous);
        }
        // An earlier send's answer may have come meanwhile: it is this one's.
        let settled = self.settled_for(command).cloned();
        let Some(form) = self.form(going.form) else {
            return;
        };
        form.editing |= back && going.editing;
        form.launching = false;
        if let Some(settled) = settled {
            self.show(going.form, settled, images);
        } else {
            form.error = Some(why);
        }
    }

    /// The answer to a launch whose wait was given up, maybe while the form was closed.
    fn show(&mut self, n: u64, settled: Settled, images: Vec<String>) {
        let written = self.launches.changed_images.clone();
        if self.form(n).is_none() {
            return;
        }
        if settled.launch.is_some() || settled.refusal.is_none() {
            // Of a request put back only to be changed, the reason was shown already.
            self.launches.settled = None;
        }
        let changed = settled.request.is_some().then(|| self.drafts.take_new());
        let Some(form) = self.form(n) else { return };
        if let Some(changed) = changed.flatten()
            && form.prompt.trim().is_empty()
        {
            form.prompt = changed;
        }
        let editing = std::mem::take(&mut form.editing);
        if let Some(launch) = settled.launch {
            if editing {
                // Not to lose what is being written: the launch is listed meanwhile.
                form.error = Some(tr(
                    "The Mac took the earlier request after all; it is listed with the sessions.",
                ));
                return;
            }
            // Opened to be read: the images written with it go along.
            if self.launches.was_read(&launch) && self.launches.is_form(&settled.command) {
                self.give_draft(String::new(), &launch, images);
            }
            self.over(n, launch, &settled.command);
            return;
        }
        if let Some(request) = settled.request {
            // What is being written stays as it is.
            if !editing {
                form.restore(&request, written);
            }
            if settled.attachments_refused {
                form.images.push(ImageDo::Forget(request.attachments()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_directory_is_listed_and_picked_once_whichever_way_it_is_written() {
        // As the Finder writes it, and as it may be typed.
        let (finders, typed) = ("/src/カ\u{3099}イト\u{3099}", "/src/ガイド");
        let object = |fields: Value| fields.as_object().unwrap().clone();
        let mut form = Form {
            agent: "claude".to_owned(),
            ..Form::default()
        };
        let request = json!({"agent": "claude", "path": typed, "git": true, "worktree": true, "resume": "c1", "title": "Fix it"});
        form.restore(&Request::of(request).unwrap(), Vec::new());
        let listed = |path: &str| json!({"path": path, "git": true, "last_used": 1});
        form.listed(&object(
            json!({"candidates": [listed(finders), listed("/src/shop")]}),
        ));
        assert_eq!(form.candidates.len(), 2);
        assert_eq!(form.selected.as_ref().map(|c| &*c.path), Some(finders));
        assert!(form.picked.is_some(), "its conversation is picked with it");
        assert!(form.worktree(), "what was chosen for it counts");
        // A page may repeat one.
        form.listed(&object(json!({"candidates": [listed(typed)]})));
        assert_eq!(form.candidates.len(), 2);
        // Picked again, it keeps the conversation.
        form.select(Candidate::of(&object(listed(typed))));
        assert!(form.picked.is_some());
        assert_eq!(form.selected.as_ref().map(|c| &*c.path), Some(typed));
        // The same words searched for again leave what is listed and picked.
        form.query = typed.to_owned();
        let mut host = Host {
            form: Some(form),
            ..Host::default()
        };
        let search = json!({"form": {"do": {"search": finders}}, "now": 1});
        host.call(&search.to_string()).unwrap();
        let form = host.form.unwrap();
        assert_eq!(form.candidates.len(), 2);
        assert!(form.selected.is_some());
    }

    #[test]
    fn a_directory_put_back_is_as_the_mac_lists_it_once_it_does() {
        let object = |fields: Value| fields.as_object().unwrap().clone();
        let mut form = Form {
            agent: "claude".to_owned(),
            ..Form::default()
        };
        let request = json!({"agent": "claude", "path": "/src/shop", "git": true, "worktree": true, "resume": "c1", "title": "Fix it"});
        form.restore(&Request::of(request).unwrap(), Vec::new());
        let page = |path: &str| object(json!({"candidates": [{"path": path, "git": false}]}));
        // Not on the first page, it is listed first, and stays there when another is picked.
        form.listed(&page("/src/blog"));
        assert_eq!(form.candidates.len(), 2);
        assert_eq!(form.candidates[0].path, "/src/shop");
        assert!(form.picked.is_some());
        // The next page has it: no repository any more.
        form.listed(&page("/src/shop"));
        assert_eq!(form.candidates.len(), 2);
        assert!(!form.candidates[0].git);
        assert!(form.selected.as_ref().is_some_and(|c| !c.git));
        assert!(form.picked.is_some());
    }

    #[test]
    fn a_directory_picked_elsewhere_is_picked_before_its_list_is_here() {
        let mut host = Host::default();
        let does = |host: &mut Host, what: Value| {
            let call = json!({"form": {"n": 1, "do": what}, "now": 1});
            host.call(&call.to_string()).unwrap();
        };
        let shop = json!({"path": "/src/shop", "git": true, "last_used": 3});
        does(
            &mut host,
            json!({"open": {"agent": "claude", "remembered": {}}}),
        );
        does(
            &mut host,
            json!({"place": {"agent": "codex", "directory": shop}}),
        );
        let form = host.form.as_ref().unwrap();
        assert_eq!(form.agent, "codex");
        assert_eq!(form.apart().map(|c| &*c.path), Some("/src/shop"));
        let asked = form.generation;
        does(
            &mut host,
            json!({"listed": {"asked": asked, "data": {"candidates": [shop]}}}),
        );
        let form = host.form.as_ref().unwrap();
        assert!(form.apart().is_none() && form.selected.is_some());
    }

    #[test]
    fn the_form_has_the_latest_directories_and_the_one_picked() {
        let mut host = Host::default();
        let does = |host: &mut Host, what: Value| {
            let call = json!({"form": {"n": 1, "do": what}, "now": 1});
            host.call(&call.to_string()).unwrap();
        };
        let lists = |host: &mut Host, paths: &[&str]| {
            let asked = host.form.as_ref().unwrap().generation;
            let list: Vec<_> = paths.iter().map(|p| json!({"path": p})).collect();
            does(
                host,
                json!({"listed": {"asked": asked, "data": {"candidates": list}}}),
            );
        };
        let few = |host: &Host| {
            let (few, further) = host.form.as_ref().unwrap().few();
            let paths: Vec<_> = few.iter().map(|c| c.path.clone()).collect();
            (paths.join(" "), further)
        };
        let is = |few: &str, further: bool| (few.to_owned(), further);
        does(
            &mut host,
            json!({"open": {"agent": "claude", "remembered": {}}}),
        );
        assert!(host.form.as_ref().unwrap().latest.is_none());
        lists(&mut host, &["/a", "/b", "/c"]);
        assert_eq!(few(&host), is("/a /b /c", false));
        does(&mut host, json!({"reload": {}}));
        assert_eq!(few(&host), is("/a /b /c", false), "until they are listed");
        lists(&mut host, &["/a", "/b", "/c", "/d", "/e"]);
        assert_eq!(few(&host), is("/a /b /c", true));
        does(&mut host, json!({"directory": "/b"}));
        assert_eq!(few(&host), is("/a /b /c", true), "each in its place");
        // What a search finds is for the list alone, until one is picked.
        does(&mut host, json!({"search": "x"}));
        lists(&mut host, &["/x"]);
        assert_eq!(few(&host), is("/a /b /c", true));
        does(&mut host, json!({"directory": "/x"}));
        assert_eq!(few(&host), is("/x /a /b", true));
        does(&mut host, json!({"search": ""}));
        lists(&mut host, &["/a", "/b", "/c", "/d", "/e"]);
        assert_eq!(few(&host), is("/x /a /b", true));
        // One in the form can be picked while the list is loaded again.
        does(&mut host, json!({"search": "y"}));
        does(&mut host, json!({"directory": "/a"}));
        assert_eq!(few(&host), is("/a /b /c", true));
        // One that is gone from the Mac isn't offered until the Mac lists what it has.
        does(&mut host, json!({"over": {"gone": true}}));
        assert_eq!(few(&host), is("", false));
        does(&mut host, json!({"directory": "/a"}));
        assert!(host.form.as_ref().unwrap().selected.is_none());
        lists(&mut host, &["/b", "/c"]);
        assert_eq!(few(&host), is("/b /c", false));
        does(&mut host, json!({"agent": "codex"}));
        assert!(host.form.as_ref().unwrap().query.is_empty());
        assert_eq!(few(&host), is("", false));
        assert!(host.form.as_ref().unwrap().latest.is_none());
    }

    #[test]
    fn recent_directories_are_those_of_every_agent_once() {
        let used = |path: &str, at: i64| json!({"path": path, "git": true, "last_used": at});
        let list =
            |agent: &str, all: Vec<Value>| json!({"agent": agent, "data": {"candidates": all}});
        let lists = json!([
            list(
                "claude",
                vec![used("/a", 9), used("/b", 5), used("/c", 4), used("/d", 3)]
            ),
            list("codex", vec![used("/b", 8), used("/e", 7), used("/f", 1)]),
        ]);
        let recent = recent(&serde_json::from_value::<Vec<UsedIn>>(lists).unwrap());
        let shown: Vec<_> = recent
            .iter()
            .map(|r| {
                (
                    r["agent"].as_str().unwrap(),
                    r["directory"]["path"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            shown,
            [
                ("claude", "/a"),
                ("codex", "/b"),
                ("codex", "/e"),
                ("claude", "/c"),
                ("claude", "/d")
            ]
        );
    }

    #[test]
    fn what_is_picked_stays_while_directories_are_searched_for() {
        let listed = |path: &str| json!({"path": path, "git": true, "last_used": 1});
        let object = |fields: Value| fields.as_object().unwrap().clone();
        let mut host = Host::default();
        let does = |host: &mut Host, what: Value| {
            let call = json!({"form": {"n": 1, "do": what}, "now": 1});
            host.call(&call.to_string()).unwrap();
        };
        does(
            &mut host,
            json!({"open": {"agent": "claude", "remembered": {}}}),
        );
        let lists = |host: &mut Host, paths: &[&str]| {
            let asked = host.form.as_ref().unwrap().generation;
            let list: Vec<_> = paths.iter().map(|p| listed(p)).collect();
            does(
                host,
                json!({"listed": {"asked": asked, "data": {"candidates": list}}}),
            );
        };
        let apart = |host: &Host| host.form.as_ref().unwrap().apart().map(|c| c.path.clone());
        lists(&mut host, &["/src/shop", "/src/blog"]);
        does(&mut host, json!({"directory": "/src/shop"}));
        host.form.as_mut().unwrap().picked =
            Past::requested(&object(json!({"resume": "c1", "title": "Fix it"})));
        assert_eq!(apart(&host), None, "the list has it");

        // Above the list while the Mac searches, and while what it found is something else.
        does(&mut host, json!({"search": "blog"}));
        assert_eq!(apart(&host).as_deref(), Some("/src/shop"));
        lists(&mut host, &["/src/blog"]);
        assert_eq!(apart(&host).as_deref(), Some("/src/shop"));
        let form = host.form.as_ref().unwrap();
        assert_eq!(form.candidates.len(), 1);
        assert!(form.picked.is_some(), "its conversation stays, too");

        // A search that fails, tried again, doesn't give it up either.
        does(&mut host, json!({"reload": {}}));
        assert!(host.form.as_ref().unwrap().picked.is_some());

        // Back in its place once the list has it.
        does(&mut host, json!({"search": ""}));
        lists(&mut host, &["/src/shop", "/src/blog"]);
        assert_eq!(apart(&host), None);
        assert!(host.form.as_ref().unwrap().picked.is_some());

        // It is as the Mac lists it: no repository any more, it has no worktree.
        does(&mut host, json!({"reload": {}}));
        let asked = host.form.as_ref().unwrap().generation;
        let plain = json!([{"path": "/src/shop", "git": false, "last_used": 1}]);
        does(
            &mut host,
            json!({"listed": {"asked": asked, "data": {"candidates": plain}}}),
        );
        let form = host.form.as_ref().unwrap();
        assert!(form.selected.as_ref().is_some_and(|c| !c.git));
        assert!(form.picked.is_some());

        // Another directory picked, or another agent, gives it up.
        does(&mut host, json!({"search": "blog"}));
        lists(&mut host, &["/src/blog"]);
        does(&mut host, json!({"directory": "/src/blog"}));
        assert_eq!(apart(&host), None);
        assert!(host.form.as_ref().unwrap().picked.is_none());
        does(&mut host, json!({"agent": "codex"}));
        assert!(host.form.as_ref().unwrap().selected.is_none());
    }
}
