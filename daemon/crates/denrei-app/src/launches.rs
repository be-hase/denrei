//! The launches of one Mac: what the Mac says of them, and what this device sent for them, kept
//! until it is known how each went (docs/spec/07-ios-app.md#new-session).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Error, Value, json};

use crate::Host;
use crate::event::{Notice, Summary};
use crate::images::Uploaded;
use crate::json::{Object, Read};
use crate::new_id;
use crate::text::{MacText, Text, same};

const STARTING: &str = "starting";
const BOUND: &str = "bound";
const FAILED: &str = "failed";
const ENDED: &str = "ended";

/// How long a notice with no session shows.
const RECENT: i64 = 24 * 3600 * 1000;

/// A session started from a device, in the fields of the Mac's `launch.updated`.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Launch {
    #[serde(rename = "launch")]
    id: String,
    agent: String,
    path: String,
    worktree: bool,
    state: String,
    device: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<Object>,
    #[serde(skip_serializing_if = "Option::is_none")]
    attach_hint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    command_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    settings: Option<Object>,
}

impl Launch {
    pub fn of(o: &Object) -> Option<Self> {
        let reason = o.string("reason");
        Some(Self {
            id: o.string("launch")?,
            agent: o.text("agent"),
            path: o.text("path"),
            worktree: o.on("worktree"),
            state: o.text("state"),
            device: o.text("device"),
            session: o.string("session"),
            detail: reason.as_ref().and_then(|_| o.obj("detail").cloned()),
            reason,
            attach_hint: o.string("attach_hint"),
            command_id: o.string("command_id"),
            settings: o.obj("settings").cloned(),
        })
    }

    /// Starting, or bound: it can still be ended.
    fn active(&self) -> bool {
        self.state == STARTING || self.state == BOUND
    }

    fn in_state(self, state: &str) -> Self {
        Self {
            state: state.to_owned(),
            ..self
        }
    }

    fn bound_to(self, session: &Summary) -> Self {
        Self {
            session: Some(session.id().to_owned()),
            attach_hint: session.attach_hint().map(str::to_owned),
            ..self.in_state(BOUND)
        }
    }

    /// With a reason of the app's own, by its code (`text::known`).
    fn because(self, code: &str) -> Self {
        let detail = Object::from_iter([("code".to_owned(), code.into())]);
        let reason = crate::text::known(&detail).map(|text| text.to_string());
        Self {
            reason,
            detail: Some(detail),
            ..self
        }
    }

    fn why(&self) -> Option<Text> {
        let reason = MacText {
            english: self.reason.clone()?,
            detail: self.detail.clone(),
        };
        Some(reason.user())
    }
}

/// What the user asked a launch for, as the app writes it. The app reads it back.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct Request(Object);

impl Request {
    pub fn of(request: Value) -> Option<Self> {
        let Value::Object(mut fields) = request else {
            return None;
        };
        fields.retain(|_, value| !value.is_null());
        Some(Self(fields))
    }

    pub fn fields(&self) -> &Object {
        &self.0
    }

    /// What the Mac is sent of it: the rest only stays on this device.
    fn sent(&self) -> Object {
        let mut sent = self.0.clone();
        for key in ["name", "git", "title", "draft"] {
            sent.remove(key);
        }
        sent
    }

    /// What was written for it.
    fn words(&self) -> String {
        let draft = self.0.string("draft");
        draft.unwrap_or_else(|| self.0.text("prompt"))
    }

    /// The same launch: what the Mac is sent is equal.
    pub fn same(&self, other: &Request) -> bool {
        alike(&self.sent(), &other.sent())
    }

    /// Takes what `other` has written to stay on this device.
    pub fn draft_of(&mut self, other: &Request) {
        self.0.remove("draft");
        if let Some(draft) = other.0.get("draft") {
            self.0.insert("draft".to_owned(), draft.clone());
        }
    }

    pub fn attachments(&self) -> Vec<String> {
        let ids = self.0.list("attachments").iter();
        ids.filter_map(|id| id.as_str().map(str::to_owned))
            .collect()
    }
}

/// They say the same to the Mac.
fn alike(one: &Object, other: &Object) -> bool {
    let is = |a: &Value, b: &Value| match (a, b) {
        (Value::String(a), Value::String(b)) => same(a, b),
        _ => a == b,
    };
    one.len() == other.len()
        && one
            .iter()
            .all(|(key, value)| other.get(key).is_some_and(|v| is(value, v)))
}

/// A launch sent whose answer didn't come: sent again with the same command, it starts nothing
/// twice.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Unanswered {
    pub request: Request,
    pub command: String,
    /// When the user asked for it: a retry too late is refused as stale.
    #[serde(default)]
    pub at: i64,
}

/// How the unanswered launch was settled after its wait was given up: for New Session to show.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct Settled {
    pub command: String,
    /// The launch, if the Mac took it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<Text>,
    /// What was refused, to put back in the form.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<Request>,
    /// Refused for its images: put back, they are uploaded anew.
    #[serde(default)]
    pub attachments_refused: bool,
}

