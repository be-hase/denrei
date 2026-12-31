//! What the apps make of the Mac's messages, the same on every platform: the sessions, their
//! timelines, what waits to be sent, the slash commands, what runs in the background, the launches,
//! New Session, and what may be done with a session. No screen, no connection, no clock, no storage
//! and no language of its own.
//!
//! An app has a [`Host`] for each paired Mac. It hands over what the Mac says and what the user
//! does, as JSON ([`Host::call`]), and gets back what changed, to be shown: the fields of a session
//! that are others now, the changes of its rows and of how they are laid out, the launches, and
//! what the app is to keep for the next [`Host`] of the same Mac. A text comes as its key in the
//! apps' string catalogs ([`Text`]), for the app to translate.
//!
//! What depends on nothing but what is asked needs no [`Host`]: [`ask`].

mod commands;
mod compose;
mod drafts;
mod ends;
mod event;
mod form;
mod images;
mod json;
mod launches;
mod layout;
mod markdown;
mod may;
mod past;
mod projects;
mod refusal;
mod resume;
mod rows;
mod rules;
mod session;
mod settings;
mod side;
mod tasks;
mod text;

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Error, Value};

use compose::ComposerCall;
use drafts::Drafts;
use ends::End;
use event::{AsSent, Body, Event, PromptCommand, Summary};
use form::{Form, FormCall, FormChanges, Going};
use images::{ImageChanges, Images, Uploaded};
use json::{Object, Read};
use launches::{CopySent, HostDo, LaunchChanges, Launches, Request};
use layout::Splice;
use may::Mac;
use resume::{Resume, ResumeCall, ResumeChanges};
use rows::Change;
use session::{Session, View};
use tasks::TasksDo;
pub use text::{Hole, Text};

fn new_id() -> String {
    uuid::Uuid::now_v7().to_string()
}

/// What is asked: `message`, one of the Mac's, or something done here. The message is read apart, as
/// it was sent.
#[derive(Deserialize)]
struct Call {
    /// The device's clock, in milliseconds.
    now: i64,
    /// The session it is about, but for a message, which says so itself.
    s: Option<String>,
    /// The images in the composer of the session a message is about.
    #[serde(default)]
    images: Images,
    #[serde(rename = "do")]
    what: Option<Do>,
    /// Something done about the Mac's launches.
    launches: Option<HostDo>,
    /// ...or in New Session.
    form: Option<FormCall>,
    /// ...or in the Resume sheet.
    resume: Option<ResumeCall>,
    /// What the app knows of the Mac, as it is now.
    mac: Option<Mac>,
}

/// Something the user did in a session, or the app for them.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Do {
    /// The composer has `text`.
    Write {
        text: String,
    },
    /// Words and images written elsewhere for it: they go after what the composer has.
    Given {
        text: String,
        images: Vec<String>,
    },
    /// Something in the composer.
    Composer(ComposerCall),
    /// An instruction goes out: the command to send it with.
    Attempt {
        text: String,
        attachments: Vec<String>,
        command: Option<PromptCommand>,
    },
    HandedOver {
        id: String,
        text: String,
        attachments: Vec<String>,
        command: Option<PromptCommand>,
        draft: String,
    },
    Settled {
        id: String,
    },
    Refused {
        id: String,
    },
    Unanswered {
        id: String,
        draft: String,
        images: Option<Uploaded>,
    },
    Resending {
        id: String,
        text: String,
    },
    CancelBegan {
        id: String,
    },
    CancelAnswered {
        id: String,
    },
    /// A command of the Mac's denrei goes out.
    Sending {
        name: String,
        args: String,
    },
    CommandTaken {
        id: String,
    },
    CommandFailed {
        id: String,
        refused: bool,
    },
    RunningNotice {
        name: String,
        id: String,
    },
    Notice {
        text: Text,
        level: String,
    },
    /// The tool calls whose details show in the timeline, and the folds that are open there.
    Opens {
        ids: HashSet<String>,
    },
    /// The Mac's slash commands are wanted. `old`: only if there are none, or they are old.
    LoadCommands {
        old: bool,
    },
    CommandsListed {
        #[serde(default)]
        data: Object,
    },
    /// The Mac is too old to list them.
    CommandsUnsupported {},
    CommandsFailed {
        why: Text,
    },
    /// What the composer has is sent: as what?
    Instruction {},
    /// The Mac listed its conversation among the past ones, with this title. The session may not
    /// be here yet.
    Listed {
        title: Option<String>,
    },
    SideShown {
        on: bool,
    },
    SideUnread {},
    SideBegin {
        question: String,
    },
    SideFailed {
        id: String,
        why: Text,
    },
    SideRemove {
        id: String,
    },
    SideClear {},
    SideForget {
        side: String,
    },
    SideNotCleared {
        side: String,
    },
    /// Continue in a Copy was tapped.
    CopyBegin {},
    /// The command to ask for it with.
    CopyCommand {
        request: Request,
    },
    /// The request was handed to the channel.
    CopySent(CopySent),
    /// The Mac took it, and makes it with `launch`.
    CopyTaken {
        launch: String,
        sent: CopySent,
    },
    /// It didn't go through. `attachments`: the Mac couldn't use the images as uploaded.
    CopyFailed {
        refused: bool,
        attachments: bool,
        why: Option<Text>,
    },
    CopyOpenedSeen {},
    CopyErrorSeen {},
    /// Background Tasks is opened. The answer is its number, by which the app says what is done
    /// in it.
    TasksOpened {},
    Tasks {
        n: u64,
        what: TasksDo,
    },
}

