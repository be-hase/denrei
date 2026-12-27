//! The past conversations of an agent in a directory, which a launch can go on with
//! (docs/spec/07-ios-app.md#resuming), and what has one at the Mac.

use serde::Serialize;

use crate::json::{Object, Read};
use crate::text::{Text, say, tr};

/// The most pages one request asks for: a page may have nothing to show, with more after it.
const PAGES: u32 = 10;

/// What a list says of a conversation something at the Mac has.
pub(crate) fn label(mac: Option<&Object>) -> Text {
    let (place, state) = mac.map_or((None, None), |mac| (mac.str("place"), mac.str("state")));
    let working = matches!(state, Some("busy" | "waiting"));
    if let Some("codex_app" | "codex") = place {
        return match (mac.and_then(|mac| mac.some("app")), working) {
            (Some(app), true) => say("Working in the %@ App", [app.into()]),
            (Some(app), false) => say("Open in the %@ App", [app.into()]),
            (None, true) => tr("Working in Another Codex"),
            (None, false) => tr("Open in Another Codex"),
        };
    }
    tr(match state {
        Some("waiting") => "Waiting at the Mac",
        Some("busy") => "Working at the Mac",
        _ => "Open at the Mac",
    })
}

/// Names the terminal's process, when the Mac can close it for this device to go on.
pub(crate) fn hold(mac: &Object) -> Option<&str> {
    mac.some("hold").filter(|_| mac.on("take_over"))
}

/// Opening the conversation changes nothing at the Mac.
pub(crate) fn opens(mac: &Object) -> bool {
    mac.on("copy") || mac.on("read")
}

/// One, as `launch.history` lists it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct Past {
    /// What `resume` is sent as.
    pub id: String,
    pub title: Option<String>,
    updated: Option<i64>,
    /// Something at the Mac has it.
    at_mac: bool,
    /// ...which is this. None from a Mac that doesn't say.
    pub mac: Option<Object>,
    /// Nothing has it, the Mac can close the terminal that does, or it can be read here.
    available: bool,
    /// Where it is in use.
    says: Option<Text>,
}

impl Past {
    fn of(o: &Object) -> Option<Self> {
        let title = o.str("title").map(str::trim).filter(|t| !t.is_empty());
        Some(Self::new(
            o.some("id")?.to_owned(),
            title.map(str::to_owned),
            o.long("updated_at").filter(|&at| at > 0),
            o.on("running"),
            o.on("at_mac"),
            o.obj("mac").cloned(),
        ))
    }

    fn new(
        id: String,
        title: Option<String>,
        updated: Option<i64>,
        running: bool,
        at_mac: bool,
        mac: Option<Object>,
    ) -> Self {
        let free = |mac: &Object| hold(mac).is_some() || opens(mac);
        Self {
            available: !running && !at_mac || mac.as_ref().is_some_and(free),
            says: if at_mac {
                Some(label(mac.as_ref()))
            } else {
                running.then(|| tr("In use"))
            },
            id,
            title,
            updated,
            at_mac,
            mac,
        }
    }

    /// The one a request goes on with. As far as the request says, it is still open at the Mac if
    /// it was, until the Mac lists it as it is.
    pub fn requested(request: &Object) -> Option<Self> {
        let read = request.on("read");
        let open = request.on("copy") || request.str("draft").is_some();
        let mac = open.then(|| {
            Object::from_iter([
                ("place".to_owned(), if read { "" } else { "codex" }.into()),
                ("copy".to_owned(), (!read).into()),
                ("read".to_owned(), read.into()),
            ])
        });
        Some(Self::new(
            request.string("resume")?,
            request.string("title"),
            None,
            false,
            open,
            mac,
        ))
    }
}

/// A page of them, with the cursor of the next one.
#[derive(Debug, Default, Serialize)]
pub(crate) struct Page {
    pub list: Vec<Past>,
    cursor: Option<String>,
}

impl Page {
    pub fn of(data: &Object) -> Self {
        Self {
            list: data.objects("conversations").filter_map(Past::of).collect(),
            cursor: data.some("cursor").map(str::to_owned),
        }
    }
}

/// Those of the directory picked in New Session. Only the latest request's answer is used.
#[derive(Default)]
pub(crate) struct PastList {
    pub shown: Shown,
    cursor: Option<String>,
    /// The Mac doesn't list them.
    pub unsupported: bool,
    latest: u64,
    /// The pages the latest request may still ask for.
    left: u32,
}

#[derive(Default, Serialize)]
pub(crate) struct Shown {
    list: Vec<Past>,
    more: bool,
    loading: bool,
    error: Option<Text>,
}

/// A page to ask the Mac for.
#[derive(Serialize)]
pub(crate) struct Wanted {
    /// The request it is of.
    asked: u64,
    cursor: Option<String>,
}

impl PastList {
    pub fn clear(&mut self) {
        self.latest += 1;
        self.shown = Shown::default();
        self.cursor = None;
    }

    pub fn failed(&mut self, why: Text) {
        self.shown.error = Some(why);
    }

    fn at(&mut self, cursor: Option<String>) {
        self.shown.more = cursor.is_some();
        self.cursor = cursor;
    }

    pub fn get(&self, id: &str) -> Option<&Past> {
        self.shown.list.iter().find(|p| p.id == id)
    }

    /// The first page, or with `more` the next.
    pub fn load(&mut self, more: bool) -> Option<Wanted> {
        if !more {
            self.clear();
        }
        if self.unsupported || more && self.cursor.is_none() {
            return None;
        }
        self.latest += 1;
        self.left = PAGES;
        self.shown.loading = true;
        self.shown.error = None;
        self.wanted()
    }

    fn wanted(&mut self) -> Option<Wanted> {
        self.left = self.left.checked_sub(1)?;
        Some(Wanted {
            asked: self.latest,
            cursor: self.cursor.clone(),
        })
    }

    /// The ids of those it brought that are new, and the page after it, to ask for when none of
    /// them shows (a search matches none, say).
    pub fn listed(&mut self, asked: u64, page: Page) -> (Vec<String>, Option<Wanted>) {
        if asked != self.latest {
            return (Vec::new(), None);
        }
        let mut new = Vec::new();
        for past in page.list {
            // A page may repeat one the list has, if the Mac's list changed in between.
            if self.get(&past.id).is_none() {
                new.push(past.id.clone());
                self.shown.list.push(past);
            }
        }
        let on = page.cursor.is_some() && page.cursor != self.cursor;
        self.at(page.cursor);
        let next = if on { self.wanted() } else { None };
        (new, next)
    }

    /// The page to ask for in place of one that failed.
    pub fn not_listed(&mut self, asked: u64, code: &str, why: String) -> Option<Wanted> {
        if asked != self.latest {
            return None;
        }
        if code == "bad_request" && self.cursor.is_some() {
            // The Mac no longer takes the cursor: the list from the start.
            self.shown.list.clear();
            self.at(None);
            return self.wanted();
        }
        if code == "unsupported" {
            self.unsupported = true;
        } else {
            self.failed(Text::Plain(why));
        }
        None
    }

    /// Nothing more comes of a request.
    pub fn over(&mut self, asked: u64) {
        if asked == self.latest {
            self.shown.loading = false;
        }
    }
}