/// A notice with no session: about a launch.
#[derive(Debug, Clone, Serialize)]
struct HostNotice {
    id: i64,
    level: String,
    text: Text,
    #[serde(skip_serializing_if = "Option::is_none")]
    launch: Option<String>,
}

/// A launch sent in this run of the app: what was written for it.
struct Sent {
    id: Option<String>,
    command: String,
    request: Request,
}

/// Written before a conversation was opened to be read, until its session is here. The images are
/// the app's: these are their own ids.
#[derive(Clone, Default)]
struct Written {
    text: String,
    images: Vec<String>,
}

/// The failed launch whose request New Session has, to change, and the launch last sent for it.
struct Changing {
    launch: String,
    sent: Option<String>,
}

/// The latest of something, kept across restarts of the app.
struct Kept {
    name: &'static str,
    most: usize,
    list: Vec<String>,
}

impl Kept {
    fn new(name: &'static str, most: usize) -> Self {
        Self {
            name,
            most,
            list: Vec::new(),
        }
    }

    fn has(&self, one: &str) -> bool {
        self.list.iter().any(|s| s == one)
    }

    fn add(&mut self, one: &str) {
        if self.has(one) {
            return;
        }
        self.list.push(one.to_owned());
        if self.list.len() > self.most {
            self.list.remove(0);
        }
    }
}

/// Continue in a Copy, of one session (docs/spec/07-ios-app.md#going-on-in-a-copy).
#[derive(Default)]
pub(crate) struct Copying {
    /// From when the request is handed to the channel.
    sent: Option<CopySent>,
    /// The launch the Mac makes it with.
    launch: Option<String>,
    attempts: Attempts,
    pub shown: CopyShown,
}

/// The command a request is sent with. Sent again unchanged while it has no answer, it keeps its
/// id, so the Mac starts nothing more. Once refused, a try again is a new command.
#[derive(Default)]
pub(crate) struct Attempts(Option<(Object, String)>);

impl Attempts {
    pub fn command(&mut self, request: &Request) -> String {
        let request = request.sent();
        if let Some((last, id)) = &self.0
            && alike(last, &request)
        {
            return id.clone();
        }
        let id = new_id();
        self.0 = Some((request, id.clone()));
        id
    }

    pub fn over(&mut self) {
        self.0 = None;
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct CopyShown {
    /// From the tap until the copy is there, or couldn't be made.
    starting: bool,
    /// The launch of the copy that is there: its screen opens in place of this one's.
    opened: Option<String>,
    error: Option<Text>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct CopySent {
    command: String,
    draft: String,
    images: Option<Uploaded>,
}

impl Copying {
    pub fn is_starting(&self) -> bool {
        self.shown.starting
    }

    pub fn begin(&mut self) {
        self.shown.starting = true;
    }

    pub fn command(&mut self, request: &Request) -> String {
        self.attempts.command(request)
    }

    pub fn sent(&mut self, sent: CopySent) {
        self.sent = Some(sent);
    }

    /// True when the images written for it have to be uploaded anew.
    pub fn failed(&mut self, refused: bool, attachments: bool, why: Option<Text>) -> bool {
        // With its answer lost, the Mac may have taken it: a launch that names it says so.
        if self.launch.is_some() {
            return false;
        }
        self.shown.starting = false;
        if refused {
            self.attempts.over();
            self.sent = None;
        }
        if let Some(why) = why {
            self.shown.error = Some(why);
        }
        attachments
    }

    pub fn opened_seen(&mut self) {
        self.shown.opened = None;
    }

    pub fn error_seen(&mut self) {
        self.shown.error = None;
    }

    fn over(&mut self) {
        self.launch = None;
        self.sent = None;
        self.attempts.over();
        self.shown.starting = false;
    }
}

/// What the user or the app does about launches.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HostDo {
    /// What was kept, as the app starts: each by its name.
    Kept(Object),
    /// The Mac is forgotten.
    Forget {},
    Dismiss {
        notice: i64,
    },
    /// The reason of a failed launch was shown, or dismissed.
    SawFailure {
        launch: String,
    },
    /// A launch goes out: which attempt it is matters, as its answer may come late.
    Sending {
        attempt: String,
        command: String,
    },
    /// What was asked for, from before it goes.
    Keep {
        request: Request,
        launch: Option<String>,
        command: String,
    },
    /// The Mac opened the conversation: what was written goes to its composer, the text once.
    GiveDraft {
        text: String,
        launch: String,
        images: Vec<String>,
    },
    /// A launch the Mac took.
    Accepted {
        launch: String,
        agent: String,
        path: String,
        #[serde(default)]
        worktree: bool,
        resent: bool,
    },
    /// A result no one waits for any more: the unanswered launch's, maybe.
    Late {
        id: String,
        command: String,
        launch: Option<String>,
        /// What the user is told, for one the Mac didn't take.
        refusal: Text,
        attachments_refused: bool,
    },
    /// Puts what was asked for with a launch that failed in New Session.
    Change {
        launch: String,
    },
    ChangeSeen {},
}

/// A launch that starts or runs.
pub(crate) struct Running<'a> {
    pub id: &'a str,
    pub agent: &'a str,
    pub path: &'a str,
    pub session: Option<&'a str>,
    pub starting: bool,
}

/// What changed of the launches.
#[derive(Serialize)]
pub(crate) struct LaunchChanges {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    set: BTreeMap<&'static str, Value>,
    /// Null for one that is gone.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    launches: BTreeMap<String, Value>,
    /// For the app to keep across its restarts; null to forget it.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    kept: BTreeMap<&'static str, Value>,
}

pub(crate) struct Launches {
    /// Those the welcome listed, starting or bound, and every one updated since.
    all: BTreeMap<String, Launch>,
    /// Launches whose stop failed, until one is told to have worked: End tries again.
    stop_failures: BTreeSet<String>,
    /// Those of the last day, until dismissed.
    notices: Vec<HostNotice>,
    /// Launches this device started that failed, until their reason was seen.
    unseen: Vec<Launch>,