/// What changed in one session.
#[derive(Serialize)]
struct Changed {
    s: String,
    /// The fields of its [`View`] that are others now.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    set: BTreeMap<&'static str, Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    rows: Vec<Change>,
    /// How the rows are laid out by then.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    layout: Vec<Splice>,
    #[serde(skip_serializing_if = "ImageChanges::is_empty")]
    images: ImageChanges,
}

impl Changed {
    fn is_empty(&self) -> bool {
        self.set.is_empty()
            && self.rows.is_empty()
            && self.layout.is_empty()
            && self.images.is_empty()
    }

    /// Whether End Sessions may list the session otherwise now ([`ends::ends`]).
    fn for_ends(&self) -> bool {
        let of = ["summary", "title", "may"];
        of.iter().any(|field| self.set.contains_key(field))
    }
}

#[derive(Serialize)]
struct Answer<'a> {
    answer: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    launches: Option<LaunchChanges>,
    #[serde(skip_serializing_if = "Option::is_none")]
    form: Option<FormChanges>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resume: Option<ResumeChanges>,
    /// What End Sessions lists, when it is another than before.
    #[serde(skip_serializing_if = "Option::is_none")]
    ends: Option<&'a [End]>,
    /// What is written and not sent, for the app to keep in place of what it has.
    #[serde(skip_serializing_if = "Option::is_none")]
    drafts: Option<Value>,
    changes: Vec<Changed>,
}

struct Shown {
    session: Session,
    /// As the app has it.
    view: View,
    touched: bool,
}

/// One paired Mac: its sessions.
#[derive(Default)]
pub struct Host {
    sessions: BTreeMap<String, Shown>,
    launches: Launches,
    /// New Session, while it is open, or was when the lock closed it.
    form: Option<Form>,
    /// How many were opened.
    forms: u64,
    /// The Resume sheet, while it is open.
    resume: Option<Resume>,
    resumes: u64,
    /// The launches on their way, by their commands.
    going: HashMap<String, Going>,
    mac: Mac,
    /// The Mac answers side questions, and can take an instruction out of its queue.
    side_chat: bool,
    prompt_cancel: bool,
    /// Between `welcome` and `caught_up`: events are history and don't change state.
    replaying: bool,
    /// The titles of past conversations, by the id of the session each would be.
    titles: HashMap<String, String>,
    /// What End Sessions lists, as the app has it.
    ends: Vec<End>,
    drafts: Drafts,
}

/// A question whose answer depends on nothing but what is in it.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Question {
    /// What a text of the Mac's says to the user, by what its `detail` says: null for one this
    /// version doesn't know, which is shown as it came.
    Text(Object),
    Settings(Box<settings::Ask>),
    /// What a list says of a conversation something at the Mac has.
    AtMac(Object),
    /// Which titles a search finds: true or false for each.
    Search(text::Search),
    /// What ending several sessions does.
    EndsSay(ends::Chosen),
    /// What the user is told when something asked of a Mac didn't work.
    Refusal(refusal::Refusal),
    /// The directories agents were used in last on a Mac, of those it lists for each.
    Recent(Vec<form::UsedIn>),
    /// The project of each working directory of a list of sessions.
    Projects(Vec<String>),
    /// `app` or `mac`: which side is too old for the other, by the error of a connection.
    Outdated(Object),
    /// Where on the way to the Mac, through another one or not, connecting failed with `error`.
    Broke {
        error: Object,
        hub: bool,
    },
    /// What to do about a launch that failed for `reason`, if this knows.
    Advice {
        agent: String,
        reason: String,
    },
}

