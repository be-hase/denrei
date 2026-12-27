//! The Resume sheet as it is filled in (docs/spec/07-ios-app.md#resuming): an ended session's
//! conversation, started again from this device as a launch in its directory.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};
use serde_json::{Error, Value, json};

use crate::Host;
use crate::form::TakeOver;
use crate::json::{Object, Read};
use crate::launches::{Attempts, Request, changed};
use crate::may::Mac;
use crate::past::{Page, hold, opens};
use crate::session::{View, file_name};
use crate::settings::{Choice, Draft};
use crate::text::{Text, tr};

/// The most pages one look asks for: a conversation used lately is on the first.
const PAGES: u32 = 5;

/// What the user or the app does in the sheet.
#[derive(Deserialize)]
pub(crate) struct ResumeCall {
    /// Which one: what is done in one that closed changes nothing.
    n: u64,
    #[serde(rename = "do")]
    what: ResumeDo,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ResumeDo {
    /// It opens for session `s`.
    Open {
        s: String,
    },
    Close {},
    Settings(Box<Draft>),
    /// What has the conversation at the Mac is wanted. The answer: where to look, if that can be
    /// asked.
    Look {},
    /// Page `page` of `agent`'s past conversations there, the first being 1, asked for with `cursor`.
    /// The answer: the cursor of the next page to look on.
    Listed {
        agent: String,
        page: u32,
        cursor: Option<String>,
        #[serde(default)]
        data: Object,
    },
    /// Resume or Open was tapped, or chosen what becomes of what works at the Mac. The answer: what
    /// to send.
    Start {
        take_over: Option<TakeOver>,
    },
    /// Nothing was chosen.
    NotTaken {},
    /// The Mac took it.
    Taken {},
    Failed {
        /// The Mac refused it: a try again is a new command.
        refused: bool,
        why: String,
    },
    /// What went wrong was read.
    Read {},
}

/// What the Mac said has the conversation, as the past conversations of its directory say.
#[derive(Default)]
struct Held {
    at_mac: bool,
    /// None from a Mac that doesn't say.
    mac: Option<Object>,
    /// The Mac said what has it, or that nothing does.
    known: bool,
}

pub(crate) struct Resume {
    n: u64,
    s: String,
    /// It begins with what the session last ran with as the sheet opened, Default for each it left
    /// to the agent. Never another session's: one may allow more than this one did.
    draft: Draft,
    held: Held,
    asking: Option<Object>,
    sending: bool,
    error: Option<Text>,
    attempts: Attempts,
    /// As the app has it.
    shown: HashMap<&'static str, Value>,
}

/// What changed in the sheet.
#[derive(Serialize)]
pub(crate) struct ResumeChanges {
    n: u64,
    set: BTreeMap<&'static str, Value>,
}

/// A sheet with what is known of its session and the Mac.
struct Seen<'a> {
    sheet: &'a Resume,
    session: &'a View,
    mac: &'a Mac,
}

impl<'a> Seen<'a> {
    /// Claude Code that an older Mac ran in the background (it doesn't say where its conversations
    /// are) goes on as it last ran: no settings are offered then.
    fn keeps_settings(&self) -> bool {
        let s = &self.session.summary;
        s.agent() == "claude" && s.surface() == "launched" && s.held().is_none()
    }

    /// As the summary says while the Mac lists the session, or as the past conversations did.
    fn open_at_mac(&self) -> bool {
        let listed = self.session.summary.held() == Some("mac");
        self.sheet.held.at_mac || listed && self.session.may.maybe_open_at_mac
    }