    /// The active launches the last welcome listed, and those this device started since.
    listed: HashSet<String>,
    started_since: HashSet<String>,
    /// Shown ended or failed only because nothing said otherwise: the Mac's word replaces it.
    inferred: HashSet<String>,
    /// Replayed bindings of launches this device knows of: they started, whatever came next.
    replayed: BTreeMap<String, Launch>,
    /// The launches seen ended, the one seen so last at the end.
    ended: Vec<String>,

    dismissed: Kept,
    started_here: Kept,
    seen: Kept,
    /// The commands of the launches sent: one that names one is this device's, even without its
    /// answer.
    commands: Kept,

    /// The launch New Session sent last, while its answer is unknown.
    pub unanswered: Option<Unanswered>,
    /// Its late result, until New Session shows it.
    pub settled: Option<Settled>,
    /// Each attempt of the unanswered launch: a late result may name only that.
    attempts: HashSet<String>,
    /// Uploads a launch was refused for.
    pub refused: BTreeSet<String>,
    change_request: bool,

    sent: Vec<Sent>,
    drafts: BTreeMap<String, Written>,
    /// The launches whose text was taken, by whichever answer came first.
    taken: HashSet<String>,
    changing: Option<Changing>,
    /// The images written for it, which weren't sent: the form has them as they are.
    pub changed_images: Vec<String>,

    /// Something may be to be shown or kept.
    pub touched: bool,
    /// As the app has it.
    shown: BTreeMap<String, Value>,
    shown_fields: HashMap<&'static str, Value>,
    kept: HashMap<&'static str, Value>,
}

impl Default for Launches {
    fn default() -> Self {
        Self {
            all: BTreeMap::new(),
            stop_failures: BTreeSet::new(),
            notices: Vec::new(),
            unseen: Vec::new(),
            listed: HashSet::new(),
            started_since: HashSet::new(),
            inferred: HashSet::new(),
            replayed: BTreeMap::new(),
            ended: Vec::new(),
            dismissed: Kept::new("notices.dismissed", 100),
            started_here: Kept::new("launches.started", 100),
            seen: Kept::new("launches.seen", 100),
            commands: Kept::new("launches.commands", 20),
            unanswered: None,
            settled: None,
            attempts: HashSet::new(),
            refused: BTreeSet::new(),
            change_request: false,
            sent: Vec::new(),
            drafts: BTreeMap::new(),
            taken: HashSet::new(),
            changing: None,
            changed_images: Vec::new(),
            touched: false,
            shown: BTreeMap::new(),
            shown_fields: HashMap::new(),
            kept: HashMap::new(),
        }
    }
}

impl Launches {
    /// The launch that started session `id`, if this device knows it. A conversation resumed has one
    /// for each time: the one that runs, else the last seen ended.
    pub fn of(&self, id: &str) -> Option<&str> {
        let of = self
            .all
            .values()
            .filter(|l| l.session.as_deref() == Some(id));
        let latest = of.max_by_key(|l| {
            let ended = self.ended.iter().position(|e| *e == l.id);
            (l.active(), ended, &l.id)
        });
        latest.map(|l| l.id.as_str())
    }

    /// ...if it can still be ended.
    pub fn to_end(&self, id: &str) -> Option<&str> {
        let of = self
            .all
            .values()
            .filter(|l| l.session.as_deref() == Some(id));
        let ends = of.filter(|l| l.active() || self.stop_failed(&l.id));
        ends.max_by_key(|l| (l.active(), &l.id))
            .map(|l| l.id.as_str())
    }

    /// Those that start or run.
    pub fn running(&self) -> impl Iterator<Item = Running<'_>> {
        let running = self.all.values().filter(|l| l.active());
        running.map(|l| Running {
            id: &l.id,
            agent: &l.agent,
            path: &l.path,
            session: l.session.as_deref(),
            starting: l.state == STARTING,
        })
    }

    pub fn stop_failed(&self, id: &str) -> bool {
        self.stop_failures.contains(id)
    }

    /// Whether launch `id` can still be ended. None for one this doesn't know.
    pub fn active(&self, id: &str) -> Option<bool> {
        self.all.get(id).map(Launch::active)
    }