/// Answers one [`Question`]. Fails for one it can't read.
pub fn ask(question: &[u8]) -> Result<Vec<u8>, Error> {
    match serde_json::from_slice(question)? {
        Question::Text(detail) => serde_json::to_vec(&text::known(&detail)),
        Question::Settings(ask) => serde_json::to_vec(&settings::ask(*ask)?),
        Question::AtMac(mac) => serde_json::to_vec(&past::label(Some(&mac))),
        Question::Search(search) => serde_json::to_vec(&search.found()),
        Question::EndsSay(chosen) => serde_json::to_vec(&ends::says(&chosen)),
        Question::Refusal(refusal) => serde_json::to_vec(&refusal.text()),
        Question::Recent(lists) => serde_json::to_vec(&form::recent(&lists)),
        Question::Projects(cwds) => serde_json::to_vec(&projects::projects(&cwds)),
        Question::Outdated(error) => serde_json::to_vec(&refusal::outdated(&error)),
        Question::Broke { error, hub } => serde_json::to_vec(&refusal::broke(&error, hub)),
        Question::Advice { agent, reason } => serde_json::to_vec(&refusal::advice(&agent, &reason)),
    }
}

impl Host {
    /// Takes one [`Call`], and gives its answer with what changed. Fails for one it can't read,
    /// and nothing is changed then.
    pub fn call(&mut self, json: &str) -> Result<Vec<u8>, Error> {
        let call: Call = serde_json::from_str(json)?;
        let mut answer = Value::Null;
        let (mut form, mut told) = (false, false);
        let mut fields = json::fields(json).into_iter();
        if let Some((_, message)) = fields.find(|(key, _)| key == "message") {
            self.message(message, call.images, call.now);
        } else if let (Some(s), Some(what)) = (call.s, call.what) {
            answer = self.does(&s, what, call.now)?;
        } else if let Some(what) = call.launches {
            self.does_for_launches(what);
        } else if let Some(done) = call.form {
            form = true;
            answer = self.does_in_form(done, call.now)?;
        } else if let Some(done) = call.resume {
            answer = self.does_in_resume(done)?;
        } else if let Some(mac) = call.mac
            && mac != self.mac
        {
            self.mac = mac;
            (form, told) = (true, true);
            self.all().for_each(drop);
        }
        let launches = self.launches.changes()?;
        if launches.is_some() {
            form = true;
            // Which launch started a session may be another now, and what may be done with it.
            self.all().for_each(drop);
        }
        let unanswered = self.launches.unanswered.is_some();
        let shown = self.form.as_mut().filter(|_| form);
        let form = shown.and_then(|f| f.changes(&self.mac, unanswered));
        let drafts = self.drafts_to_keep(call.now)?;
        let (known, mac) = (&self.launches, &self.mac);
        let mut changes = self
            .sessions
            .iter_mut()
            .filter(|(_, shown)| shown.touched)
            .map(|(s, shown)| shown.changed(s, known, mac))
            .collect::<Result<Vec<_>, _>>()?;
        let resume = self.resume_changes();
        let looked = told || launches.is_some() || changes.iter().any(Changed::for_ends);
        changes.retain(|changed| !changed.is_empty());
        let mut ends = None;
        if looked {
            let now = ends::ends(self);
            if now != self.ends {
                self.ends = now;
                ends = Some(&*self.ends);
            }
        }
        serde_json::to_vec(&Answer {
            answer,
            launches,
            form,
            resume,
            ends,
            drafts,
            changes,
        })
    }

    fn session(&mut self, id: &str) -> Option<&mut Session> {
        let shown = self.sessions.get_mut(id)?;
        shown.touched = true;
        Some(&mut shown.session)
    }

    fn all(&mut self) -> impl Iterator<Item = &mut Session> {
        self.sessions.values_mut().map(|shown| {
            shown.touched = true;
            &mut shown.session
        })
    }