    /// What has it open there.
    fn holder(&self) -> Option<&'a Object> {
        if self.sheet.held.at_mac {
            return self.sheet.held.mac.as_ref();
        }
        self.session.summary.mac().filter(|_| self.open_at_mac())
    }

    /// ...when it can be opened here to be read.
    fn opened(&self) -> Option<&'a Object> {
        self.holder().filter(|mac| opens(mac))
    }

    /// The terminal's process there, which the Mac can close.
    fn hold(&self) -> Option<&'a str> {
        self.holder().and_then(hold)
    }

    fn says(&self) -> Option<Text> {
        if self.opened().is_some() {
            return None;
        }
        if self.open_at_mac() {
            let place = self.holder().and_then(|mac| mac.str("place"));
            return Some(tr(if self.hold().is_some() {
                "This conversation is open at the Mac. Resuming it here closes it in the terminal there. Anything typed there but not sent is lost."
            } else if place == Some("claude_app") {
                "The Claude app at the Mac works in this conversation. Resume it here once that is done."
            } else {
                "This conversation is open at the Mac. Close it there to resume it here."
            }));
        }
        let maybe = self.session.may.maybe_open_at_mac && !self.sheet.held.known;
        maybe.then(|| tr("If this session is still open at the Mac, close it there first."))
    }

    /// The settings, with what is known of the Mac by now.
    fn draft(&self) -> Draft {
        let mut draft = self.sheet.draft.clone();
        draft.fit(self.mac, Some(self.session.summary.cwd()), true);
        draft
    }

    fn settings(&self) -> Option<Choice> {
        if self.keeps_settings() {
            Some(self.session.summary.chosen())
        } else {
            self.draft().settings()
        }
    }

    fn view(&self) -> [(&'static str, Value); 10] {
        let opened = self.opened();
        let able = !self.open_at_mac() || self.hold().is_some() || opened.is_some();
        [
            ("draft", json!(self.draft())),
            ("keeps_settings", self.keeps_settings().into()),
            ("open_at_mac", self.open_at_mac().into()),
            ("opened", json!(opened)),
            ("says", json!(self.says())),
            (
                "ready",
                (self.mac.online && able && self.settings().is_some()).into(),
            ),
            ("sending", self.sheet.sending.into()),
            ("asking", json!(self.sheet.asking)),
            ("error", json!(self.sheet.error)),
            ("s", json!(self.sheet.s)),
        ]
    }

    fn request(&self, take_over: Option<TakeOver>) -> Option<Request> {
        let s = &self.session.summary;
        let mut request = json!({
            "agent": s.agent(),
            "path": s.cwd(),
            "name": file_name(s.cwd()),
            "git": false,
            "worktree": false,
            "prompt": "",
            "attachments": [],
            "resume": self.session.may.conversation.as_ref()?,
            "read": self.opened().is_some_and(|mac| mac.on("read")),
        });
        self.settings()?.put_in(&mut request);
        if let Some(take) = take_over {
            take.put_in(&mut request);
        }
        Request::of(request)
    }
}