    /// Where it was asked for, and whether in a new worktree.
    pub fn place(&self, id: &str) -> Option<(&str, bool)> {
        let launch = self.all.get(id)?;
        Some((&launch.path, launch.worktree))
    }

    /// What was asked for in the instruction of command `id`, with its images.
    pub fn sent_as(&self, id: &str) -> Option<(String, Vec<String>)> {
        let request = &self.sent.iter().find(|s| s.command == id)?.request;
        Some((request.0.text("prompt"), request.attachments()))
    }

    fn restore(&mut self, kept: &Object) {
        fn read<T: for<'a> Deserialize<'a>>(kept: &Object, name: &str) -> Option<T> {
            serde_json::from_value(kept.get(name)?.clone()).ok()
        }
        self.unanswered = read(kept, "launch.unanswered");
        self.settled = read(kept, "launch.settled");
        for list in [
            &mut self.dismissed,
            &mut self.started_here,
            &mut self.seen,
            &mut self.commands,
        ] {
            let was = kept.obj(list.name).map(|o| o.list("list"));
            let texts = was.into_iter().flatten().filter_map(Value::as_str);
            list.list = texts.map(str::to_owned).collect();
        }
        for o in kept
            .obj("launches.unseen")
            .into_iter()
            .flat_map(|o| o.objects("list"))
        {
            let Some(launch) = Launch::of(o) else {
                continue;
            };
            if o.on("inferred") {
                self.inferred.insert(launch.id.clone());
            }
            self.all.insert(launch.id.clone(), launch.clone());
            self.keep_unseen(launch);
        }
        // The app has these.
        self.kept = self.to_keep();
    }