    fn message(&mut self, json: &str, images: Images, now: i64) {
        let mut sent = AsSent::default();
        let mut fields = Object::new();
        for (key, value) in json::fields(json) {
            match &*key {
                "input" => sent.input = Some(value),
                "session_rules" => sent.session_rules = Some(value),
                _ => {
                    if let Ok(value) = serde_json::from_str(value) {
                        fields.insert(key, value);
                    }
                }
            }
        }
        let o = &fields;
        match o.str("t") {
            Some("welcome") => {
                if let Some(host) = o.obj("host") {
                    self.welcomed(o, host, now);
                }
            }
            Some("caught_up") => {
                self.replaying = false;
                self.all().for_each(Session::caught_up);
                self.launches_caught_up();
                self.drop_old_drafts(now);
            }
            Some("event") => {
                if let Some(event) = Event::of(o, &sent, json) {
                    self.happened(event, images, now);
                }
            }
            Some("side.partial") => {
                if let (Some(s), Some(_), Some(id), Some(text)) = (
                    o.str("s"),
                    o.str("side"),
                    o.str("command_id"),
                    o.str("text"),
                ) && let Some(session) = self.session(s)
                {
                    session.side.partial(id, text);
                }
            }
            _ => {}
        }
    }

    fn welcomed(&mut self, o: &Object, host: &Object, now: i64) {
        self.replaying = true;
        self.side_chat = host.on("side_chat");
        self.prompt_cancel = host.on("prompt_cancel");
        let (side_chat, prompt_cancel) = (self.side_chat, self.prompt_cancel);
        for session in self.all() {
            session.side.offered = side_chat;
            session.cancels = prompt_cancel;
        }
        // A session may have been named, and its name cleared, meanwhile.
        self.titles.clear();
        let mut listed = Vec::new();
        for summary in o.objects("sessions").filter_map(Summary::of) {
            let id = summary.id().to_owned();
            if !self.sessions.contains_key(&id) {
                self.add(summary.clone());
            }
            if let Some(session) = self.session(&id) {
                session.welcomed(summary, now);
            }
            listed.push(id);
        }
        // The Mac lists open sessions only: one missing has closed meanwhile.
        for (id, shown) in &mut self.sessions {
            if !listed.contains(id) {
                shown.touched = true;
                shown.session.mark_closed();
            }
        }
        for (id, reason) in o.obj("gaps").into_iter().flatten() {
            if !(reason.is_object() || reason.is_array())
                && let Some(session) = self.session(id)
            {
                session.gap(reason.as_str() == Some("reset"), now);
            }
        }
        self.launches_listed(o);
    }

    fn add(&mut self, summary: Summary) {
        let id = summary.id().to_owned();
        let mut session = Session::new(summary);
        session.side.offered = self.side_chat;
        session.cancels = self.prompt_cancel;
        let title = self.titles.remove(&id);
        // Of one the user named, it may be that name.
        if !session.named() {
            session.set_conversation_title(title);
        }
        let shown = Shown {
            session,
            view: View::default(),
            touched: true,
        };
        self.sessions.insert(id.clone(), shown);
        self.write_again(&id);
    }

    fn happened(&mut self, event: Event, images: Images, now: i64) {
        if event.s.is_empty() {
            match event.body {
                Body::Launch(launch) => self.launch_updated(*launch),
                Body::Notice(notice) => self.launches.told(notice, event.seq, event.at, now),
                _ => {}
            }
            return;
        }
        if let Body::Notice(notice) = &event.body {
            self.launches.about_stop(notice);
        }
        let new = !self.sessions.contains_key(&event.s);
        if let Body::Updated(summary) = &event.body
            && !self.sessions.contains_key(&event.s)
        {
            self.add(summary.clone());
            // Replayed, so not in the welcome's list: it has closed.
            if self.replaying
                && let Some(session) = self.session(summary.id())
            {
                session.mark_closed();
            }
        }
        let undelivered = match &event.body {
            Body::Prompt(p) if !new && matches!(&*p.state, "discarded" | "rejected") => {
                let id = &p.command_id;
                self.launches.sent_as(id).map(|sent| (id.clone(), sent))
            }
            _ => None,
        };
        let live = !self.replaying;
        if let Some(session) = self.session(&event.s) {
            session.images = images;
            // What a launch was sent with wasn't delivered: its row says so, with the words.
            if let Some((id, (text, attachments))) = undelivered {
                session.launched_with(id, text, attachments);
            }
            session.apply(event, live, now);
        }
        if new {
            self.give_drafts();
        }
    }

    /// The Mac listed the conversation of session `s`, which may not be here yet, with this title.
    fn listed(&mut self, s: &str, title: Option<String>) {
        match self.session(s) {
            Some(session) if session.named() => {}
            Some(session) => session.set_conversation_title(title),
            None => {
                if let Some(title) = title {
                    self.titles.insert(s.to_owned(), title);
                }
            }
        }
    }