impl Host {
    fn seen_in_resume(&self) -> Option<Seen<'_>> {
        let sheet = self.resume.as_ref()?;
        Some(Seen {
            sheet,
            session: &self.sessions.get(&sheet.s)?.view,
            mac: &self.mac,
        })
    }

    /// What of the sheet is another than the app has.
    pub(crate) fn resume_changes(&mut self) -> Option<ResumeChanges> {
        let seen = self.seen_in_resume()?;
        let (draft, now) = (seen.draft(), seen.view());
        let sheet = self.resume.as_mut()?;
        sheet.draft = draft;
        let set = changed(&sheet.shown, now.clone());
        sheet.shown = now.into();
        (!set.is_empty()).then_some(ResumeChanges { n: sheet.n, set })
    }

    pub(crate) fn does_in_resume(&mut self, call: ResumeCall) -> Result<Value, Error> {
        let ResumeCall { n, what } = call;
        if let ResumeDo::Open { s } = what {
            self.resume = None;
            let Some(session) = self.sessions.get(&s).map(|session| &session.view) else {
                return Ok(Value::Null);
            };
            let mut draft = Draft::begin(session.summary.agent(), session.summary.chosen());
            draft.ran_with(session.runs.clone());
            self.resumes += 1;
            self.resume = Some(Resume {
                n: self.resumes,
                s,
                draft,
                held: Held::default(),
                asking: None,
                sending: false,
                error: None,
                attempts: Attempts::default(),
                shown: HashMap::new(),
            });
            return Ok(self.resumes.into());
        }
        if let ResumeDo::Start { take_over } = what {
            return self.resume_starts(n, take_over);
        }
        if let ResumeDo::Listed {
            agent,
            page,
            cursor,
            data,
        } = what
        {
            return Ok(json!(self.looked(n, &agent, page, cursor, &data)));
        }
        let asked = self.seen_in_resume().and_then(|seen| {
            let s = &seen.session.summary;
            let can = seen.mac.online
                && seen.mac.resumes(s.agent())
                && seen.session.may.conversation.is_some();
            can.then(|| json!({"agent": s.agent(), "path": s.cwd()}))
        });
        let Some(sheet) = self.resume.as_mut().filter(|sheet| sheet.n == n) else {
            return Ok(Value::Null);
        };
        match what {
            ResumeDo::Open { .. } | ResumeDo::Start { .. } | ResumeDo::Listed { .. } => {}
            ResumeDo::Close {} => self.resume = None,
            ResumeDo::Settings(draft) => sheet.draft = *draft,
            ResumeDo::Look {} => return Ok(json!(asked)),
            ResumeDo::NotTaken {} => sheet.asking = None,
            ResumeDo::Taken {} => {
                sheet.sending = false;
                sheet.attempts.over();
            }
            ResumeDo::Failed { refused, why } => {
                sheet.sending = false;
                if refused {
                    sheet.attempts.over();
                }
                sheet.error = Some(Text::Plain(why));
            }
            ResumeDo::Read {} => sheet.error = None,
        }
        Ok(Value::Null)
    }

    fn looked(
        &mut self,
        n: u64,
        agent: &str,
        page: u32,
        cursor: Option<String>,
        data: &Object,
    ) -> Option<String> {
        let listed = Page::of(data);
        // For the sessions of these conversations that have no title of their own.
        for past in &listed.list {
            self.listed(&format!("{agent}:{}", past.id), past.title.clone());
        }
        let id = self.seen_in_resume()?.session.may.conversation.clone()?;
        let sheet = self.resume.as_mut().filter(|sheet| sheet.n == n)?;
        if let Some(past) = listed.list.into_iter().find(|past| past.id == id) {
            sheet.held = Held {
                at_mac: past.at_mac,
                mac: past.mac,
                known: true,
            };
            return None;
        }
        listed
            .cursor
            .filter(|next| page < PAGES && Some(next) != cursor.as_ref())
    }

    fn resume_starts(&mut self, n: u64, take_over: Option<TakeOver>) -> Result<Value, Error> {
        let Some(seen) = self
            .seen_in_resume()
            .filter(|seen| seen.sheet.n == n && !seen.sheet.sending)
        else {
            return Ok(Value::Null);
        };
        let mut take = take_over;
        let mut asking = None;
        if take.is_none()
            && seen.opened().is_none()
            && let Some(hold) = seen.hold()
        {
            // A terminal at the Mac has it: closed there for this, or once it is done.
            let mac = seen.holder().cloned().unwrap_or_default();
            if mac.str("state") == Some("idle") {
                take = Some(TakeOver::of(hold));
            } else {
                asking = Some(mac);
            }
        }
        if asking.is_some() {
            if let Some(sheet) = &mut self.resume {
                sheet.asking = asking;
            }
            return Ok(Value::Null);
        }
        let Some(request) = seen.request(take) else {
            return Ok(Value::Null);
        };
        let o = request.fields();
        let (agent, path) = (o.text("agent"), o.text("path"));
        // What the next New Session of the agent starts from.
        let own =
            (!seen.keeps_settings()).then(|| Draft::own(&agent, Choice::of(o), &self.mac, &path));
        let Some(sheet) = &mut self.resume else {
            return Ok(Value::Null);
        };
        let command = sheet.attempts.command(&request);
        sheet.asking = None;
        sheet.sending = true;
        Ok(json!({"request": request, "command": command, "own": own}))
    }
}