    fn to_keep(&self) -> HashMap<&'static str, Value> {
        let lists = [
            &self.dismissed,
            &self.started_here,
            &self.seen,
            &self.commands,
        ];
        let list = |list: Value| match list.as_array() {
            Some(l) if !l.is_empty() => json!({"list": list}),
            _ => Value::Null,
        };
        let mut keep: HashMap<_, _> = lists
            .into_iter()
            .map(|kept| (kept.name, list(json!(kept.list))))
            .collect();
        let unseen = self.unseen.iter().map(|l| {
            let mut o = json!(l);
            o["inferred"] = self.inferred.contains(&l.id).into();
            o
        });
        keep.insert("launches.unseen", list(unseen.collect()));
        keep.insert("launch.unanswered", json!(self.unanswered));
        keep.insert("launch.settled", json!(self.settled));
        keep
    }

    pub fn keep_unanswered(&mut self, launch: Option<Unanswered>) {
        let command = |l: &Option<Unanswered>| l.as_ref().map(|l| l.command.clone());
        if command(&launch) != command(&self.unanswered) {
            self.attempts.clear();
        }
        self.unanswered = launch;
    }

    fn keep_unseen(&mut self, launch: Launch) {
        match self.unseen.iter_mut().find(|l| l.id == launch.id) {
            Some(was) => *was = launch,
            None => self.unseen.push(launch),
        }
        if self.unseen.len() > 20 {
            self.unseen.remove(0);
        }
    }

    fn unseen_here(&self, id: &str) -> bool {
        self.started_here.has(id) && !self.seen.has(id)
    }

    fn forget(&mut self) {
        self.keep_unanswered(None);
        self.settled = None;
        self.unseen.clear();
        for list in [
            &mut self.dismissed,
            &mut self.started_here,
            &mut self.seen,
            &mut self.commands,
        ] {
            list.list.clear();
        }
    }

    /// What the Mac says of a launch overrules what was inferred of it.
    fn overrule(&mut self, id: &str) {
        if self.inferred.remove(id) {
            self.unseen.retain(|l| l.id != id);
        }
    }

    fn saw_ended(&mut self, id: &str) {
        self.ended.retain(|e| e != id);
        self.ended.push(id.to_owned());
    }

    fn saw_failure(&mut self, id: &str) {
        self.unseen.retain(|l| l.id != id);
        // One only inferred isn't the Mac's reason: that may still come, and is shown.
        if !self.inferred.contains(id) {
            self.seen.add(id);
        }
    }

    fn put(&mut self, launch: Launch) {
        self.all.insert(launch.id.clone(), launch);
    }

    /// A notice with no session: about a launch that couldn't be stopped, say. Replayed too, when
    /// recent.
    pub fn told(&mut self, notice: Notice, seq: i64, at: i64, now: i64) {
        self.about_stop(&notice);
        self.touched = true;
        // One that says a stop succeeded only takes the failure's notice away.
        if notice.code != "launch.stopped"
            && now.saturating_sub(at) < RECENT
            && !self.dismissed.has(&seq.to_string())
            && self.notices.iter().all(|n| n.id != seq)
        {
            self.notices.push(HostNotice {
                id: seq,
                level: notice.level,
                text: notice.text.user(),
                launch: notice.launch,
            });
        }
    }

    pub fn about_stop(&mut self, notice: &Notice) {
        let Some(launch) = &notice.launch else {
            return;
        };
        self.touched = true;
        match &*notice.code {
            "launch.stop_failed" => {
                self.stop_failures.insert(launch.clone());
            }
            "launch.stopped" => {
                self.stop_failures.remove(launch);
                let about = |n: &&HostNotice| n.launch.as_ref() == Some(launch);
                let gone: Vec<_> = self.notices.iter().filter(about).map(|n| n.id).collect();
                gone.into_iter().for_each(|id| self.dismiss(id));
            }
            _ => {}
        }
    }

    fn dismiss(&mut self, notice: i64) {
        self.notices.retain(|n| n.id != notice);
        self.dismissed.add(&notice.to_string());
    }

    fn keep(&mut self, request: Request, id: Option<String>, command: String) {
        self.sent.retain(|s| s.command != command);
        self.sent.push(Sent {
            id,
            command,
            request,
        });
        if self.sent.len() > 8 {
            self.sent.remove(0);
        }
        // The images of a launch that failed, and can't be asked for again any more, go too.
        let mut drafts = std::mem::take(&mut self.drafts);
        drafts.retain(|id, _| !self.failed(id) || self.sent_with(id).is_some());
        self.drafts = drafts;
    }

    fn failed(&self, id: &str) -> bool {
        self.all.get(id).is_some_and(|l| l.state == FAILED)
    }

    fn sent_with(&self, id: &str) -> Option<&Sent> {
        let command = self.all.get(id).and_then(|l| l.command_id.as_ref());
        self.sent
            .iter()
            .find(|s| s.id.as_deref() == Some(id) || Some(&s.command) == command)
    }

    /// What was asked for with launch `id`, which failed. None when nothing was written with it, but
    /// for a copy.
    fn failed_request(&self, id: &str) -> Option<&Sent> {
        if !self.failed(id) {
            return None;
        }
        let sent = self.sent_with(id)?;
        let o = &sent.request.0;
        let written = o.some("prompt").is_some()
            || !o.list("attachments").is_empty()
            || o.some("draft").is_some()
            || self.drafts.get(id).is_some_and(|w| !w.images.is_empty());
        (written || o.on("copy")).then_some(sent)
    }

    fn change(&mut self, id: String) {
        let Some(sent) = self.failed_request(&id) else {
            return;
        };
        // Its images went with the launch: they are uploaded anew.
        self.settled = Some(Settled {
            command: sent.command.clone(),
            request: Some(sent.request.clone()),
            attachments_refused: true,
            ..Settled::default()
        });
        self.changed_images = self
            .drafts
            .get(&id)
            .map(|w| w.images.clone())
            .unwrap_or_default();
        if self.changing.as_ref().is_none_or(|c| c.launch != id) {
            self.changing = Some(Changing {
                launch: id,
                sent: None,
            });
        }
        self.change_request = true;
    }

    /// New Session sent what it has.
    pub fn sent_form(&mut self, command: &str) {
        if let Some(changing) = &mut self.changing {
            changing.sent = Some(command.to_owned());
        }
    }

    /// Whether this launch is what New Session has, not an earlier one unanswered until now.
    pub fn is_form(&self, command: &str) -> bool {
        self.changing
            .as_ref()
            .is_none_or(|c| c.sent.as_deref() == Some(command))
    }

    /// Whether launch `id` opened a conversation to be read: what was written with it was taken here.
    pub fn was_read(&self, id: &str) -> bool {
        self.taken.contains(id)
    }

    /// New Session is done with the request it had to change. `taken`: the Mac took it.
    /// A launch with these words has no answer, or was refused, and that wasn't read: they are kept
    /// with it.
    pub fn has_words(&self, words: &str) -> bool {
        let unanswered = self.unanswered.as_ref().map(|u| &u.request);
        let refused = self.settled.as_ref().and_then(|s| s.request.as_ref());
        unanswered
            .into_iter()
            .chain(refused)
            .any(|request| same(request.words().trim(), words.trim()))
    }

    /// Nothing asked for before is to be put in New Session.
    pub fn asks_anew(&self) -> bool {
        self.unanswered.is_none() && self.settled.is_none() && !self.change_request
    }

    pub fn changed_request(&mut self, taken: bool) {
        if let Some(changing) = self.changing.take()
            && taken
        {
            self.drafts.remove(&changing.launch);
        }
        self.changed_images.clear();
    }

    /// What the app hasn't been told yet. None for nothing.
    pub fn changes(&mut self) -> Result<Option<LaunchChanges>, Error> {
        if !std::mem::take(&mut self.touched) {
            return Ok(None);
        }
        let mut all = BTreeMap::new();
        for (id, launch) in &self.all {
            let mut o = serde_json::to_value(launch)?;
            // What was asked for can be put in New Session.
            if self.failed_request(id).is_some() {
                o["changeable"] = true.into();
            }
            all.insert(id.clone(), o);
        }
        let mut launches: BTreeMap<_, _> = all
            .iter()
            .filter(|(id, launch)| self.shown.get(*id) != Some(launch))
            .map(|(id, launch)| (id.clone(), launch.clone()))
            .collect();
        for id in self.shown.keys().filter(|id| !all.contains_key(*id)) {
            launches.insert(id.clone(), Value::Null);
        }
        self.shown = all;

        let unseen: Vec<_> = self.unseen.iter().map(|l| &l.id).collect();
        // The images this holds for later: the app lets go of the others.
        let drafts = self.drafts.values().flat_map(|w| &w.images);
        let held: BTreeSet<_> = drafts.chain(&self.changed_images).collect();
        let fields = [
            ("stop_failures", json!(self.stop_failures)),
            ("notices", serde_json::to_value(&self.notices)?),
            ("unseen", json!(unseen)),
            ("unanswered", json!(self.unanswered)),
            ("settled", json!(self.settled)),
            ("change_request", self.change_request.into()),
            ("held_images", json!(held)),
        ];
        let kept = self.to_keep();
        let changes = LaunchChanges {
            launches,
            set: changed(&self.shown_fields, fields.clone()),
            kept: changed(&self.kept, kept.clone()),
        };
        self.shown_fields = fields.into();
        self.kept = kept;
        Ok(Some(changes))
    }
}

