//! A session's side chat (docs/spec/07-ios-app.md#side-chat): what was asked beside the
//! conversation, and answered. The Mac's log has it all, so it comes again with the replay.

use std::collections::HashSet;
use std::sync::Arc;

use serde::Serialize;

use crate::event::{SideState, SideUpdate};
use crate::new_id;
use crate::text::Text;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Exchange {
    /// The command that asked it.
    pub id: String,
    pub side: String,
    pub question: String,
    pub state: State,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    Sending,
    /// The answer so far, when the agent shows it as it writes.
    Asking(Option<String>),
    Answered(String),
    Failed(Text),
    Stopped,
}

impl State {
    /// Nothing more comes.
    fn over(&self) -> bool {
        !matches!(self, State::Sending | State::Asking(_))
    }
}

#[derive(Default)]
pub(crate) struct Side {
    /// The Mac answers side questions.
    pub offered: bool,
    /// The sheet is on screen: what comes in the side chat it shows is seen.
    shown: bool,
    /// The sheet shows a side chat for its answer, not the latest one.
    visiting: bool,
    unseen: Vec<String>,
    all: Vec<Arc<Exchange>>,
    current: Option<String>,
    /// The side chat the Mac is asked to forget, until it has.
    pub clearing: Option<String>,
    cleared: HashSet<String>,
    /// The questions whose answer is news also when the replay brings it: those asked here since
    /// the app started, and those on their way as the connection was lost.
    awaited: HashSet<String>,
    /// How many questions were asked here: the chat goes to each.
    pub asked: u32,
}

impl Side {
    pub fn unread(&self) -> bool {
        !self.unseen.is_empty()
    }

    /// Those of the side chat the sheet shows.
    pub fn exchanges(&self) -> Vec<Arc<Exchange>> {
        self.all
            .iter()
            .filter(|e| Some(&e.side) == self.current.as_ref())
            .cloned()
            .collect()
    }

    fn latest(&self) -> Option<&String> {
        self.all.last().map(|e| &e.side)
    }

    pub fn show(&mut self, on: bool) {
        self.shown = on;
        if on {
            return self.seen();
        }
        // One opened for its answer was a visit: next time the latest shows again.
        if self.visiting {
            self.current = self.latest().cloned();
        }
        self.visiting = false;
    }

    /// Shows the side chat that was answered last and hasn't been seen, if there is one.
    pub fn open_unread(&mut self) {
        let Some(side) = self.unseen.last().cloned() else {
            return;
        };
        self.visiting = Some(&side) != self.latest();
        self.current = Some(side);
        if self.shown {
            self.seen();
        }
    }

    fn seen(&mut self) {
        self.unseen.retain(|s| Some(s) != self.current.as_ref());
    }

    /// One asked while the side chat is being cleared begins another.
    pub fn begin(&mut self, question: String) -> Arc<Exchange> {
        self.asked += 1;
        let side = self
            .current
            .take()
            .filter(|s| Some(s) != self.clearing.as_ref())
            .unwrap_or_else(new_id);
        self.current = Some(side.clone());
        let exchange = Arc::new(Exchange {
            id: new_id(),
            side,
            question,
            state: State::Sending,
        });
        self.all.push(exchange.clone());
        self.awaited.insert(exchange.id.clone());
        exchange
    }

    /// One the Mac says it has (its answer was lost, not the question) goes on.
    pub fn failed(&mut self, id: &str, why: String) {
        self.update(id, |state| {
            if *state == State::Sending {
                *state = State::Failed(Text::Plain(why.clone()));
            }
        });
    }

    /// Takes a question away that failed or was stopped, to ask it again.
    pub fn remove(&mut self, id: &str) {
        self.all.retain(|e| e.id != id || !e.state.over());
    }

    /// The side chat is to be over: its id, for the Mac to forget. It stays until the Mac has.
    pub fn clear(&mut self) -> Option<String> {
        if self.clearing.is_some() {
            return None;
        }
        self.clearing = self.current.clone();
        self.clearing.clone()
    }

    /// The Mac didn't say that it forgot it. Whether it is still here.
    pub fn not_cleared(&mut self, side: &str) -> bool {
        if self.clearing.as_deref() != Some(side) {
            return false;
        }
        self.clearing = None;
        true
    }

    pub fn forget(&mut self, side: &str) {
        if self.clearing.as_deref() == Some(side) {
            self.clearing = None;
        }
        self.cleared.insert(side.to_owned());
        self.all.retain(|e| e.side != side);
        if self.current.as_deref() == Some(side) {
            self.current = None;
        }
        self.unseen.retain(|s| s != side);
    }

    /// A replay begins: what is on its way now may have been answered meanwhile.
    pub fn catching_up(&mut self) {
        let waiting = self.all.iter().filter(|e| !e.state.over());
        self.awaited.extend(waiting.map(|e| e.id.clone()));
    }

    /// Another history.
    pub fn reset(&mut self) {
        self.all.clear();
        self.current = None;
        self.clearing = None;
        self.unseen.clear();
    }

    /// `live`: not from the replay.
    pub fn apply(&mut self, update: SideUpdate, live: bool) {
        let SideUpdate {
            side,
            command_id: id,
            state,
        } = update;
        if self.cleared.contains(&side) {
            return;
        }
        match state {
            SideState::Cleared => self.forget(&side),
            SideState::Asking(question) => {
                if self.has(&id) {
                    return self.update(&id, |state| *state = State::Asking(None));
                }
                self.all.push(Arc::new(Exchange {
                    id,
                    side: side.clone(),
                    question,
                    state: State::Asking(None),
                }));
                // The latest side chat, whichever device began it, unless this one is in another.
                if !self.shown || self.current.is_none() {
                    self.current = Some(side);
                }
            }
            SideState::Answered(answer) => {
                self.update(&id, |state| *state = State::Answered(answer.clone()));
                let news = live || self.awaited.contains(&id);
                let watched = self.shown && self.current.as_ref() == Some(&side);
                if news && !watched && self.has(&id) {
                    self.unseen.retain(|s| *s != side);
                    self.unseen.push(side);
                }
            }
            SideState::Failed(why) => {
                self.update(&id, |state| *state = State::Failed(why.user()));
            }
            SideState::Cancelled => self.update(&id, |state| *state = State::Stopped),
        }
    }

    /// The answer so far.
    pub fn partial(&mut self, id: &str, text: &str) {
        self.update(id, |state| {
            if let State::Asking(so_far) = state {
                *so_far = Some(text.to_owned());
            }
        });
    }

    fn has(&self, id: &str) -> bool {
        self.all.iter().any(|e| e.id == id)
    }

    fn update(&mut self, id: &str, change: impl Fn(&mut State)) {
        for e in self.all.iter_mut().filter(|e| e.id == id) {
            change(&mut Arc::make_mut(e).state);
        }
    }
}