    fn does(&mut self, s: &str, what: Do, now: i64) -> Result<Value, Error> {
        if let Do::Listed { title } = what {
            self.listed(s, title);
            return Ok(Value::Null);
        }
        if let Do::Composer(call) = what {
            return self.does_in_composer(s, call, now);
        }
        if let Do::CopyTaken { launch, sent } = what {
            self.wait_for_copy(s, launch, sent);
            return Ok(Value::Null);
        }
        let Some(session) = self.session(s) else {
            return Ok(Value::Null);
        };
        match what {
            Do::Write { text } => session.draft = text,
            Do::Given { text, images } => session.given(text.trim(), images),
            Do::Attempt {
                text,
                attachments,
                command,
            } => {
                let attempt = session.attempt(text, attachments, command, now);
                return serde_json::to_value(attempt);
            }
            Do::HandedOver {
                id,
                text,
                attachments,
                command,
                draft,
            } => session.handed_over(id, text, attachments, command, draft),
            Do::Settled { id } => session.settled(&id),
            Do::Refused { id } => session.refused(&id),
            Do::Unanswered { id, draft, images } => {
                return Ok(session.unanswered_as(id, draft, images).into());
            }
            Do::Resending { id, text } => session.resending(&id, text),
            Do::CancelBegan { id } => session.cancel_began(id),
            Do::CancelAnswered { id } => session.cancel_answered(&id),
            Do::Sending { name, args } => return Ok(session.sending(name, args, now).into()),
            Do::CommandTaken { id } => session.command_taken(&id),
            Do::CommandFailed { id, refused } => session.command_failed(&id, refused),
            Do::RunningNotice { name, id } => session.running_notice(&name, &id, now),
            Do::Notice { text, level } => session.local_notice(text, &level, now),
            Do::Listed { .. } | Do::Composer(_) | Do::CopyTaken { .. } => {}
            Do::Opens { ids } => session.rows.opens(ids),
            Do::LoadCommands { old } => return Ok(session.commands.load(old, now).into()),
            Do::CommandsListed { data } => session.commands.listed(&data, now),
            Do::CommandsUnsupported {} => {
                let launched = session.summary().surface() == "launched";
                session.commands.unsupported(launched, now);
            }
            Do::CommandsFailed { why } => session.commands.failed(why),
            Do::Instruction {} => return serde_json::to_value(session.instruction()),
            Do::CopyBegin {} => session.copy.begin(),
            Do::CopyCommand { request } => return Ok(session.copy.command(&request).into()),
            Do::CopySent(sent) => session.copy.sent(sent),
            Do::CopyFailed {
                refused,
                attachments,
                why,
            } => {
                if session.copy.failed(refused, attachments, why) {
                    session.images.forget();
                }
            }
            Do::CopyOpenedSeen {} => session.copy.opened_seen(),
            Do::CopyErrorSeen {} => session.copy.error_seen(),
            Do::TasksOpened {} => return Ok(session.tasks.open().into()),
            Do::Tasks { n, what } => {
                let claude = session.summary().agent() == "claude";
                return serde_json::to_value(session.tasks.does(n, what, claude));
            }
            Do::SideShown { on } => session.side.show(on),
            Do::SideUnread {} => session.side.open_unread(),
            Do::SideBegin { question } => {
                return serde_json::to_value(session.side.begin(question));
            }
            Do::SideFailed { id, why } => session.side.failed(&id, why),
            Do::SideRemove { id } => session.side.remove(&id),
            Do::SideClear {} => return Ok(session.side.clear().into()),
            Do::SideForget { side } => session.side.forget(&side),
            Do::SideNotCleared { side } => return Ok(session.side.not_cleared(&side).into()),
        }
        Ok(Value::Null)
    }
}

impl Shown {
    fn changed(&mut self, s: &str, launches: &Launches, mac: &Mac) -> Result<Changed, Error> {
        self.touched = false;
        let may = may::may(s, &self.session, launches, mac);
        let view = self.session.view(may, mac.online);
        let set = view.since(&self.view)?;
        self.view = view;
        let running = self.session.turn_runs();
        Ok(Changed {
            s: s.to_owned(),
            set,
            rows: self.session.rows.take_changes(),
            layout: self.session.rows.lay(running),
            images: std::mem::take(&mut self.session.images).into_changes(),
        })
    }
}