/// Those of `now` that differ from what they were, which is null for one never told.
pub(crate) fn changed(
    was: &HashMap<&'static str, Value>,
    now: impl IntoIterator<Item = (&'static str, Value)>,
) -> BTreeMap<&'static str, Value> {
    now.into_iter()
        .filter(|(name, value)| was.get(name).unwrap_or(&Value::Null) != value)
        .collect()
}

impl Host {
    // What the Mac says

    /// After its sessions are read.
    pub(crate) fn launches_listed(&mut self, o: &Object) {
        let launches: Vec<_> = o.objects("launches").filter_map(Launch::of).collect();
        let sessions = o.objects("sessions").filter_map(Summary::of);
        // A bound launch whose session is open but not used from devices isn't listed, yet still
        // runs.
        let open: Vec<_> = sessions.filter(|s| !s.closed()).collect();
        let named = open.iter().filter_map(|s| s.launch_id());
        self.launches.listed = launches
            .iter()
            .map(|l| &*l.id)
            .chain(named)
            .map(str::to_owned)
            .collect();
        self.launches.started_since.clear();
        for launch in launches {
            self.claim(&launch);
            self.launches.overrule(&launch.id);
            self.launches.put(launch);
        }
        // Bound while this device was away: its open session names it.
        for s in open {
            let known = &mut self.launches;
            let Some(launch) = s.launch_id().and_then(|id| known.all.get(id)) else {
                continue;
            };
            if launch.state != STARTING && !known.inferred.contains(&launch.id) {
                continue;
            }
            let bound = Launch {
                reason: None,
                detail: None,
                ..launch.clone().bound_to(&s)
            };
            known.overrule(&bound.id);
            known.put(bound);
        }
        self.launches.touched = true;
    }

    pub(crate) fn launches_caught_up(&mut self) {
        let known = &mut self.launches;
        // One whose binding was replayed, and that isn't listed, started and has ended since, unless
        // the replay said how it ended.
        for (id, bound) in std::mem::take(&mut known.replayed) {
            if known.listed.contains(&id) {
                known.all.entry(id).or_insert(bound);
            } else if !known.started_since.contains(&id)
                && known.all.get(&id).is_none_or(Launch::active)
            {
                known.overrule(&id);
                known.inferred.insert(id.clone());
                known.put(bound.in_state(ENDED));
                known.saw_ended(&id);
            }
        }
        // Active when last seen, but not any more, and the replay didn't say how it ended.
        let lost: Vec<_> = known
            .all
            .values()
            .filter(|l| {
                l.active() && !known.listed.contains(&l.id) && !known.started_since.contains(&l.id)
            })
            .cloned()
            .collect();
        for launch in lost {
            known.inferred.insert(launch.id.clone());
            known.saw_ended(&launch.id);
            if launch.state == STARTING {
                let failed = launch.in_state(FAILED).because("app_ended_while_away");
                if known.unseen_here(&failed.id) {
                    known.keep_unseen(failed.clone());
                }
                known.put(failed);
            } else {
                known.put(launch.in_state(ENDED));
            }
        }
        self.settle_copies();
        self.trim();
        self.launches.touched = true;
    }

    pub(crate) fn launch_updated(&mut self, launch: Launch) {
        self.launches.touched = true;
        self.claim(&launch);
        let replaying = self.replaying;
        let known = &mut self.launches;
        let id = launch.id.clone();
        // Replayed history can't make a launch active: the welcome is newer for one it lists, and one
        // it doesn't list has ended since.
        if replaying && launch.active() && !known.started_since.contains(&id) {
            let settled = known.settled.as_ref().and_then(|s| s.launch.as_ref());
            let ours = known.all.contains_key(&id)
                || known.listed.contains(&id)
                || known.started_here.has(&id)
                || settled == Some(&id);
            if launch.state == BOUND && ours {
                known.replayed.insert(id, launch);
            }
            return;
        }
        known.replayed.remove(&id);
        let news = !known.failed(&id) || known.inferred.contains(&id);
        known.overrule(&id);
        if launch.state == FAILED && known.unseen_here(&id) && news {
            known.keep_unseen(launch.clone());
        }
        let active = launch.active();
        known.put(launch);
        if !active {
            known.saw_ended(&id);
            if !replaying {
                self.trim();
            }
        }
        self.settle_copies();
    }

    /// One this device sent is its own, also when the answer never came; for the unanswered one, the
    /// update is the Mac's answer.
    fn claim(&mut self, launch: &Launch) {
        let Some(command) = &launch.command_id else {
            return;
        };
        let known = &mut self.launches;
        let waiting = known.unanswered.clone().filter(|w| w.command == *command);
        if !known.commands.has(command) && waiting.is_none() {
            return;
        }
        known.started_here.add(&launch.id);
        if let Some(waiting) = waiting {
            self.took(waiting, &launch.id);
        }
    }

    /// The Mac took the unanswered launch.
    fn took(&mut self, waiting: Unanswered, launch: &str) {
        if let Some(form) = &mut self.form {
            form.went_out(&waiting.request.words());
        }
        self.launches.keep_unanswered(None);
        self.launches.settled = Some(Settled {
            command: waiting.command,
            launch: Some(launch.to_owned()),
            ..Settled::default()
        });
        if let Some(draft) = waiting.request.0.string("draft") {
            self.give_draft(draft, launch, Vec::new());
        }
    }

    /// Keeps the latest launches that have ended, beside those still in use.
    fn trim(&mut self) {
        let known = &mut self.launches;
        let all = &known.all;
        known
            .ended
            .retain(|id| all.get(id).is_some_and(|l| !l.active()));
        let open: Vec<_> = self
            .sessions
            .values()
            .map(|shown| shown.session.summary())
            .filter(|s| !s.closed())
            .collect();
        let settled = known.settled.as_ref().and_then(|s| s.launch.as_deref());
        let used: HashSet<&str> = open
            .iter()
            .filter_map(|s| s.launch_id())
            .chain(known.unseen.iter().map(|l| &*l.id))
            .chain(known.stop_failures.iter().map(String::as_str))
            .chain(settled)
            .collect();
        let of_open = |l: &Launch| open.iter().any(|s| l.session.as_deref() == Some(s.id()));
        let unused: Vec<_> = known
            .ended
            .iter()
            .filter(|id| !used.contains(id.as_str()) && !known.all.get(*id).is_some_and(of_open))
            .cloned()
            .collect();
        for id in &unused[..unused.len().saturating_sub(50)] {
            known.all.remove(id);
            known.ended.retain(|e| e != id);
            known.inferred.remove(id);
        }
    }

    // What this device does

    pub(crate) fn does_for_launches(&mut self, what: HostDo) {
        let known = &mut self.launches;
        known.touched = true;
        match what {
            HostDo::Kept(kept) => {
                known.restore(&kept);
                if let Some(drafts) = kept.get("drafts") {
                    self.drafts.restore(drafts);
                }
            }
            HostDo::Forget {} => {
                known.forget();
                self.drafts.forget();
            }
            HostDo::Dismiss { notice } => known.dismiss(notice),
            HostDo::SawFailure { launch } => known.saw_failure(&launch),
            HostDo::Sending { attempt, command } => {
                if known
                    .unanswered
                    .as_ref()
                    .is_some_and(|u| u.command == command)
                {
                    known.attempts.insert(attempt);
                }
                known.commands.add(&command);
            }
            HostDo::Keep {
                request,
                launch,
                command,
            } => known.keep(request, launch, command),
            HostDo::GiveDraft {
                text,
                launch,
                images,
            } => self.give_draft(text, &launch, images),
            HostDo::Accepted {
                launch,
                agent,
                path,
                worktree,
                resent,
            } => self.accepted(starting(launch, agent, path, worktree), resent),
            HostDo::Late {
                id,
                command,
                launch,
                refusal,
                attachments_refused,
            } => self.late(&id, &command, launch, refusal, attachments_refused),
            HostDo::Change { launch } => known.change(launch),
            HostDo::ChangeSeen {} => known.change_request = false,
        }
    }

    /// A launch the Mac took, until its first update arrives, which may already have. For one
    /// `resent`, unknown here and not in the welcome, the answer is likely a stored one, for a launch
    /// that isn't active now: it shows as ended until an event says otherwise.
    fn accepted(&mut self, launch: Launch, resent: bool) {
        let known = &mut self.launches;
        let id = launch.id.clone();
        known.started_since.insert(id.clone());
        known.started_here.add(&id);
        if let Some(is) = known.all.get(&id).cloned() {
            // Its failure came first.
            if is.state == FAILED && known.unseen_here(&id) {
                known.keep_unseen(is);
            }
            return;
        }
        let session = self
            .sessions
            .values()
            .map(|shown| shown.session.summary())
            .find(|s| s.launch_id() == Some(&*id) && !s.closed());
        let now = if let Some(session) = session {
            launch.bound_to(session)
        } else if resent && !self.replaying && !known.listed.contains(&id) {
            known.inferred.insert(id.clone());
            known.saw_ended(&id);
            launch.in_state(ENDED).because("app_not_running")
        } else {
            launch
        };
        known.put(now);
    }

    fn late(
        &mut self,
        id: &str,
        command: &str,
        launch: Option<String>,
        refusal: Text,
        attachments_refused: bool,
    ) {
        let known = &mut self.launches;
        let Some(waiting) = known.unanswered.clone() else {
            return;
        };
        let its = if command.is_empty() {
            known.attempts.contains(id)
        } else {
            command == waiting.command
        };
        if !its {
            return;
        }
        if attachments_refused {
            known.refused.extend(waiting.request.attachments());
        }
        if let Some(launch) = launch {
            let o = &waiting.request.0;
            let started = starting(
                launch.clone(),
                o.text("agent"),
                o.text("path"),
                o.on("worktree"),
            );
            self.launches.keep_unanswered(None);
            self.accepted(started, true);
            self.took(waiting, &launch);
        } else {
            known.keep_unanswered(None);
            known.settled = Some(Settled {
                command: waiting.command,
                launch: None,
                refusal: Some(refusal),
                request: Some(waiting.request),
                attachments_refused,
            });
        }
    }

    pub(crate) fn give_draft(&mut self, text: String, launch: &str, images: Vec<String>) {
        let known = &mut self.launches;
        let first = known.taken.insert(launch.to_owned());
        let mut written = known
            .drafts
            .get(launch)
            .cloned()
            .unwrap_or_else(|| Written {
                text: if first { text } else { String::new() },
                images: Vec::new(),
            });
        written.images.extend(images);
        if written.text.is_empty() && written.images.is_empty() {
            return;
        }
        known.drafts.insert(launch.to_owned(), written);
        self.give_drafts();
    }

    /// To the sessions that are here by now.
    pub(crate) fn give_drafts(&mut self) {
        for (id, written) in std::mem::take(&mut self.launches.drafts) {
            let session = self.launches.all.get(&id).and_then(|l| l.session.clone());
            if let Some(session) = session.and_then(|id| self.session(&id)) {
                session.given(&written.text, written.images);
                self.launches.touched = true;
            } else {
                self.launches.drafts.insert(id, written);
            }
        }
    }

    // Copies

    /// The Mac took the copy session `s` waits for.
    pub(crate) fn wait_for_copy(&mut self, s: &str, launch: String, sent: CopySent) {
        if let Some(session) = self.session(s) {
            session.copy.sent = Some(sent);
            session.copy.launch = Some(launch);
            session.copy.shown.starting = true;
        }
        // It may be there already.
        self.settle_copies();
    }

    /// Settles the copies sessions wait for, as their launches went.
    fn settle_copies(&mut self) {
        self.give_drafts();
        for shown in self.sessions.values_mut() {
            let known = &mut self.launches;
            let session = &mut shown.session;
            let Some(sent) = session.copy.sent.clone() else {
                continue;
            };
            // The Mac may have taken it, though its answer was lost.
            let id = session.copy.launch.clone().or_else(|| {
                let mut all = known.all.values();
                let its = all.find(|l| l.command_id.as_ref() == Some(&sent.command))?;
                Some(its.id.clone())
            });
            let Some(id) = id else {
                continue;
            };
            shown.touched = true;
            session.copy.launch = Some(id.clone());
            let Some(launch) = known.all.get(&id) else {
                continue;
            };
            if launch.state == STARTING {
                session.copy.shown.starting = true;
            } else if launch.state == BOUND || launch.state == ENDED && launch.session.is_some() {
                // Also one that has ended since: it had started, with its instruction.
                session.copied(&sent.draft, sent.images);
                session.copy.shown.opened = Some(id);
                session.copy.over();
            } else {
                // What was written stays. Its images were taken by the launch.
                session.images.forget();
                let detail = Object::from_iter([("code".to_owned(), "app_not_running".into())]);
                session.copy.shown.error = launch.why().or_else(|| crate::text::known(&detail));
                session.copy.over();
                // Said by the session that waited.
                known.saw_failure(&id);
                known.touched = true;
            }
        }
    }
}

fn starting(id: String, agent: String, path: String, worktree: bool) -> Launch {
    Launch {
        id,
        agent,
        path,
        worktree,
        state: STARTING.to_owned(),
        device: String::new(),
        session: None,
        reason: None,
        detail: None,
        attach_hint: None,
        command_id: None,
        settings: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_is_the_same_by_what_the_mac_is_sent() {
        let request = |fields: Value| serde_json::from_value::<Request>(fields).unwrap();
        let first = request(json!({"agent": "codex", "prompt": "caf\u{e9}", "draft": "a"}));
        let again = request(json!({"agent": "codex", "prompt": "cafe\u{301}", "draft": "b"}));
        let other = request(json!({"agent": "codex", "prompt": "cafe"}));
        let more = request(json!({"agent": "codex", "prompt": "caf\u{e9}", "cwd": "/src"}));
        assert!(first.same(&again) && !first.same(&other));
        assert!(!first.same(&more) && !more.same(&first));
        let mut attempts = Attempts::default();
        let id = attempts.command(&first);
        assert_eq!(attempts.command(&again), id);
        assert_ne!(attempts.command(&other), id);
    }
}
