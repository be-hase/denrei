//! The composer: when what is written can be sent, as what it goes, and what is said of it until the
//! Mac has it.
//!
//! The app sends it, in steps: [`ComposerDo`] says what happened, and [`Next`] what to do then.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Error, Value};

use crate::Host;
use crate::commands::Instruction;
use crate::event::{PromptCommand, turn};
use crate::images::{Images, Uploaded};
use crate::may::{May, Section};
use crate::session::{Attempt, Session, is_above, rest};
use crate::text::{Text, has, tr};

const LOOK_IT_OVER: &str = "Not sent by itself: look it over, then Send.";

/// What happened in the composer.
#[derive(Deserialize)]
pub(crate) struct ComposerCall {
    /// Those in it.
    #[serde(default)]
    images: Images,
    /// They can be sent as they are.
    #[serde(default)]
    sendable: bool,
    #[serde(rename = "do")]
    what: ComposerDo,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ComposerDo {
    /// The session's screen opened. What the last composer said is gone; an instruction on its way
    /// goes on.
    Opened {},
    /// Send was tapped.
    Send {},
    /// ...or Send Again, on the row of instruction `id`.
    SendAgain {
        id: String,
        text: String,
    },
    DictationBegan {},
    /// What was said. `send`: by itself, if it is all there is. `sure`: this is the time for it, with
    /// the app in front and the session shown.
    Dictated {
        text: String,
        send: bool,
        sure: bool,
    },
    /// The images of [`Next::Upload`] are on the Mac: `images` in the composer, `ids` there.
    Uploaded {
        send: u64,
        images: Uploaded,
        ids: Vec<String>,
    },
    /// It was handed to the channel.
    Handed {
        send: u64,
    },
    Over {
        send: u64,
        how: Over,
    },
}

/// How sending ended.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Over {
    Taken {},
    /// `attachments`: the Mac couldn't use the images as uploaded.
    Refused {
        attachments: bool,
        why: Text,
    },
    /// An image couldn't be uploaded, and says why itself.
    NotUploaded {},
    /// It would have gone by itself, and something changed before it was handed to the channel.
    Held {},
    /// No answer.
    Lost {
        why: Text,
    },
}

/// What the app does next.
#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Next {
    /// Runs the slash command at this place among those offered.
    Perform { command: usize, args: String },
    /// Uploads the images, for [`ComposerDo::Uploaded`].
    Upload { send: u64 },
    /// Sends this.
    Send { send: u64, attempt: Arc<Attempt> },
}

/// An instruction on its way.
struct Sending {
    id: u64,
    /// The composer it was sent from.
    from: u64,
    /// What was written there.
    raw: String,
    /// What came back above that since: words, or none when only images did.
    above: Option<String>,
    text: String,
    command: Option<PromptCommand>,
    /// Those with no answer when it was sent.
    before: Vec<Arc<Attempt>>,
    images: Option<Uploaded>,
    attempt: Option<Arc<Attempt>>,
    /// The attempt was made now, rather than for one sent before whose answer is unknown.
    fresh: bool,
    handed: bool,
}

/// What a session's composer says, for as long as its screen is shown.
#[derive(Default)]
pub(crate) struct Composer {
    /// Counts them.
    n: u64,
    sending: bool,
    error: Option<Text>,
    /// The instruction whose answer `error` says didn't come: once the Mac is seen to have it, that
    /// is over.
    lost: Option<String>,
    /// Why dictation wasn't sent by itself.
    note: Option<Text>,
    /// It was empty as dictation began: only then may that be sent by itself.
    empty_before: bool,
    on_their_way: Vec<Sending>,
    sends: u64,
}

/// ...as it is shown.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct ComposerShown {
    sending: bool,
    error: Option<Text>,
    note: Option<Text>,
    /// What is sent waits: for the turn to end, or for the conversation to be closed at the Mac.
    queues: bool,
    placeholder: Option<Text>,
    /// The Mac takes something from it now.
    online: bool,
    /// Nothing is written.
    blank: bool,
    /// What is written can be sent, once there is any or an image, and the images can.
    takes: bool,
}

impl Composer {
    fn open(&mut self) {
        *self = Self {
            n: self.n + 1,
            on_their_way: std::mem::take(&mut self.on_their_way),
            sends: self.sends,
            ..Self::default()
        };
    }

    fn say(&mut self, error: Text) {
        self.error = Some(error);
        self.lost = None;
    }

    fn sending(&mut self, id: u64) -> Option<&mut Sending> {
        self.on_their_way.iter_mut().find(|s| s.id == id)
    }

    /// The instructions on their way, from before the channel has them, each with what was written and what came back above
    /// that since.
    pub fn going(&self) -> impl Iterator<Item = (&Arc<Attempt>, &String, &Option<String>)> {
        let going = self.on_their_way.iter();
        going.filter_map(|s| Some((s.attempt.as_ref()?, &s.raw, &s.above)))
    }

    /// Whether what is sent as `command_id` is still here, because the Mac hasn't answered yet.
    pub fn keeps(&self, command_id: &str) -> bool {
        let mut going = self.on_their_way.iter().flat_map(|s| &s.attempt);
        going.any(|a| a.command_id == command_id)
    }
}

impl Session {
    pub fn composer_shown(&mut self, may: &May, online: bool) -> ComposerShown {
        if let Some(lost) = &self.composer.lost
            && !self.awaits(lost)
        {
            (self.composer.error, self.composer.lost) = (None, None);
        }
        let ended = Section::of(self.summary()) == Section::Ended;
        let takes = online && !ended;
        let now = self.runs_now().is_some();
        let queues = (self.summary().turn() != turn::IDLE || may.open_at_mac) && !now;
        let placeholder = if !online {
            "Not Connected"
        } else if ended {
            "Ended"
        } else if may.copy {
            // What is written while another Codex has the conversation goes with a copy of it.
            "Instruction for the copy"
        } else if queues {
            "Instruction to queue"
        } else {
            "Type an instruction"
        };
        ComposerShown {
            sending: self.composer.sending,
            error: self.composer.error.clone(),
            note: self.composer.note.clone(),
            queues,
            placeholder: Some(tr(placeholder)),
            online: takes,
            blank: self.draft.trim().is_empty(),
            takes: takes
                && !self.composer.sending
                && !self.copy.is_starting()
                && (!may.copy && !may.archived || now),
        }
    }

    fn pristine(&self) -> bool {
        self.draft.trim().is_empty() && self.images.is_empty()
    }

    /// Sends what the composer has. The same sent again after an unknown outcome keeps its command,
    /// so the Mac runs it once.
    fn send(
        &mut self,
        shown: &ComposerShown,
        sendable: bool,
        by_itself: bool,
        now: i64,
    ) -> Option<Next> {
        if !shown.takes || !sendable || self.pristine() {
            return None;
        }
        // Dictation that sends itself is words, not a command.
        let instruction = if by_itself {
            Instruction::words(&self.draft)
        } else {
            if let Some((command, args)) = self.runs_now() {
                return Some(Next::Perform { command, args });
            }
            self.instruction()
        };
        let composer = &mut self.composer;
        (composer.error, composer.lost, composer.note) = (None, None, None);
        composer.sending = true;
        composer.sends += 1;
        let id = composer.sends;
        let sending = Sending {
            id,
            from: composer.n,
            raw: self.draft.clone(),
            above: None,
            text: instruction.text,
            command: instruction.command,
            before: self.unanswered().to_vec(),
            images: None,
            attempt: None,
            fresh: false,
            handed: false,
        };
        self.composer.on_their_way.push(sending);
        if self.images.is_empty() {
            self.goes(id, Vec::new(), now)
        } else {
            Some(Next::Upload { send: id })
        }
    }

    /// Instruction `id` goes out, with the images the Mac has as `attachments`.
    fn goes(&mut self, id: u64, attachments: Vec<String>, now: i64) -> Option<Next> {
        let sending = self.composer.sending(id)?;
        let (text, command) = (sending.text.clone(), sending.command.clone());
        let before = std::mem::take(&mut sending.before);
        // The Mac was seen to have it since the tap: sending it now would run it twice.
        let seen = before
            .into_iter()
            .find(|a| a.is(&text, &attachments, command.as_ref()))
            .filter(|a| !self.awaits(&a.command_id));
        if let Some(seen) = seen {
            let sending = self.end(id)?;
            self.has(&seen.command_id, sending);
            return None;
        }
        let waiting = self.unanswered().len();
        let attempt = self.attempt(text, attachments, command, now);
        let fresh = self.unanswered().len() > waiting;
        let sending = self.composer.sending(id)?;
        (sending.attempt, sending.fresh) = (Some(attempt.clone()), fresh);
        Some(Next::Send { send: id, attempt })
    }

    /// Sending `id` is over: its composer takes something again, if it is still there.
    fn end(&mut self, id: u64) -> Option<Sending> {
        let at = self.composer.on_their_way.iter().position(|s| s.id == id)?;
        let sending = self.composer.on_their_way.remove(at);
        if sending.from == self.composer.n {
            self.composer.sending = false;
        }
        Some(sending)
    }

    /// The Mac has it. It may have dropped it meanwhile, which put its words and images back; and in a
    /// composer opened since, the same words may be there for other images.
    fn has(&mut self, command_id: &str, sending: Sending) {
        let as_sent = self.images.unchanged_since(sending.images.as_ref());
        let above = sending.above.as_deref();
        if !self.was_dropped(command_id)
            && let Some(rest) = rest(&self.draft, &sending.raw, above, as_sent)
        {
            self.draft = rest;
        }
        if let Some(sent) = sending.images
            && !self.has_images_back(command_id)
        {
            self.images.clear(sent);
        }
    }

    /// Puts `back`, the words of instruction `command_id`, which didn't go, above what is written.
    pub(crate) fn put_above(&mut self, command_id: &str, back: &str) {
        let back = back.trim_end();
        // Until the Mac has answered they are still there, and may have been written on.
        let stays = self.composer.keeps(command_id) && has(&self.draft, back);
        if stays {
            return;
        }
        let line = if back.is_empty() {
            String::new()
        } else {
            format!("{back}\n")
        };
        // What was sent is in the composer until the Mac is known to have it, unless the composer
        // was changed since. While its images are uploaded, it can't be.
        let images = &self.images;
        let going = self.composer.on_their_way.iter_mut().map(|s| {
            let as_sent = s.attempt.is_none() || images.unchanged_since(s.images.as_ref());
            (&s.raw, &mut s.above, as_sent)
        });
        let left = self.left.iter_mut().map(|l| {
            let as_sent = images.unchanged_since(l.images.as_ref());
            (&l.draft, &mut l.above, as_sent)
        });
        for (sent, above, as_sent) in going.chain(left) {
            let already = above.as_deref().unwrap_or_default();
            if (as_sent || above.is_some()) && is_above(&self.draft, already, sent) {
                *above = Some(format!("{line}{already}"));
            }
        }
        if self.draft.trim().is_empty() {
            back.clone_into(&mut self.draft);
        } else {
            self.draft.insert_str(0, &line);
        }
    }

    fn over(&mut self, id: u64, how: Over) {
        let Some(sending) = self.end(id) else {
            return;
        };
        let here = sending.from == self.composer.n;
        let attempt = sending.attempt.clone();
        let command_id = attempt.as_ref().map(|a| &*a.command_id);
        let mut lost = None;
        let error = match how {
            Over::Taken {} => {
                if let Some(id) = command_id {
                    self.settled(id);
                    self.has(id, sending);
                }
                return;
            }
            Over::Refused { attachments, why } => {
                // Answered: a new instruction from now on.
                if let Some(id) = command_id {
                    self.settled(id);
                    self.refused(id);
                }
                if attachments {
                    // Used elsewhere, or expired.
                    self.images.forget();
                    tr(
                        "The Mac couldn't use the images as uploaded. Send again to upload them anew.",
                    )
                } else {
                    why
                }
            }
            Over::NotUploaded {} => tr("An image couldn't be sent."),
            Over::Held {} => {
                if let Some(id) = command_id
                    && sending.fresh
                {
                    self.settled(id);
                }
                if here {
                    self.composer.note = Some(tr(LOOK_IT_OVER));
                }
                return;
            }
            Over::Lost { why } => {
                match command_id {
                    Some(id) if sending.handed => {
                        let (raw, images) = (sending.raw.clone(), sending.images.clone());
                        if !self.unanswered_as(id.to_owned(), raw, images) {
                            self.has(id, sending);
                            return;
                        }
                        if let Some(left) = self.left.last_mut() {
                            left.above = sending.above;
                        }
                        lost = Some(id.to_owned());
                    }
                    // Never handed to the channel: nothing the Mac could have run, unless an earlier
                    // try of the same command was.
                    Some(id) if sending.fresh => self.settled(id),
                    _ => {}
                }
                why
            }
        };
        if here {
            self.composer.say(error);
            self.composer.lost = lost;
        }
    }
}

impl Host {
    pub(crate) fn does_in_composer(
        &mut self,
        s: &str,
        call: ComposerCall,
        now: i64,
    ) -> Result<Value, Error> {
        let Some(shown) = self.sessions.get_mut(s) else {
            return Ok(Value::Null);
        };
        shown.touched = true;
        let may = crate::may::may(s, &shown.session, &self.launches, &self.mac);
        let session = &mut shown.session;
        session.images = call.images;
        // Whether something can be sent depends on what is written by then.
        let online = self.mac.online;
        let send = |session: &mut Session, by_itself| {
            // What sends itself is words, which can't go to these, whatever they name.
            if by_itself && (may.copy || may.archived) {
                return None;
            }
            let shown = session.composer_shown(&may, online);
            session.send(&shown, call.sendable, by_itself, now)
        };
        let next = match call.what {
            ComposerDo::Opened {} => {
                session.composer.open();
                None
            }
            ComposerDo::Send {} => send(session, false),
            ComposerDo::SendAgain { id, text } => {
                let shown = session.composer_shown(&may, online);
                // Only into an empty composer: nothing written is lost, or sent with it.
                if session.pristine() && !shown.sending && shown.online {
                    session.resending(&id, text.clone());
                    session.draft = text;
                    send(session, false)
                } else {
                    None
                }
            }
            ComposerDo::DictationBegan {} => {
                session.composer.empty_before = session.pristine();
                session.composer.note = None;
                None
            }
            ComposerDo::Dictated {
                text,
                send: by_itself,
                sure,
            } => {
                let alone = session.composer.empty_before && session.pristine();
                let written = session.draft.trim();
                session.draft = if written.is_empty() {
                    text
                } else {
                    format!("{written} {text}")
                };
                if by_itself && alone && sure {
                    send(session, true)
                } else {
                    if by_itself {
                        session.composer.note = Some(tr(LOOK_IT_OVER));
                    }
                    None
                }
            }
            // They can only have gone since the tap: the Mac was seen to have it.
            ComposerDo::Uploaded { send, ids, .. } if ids.is_empty() => {
                session.end(send);
                None
            }
            ComposerDo::Uploaded { send, images, ids } => {
                if let Some(sending) = session.composer.sending(send) {
                    sending.images = Some(images);
                }
                session.goes(send, ids, now)
            }
            ComposerDo::Handed { send } => {
                if let Some(sending) = session.composer.sending(send)
                    && let Some(attempt) = sending.attempt.clone()
                {
                    sending.handed = true;
                    let (raw, a) = (sending.raw.clone(), &*attempt);
                    session.handed_over(
                        a.command_id.clone(),
                        a.text.clone(),
                        a.attachments.clone(),
                        a.command.clone(),
                        raw,
                    );
                }
                None
            }
            ComposerDo::Over { send, how } => {
                session.over(send, how);
                None
            }
        };
        serde_json::to_value(next)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A Mac that is connected, with session `a` on screen, and what the app has of its composer.
    struct App {
        host: Host,
        shown: Value,
        images: Vec<(&'static str, Option<&'static str>)>,
        /// What the app was told of the images.
        told: Value,
    }

    impl App {
        fn new() -> Self {
            let mut app = Self {
                host: Host::default(),
                shown: json!({}),
                images: Vec::new(),
                told: json!({}),
            };
            app.call(json!({"message": {"t": "welcome", "host": {}, "sessions": [{
                "id": "a", "agent": "claude", "cwd": "/src/shop", "surface": "launched", "rc": true, "status": "active", "turn": "idle",
            }]}}));
            app.call(json!({"message": {"t": "caught_up"}}));
            app.call(json!({"mac": {"online": true, "resumes": [], "catalogs": {}}}));
            app.does(json!({"opened": {}}));
            app
        }

        fn call(&mut self, mut call: Value) -> Value {
            if call.get("now").is_none() {
                call["now"] = 1.into();
            }
            let answer = self.host.call(&call.to_string()).unwrap();
            let mut answer: Value = serde_json::from_slice(&answer).unwrap();
            for change in answer["changes"].as_array().unwrap() {
                for field in ["composer", "draft", "unanswered", "pending"] {
                    if let Some(value) = change["set"].get(field) {
                        self.shown[field] = value.clone();
                    }
                }
                if let Some(told) = change.get("images") {
                    self.told = told.clone();
                }
            }
            answer["answer"].take()
        }

        fn does(&mut self, what: Value) -> Value {
            let call = json!({"images": self.images, "sendable": true, "do": what});
            self.call(json!({"s": "a", "do": {"composer": call}}))
        }

        fn write(&mut self, text: &str) {
            self.call(json!({"s": "a", "do": {"write": {"text": text}}}));
        }

        fn over(&mut self, send: &Value, how: Value) {
            self.does(json!({"over": {"send": send, "how": how}}));
        }

        fn says(&mut self, seq: i64, command_id: &Value, state: &str) {
            self.call(json!({"message": {
                "t": "event", "s": "a", "seq": seq, "at": seq, "kind": "prompt.state", "command_id": command_id, "state": state,
            }, "images": self.images}));
        }

        fn cancelled(&mut self, seq: i64, command_id: &Value) {
            self.call(json!({"message": {
                "t": "event", "s": "a", "seq": seq, "at": seq, "kind": "prompt.state", "command_id": command_id,
                "state": "discarded", "reason": "cancelled", "detail": {"code": "cancelled"},
            }, "images": self.images}));
        }

        fn error(&self) -> &Value {
            &self.shown["composer"]["error"]
        }

        fn is_sending(&self) -> bool {
            self.shown["composer"]["sending"] == true
        }
    }

    #[test]
    fn images_are_uploaded_before_it_goes_and_leave_with_it() {
        let mut app = App::new();
        app.images = vec![("i1", None)];
        app.write(" look ");
        let next = app.does(json!({"send": {}}));
        let send = &next["upload"]["send"];
        assert!(app.is_sending());
        app.images = vec![("i1", Some("u1"))];
        let next = app.does(json!({"uploaded": {"send": send, "images": ["i1"], "ids": ["u1"]}}));
        let attempt = &next["send"]["attempt"];
        assert_eq!(
            (&attempt["text"], &attempt["attachments"]),
            (&json!("look"), &json!(["u1"]))
        );
        app.does(json!({"handed": {"send": send}}));
        assert_eq!(app.shown["pending"][0]["images"], 1);
        app.over(send, json!({"taken": {}}));
        assert_eq!(app.told, json!({"clear": ["i1"]}));
        assert_eq!(app.shown["draft"], "");
        assert!(!app.is_sending());
        assert_eq!(app.shown["unanswered"], json!([]));
    }

    #[test]
    fn what_was_written_elsewhere_goes_after_what_is_written() {
        for (written, left) in [("", "one"), ("two", "two one"), ("one", "one")] {
            let mut app = App::new();
            app.write(written);
            app.call(json!({"s": "a", "do": {"given": {"text": " one\n", "images": ["i1"]}}}));
            assert_eq!(app.shown["draft"], left, "{written}");
            assert_eq!(app.told, json!({"take": ["i1"]}));
        }
    }

    #[test]
    fn one_cancelled_comes_back_above_what_is_written() {
        // What is written meanwhile, and what is there then.
        for (written, left) in [
            ("", "one"),
            ("two", "one\ntwo"),
            ("not one of them", "one\nnot one of them"),
            // The same again, as another instruction.
            ("one", "one\none"),
        ] {
            let mut app = App::new();
            app.write("one");
            let mut next = app.does(json!({"send": {}}))["send"].take();
            let (send, id) = (next["send"].take(), next["attempt"]["command_id"].take());
            app.does(json!({"handed": {"send": send}}));
            app.says(1, &id, "queued");
            app.over(&send, json!({"taken": {}}));
            app.write(written);
            app.call(json!({"s": "a", "do": {"cancel_began": {"id": id}}}));
            app.cancelled(2, &id);
            assert_eq!(app.shown["draft"], left, "{written}");
        }
    }

    #[test]
    fn one_cancelled_before_the_answer_to_its_sending_is_there_once() {
        let mut app = App::new();
        app.write("one");
        let mut next = app.does(json!({"send": {}}))["send"].take();
        let id = next["attempt"]["command_id"].take();
        app.does(json!({"handed": {"send": next["send"]}}));
        app.says(1, &id, "queued");
        app.write("one more");
        app.call(json!({"s": "a", "do": {"cancel_began": {"id": id}}}));
        app.cancelled(2, &id);
        app.over(&next["send"], json!({"taken": {}}));
        assert_eq!(app.shown["draft"], "one more");
    }

    #[test]
    fn what_goes_while_one_comes_back_above_it_leaves() {
        let mut app = App::new();
        app.write("one");
        let mut next = app.does(json!({"send": {}}))["send"].take();
        let one = next["attempt"]["command_id"].take();
        app.does(json!({"handed": {"send": next["send"]}}));
        app.says(1, &one, "queued");
        app.over(&next["send"], json!({"taken": {}}));
        // Its image is on its way while the one before is cancelled.
        app.write("two");
        app.images = vec![("i1", None)];
        let send = app.does(json!({"send": {}}))["upload"]["send"].take();
        app.call(json!({"s": "a", "do": {"cancel_began": {"id": one}}}));
        app.cancelled(2, &one);
        assert_eq!(app.shown["draft"], "one\ntwo");
        app.images = vec![("i1", Some("u1"))];
        let next = app.does(json!({"uploaded": {"send": send, "images": ["i1"], "ids": ["u1"]}}));
        assert_eq!(next["send"]["attempt"]["text"], "two");
        app.does(json!({"handed": {"send": send}}));
        app.over(&send, json!({"taken": {}}));
        assert_eq!(app.shown["draft"], "one");
    }

    #[test]
    fn what_was_lost_while_one_comes_back_above_it_leaves_once_the_mac_has_it() {
        // Whether the one before is cancelled before the answer is given up, or after.
        for before in [true, false] {
            let mut app = App::new();
            app.write("one");
            let mut next = app.does(json!({"send": {}}))["send"].take();
            let one = next["attempt"]["command_id"].take();
            app.does(json!({"handed": {"send": next["send"]}}));
            app.says(1, &one, "queued");
            app.over(&next["send"], json!({"taken": {}}));
            app.write("two");
            let mut next = app.does(json!({"send": {}}))["send"].take();
            let two = next["attempt"]["command_id"].take();
            app.does(json!({"handed": {"send": next["send"]}}));
            app.call(json!({"s": "a", "do": {"cancel_began": {"id": one}}}));
            if before {
                app.cancelled(2, &one);
            }
            app.over(&next["send"], json!({"lost": {"why": "Not connected"}}));
            if !before {
                app.cancelled(2, &one);
            }
            assert_eq!(app.shown["draft"], "one\ntwo");
            app.says(3, &two, "queued");
            assert_eq!(app.shown["draft"], "one", "{before}");
        }
    }

    #[test]
    fn one_cancelled_during_dictation_is_there_before_what_is_said_and_nothing_goes_by_itself() {
        let mut app = App::new();
        app.write("one");
        let mut next = app.does(json!({"send": {}}))["send"].take();
        let id = next["attempt"]["command_id"].take();
        app.does(json!({"handed": {"send": next["send"]}}));
        app.says(1, &id, "queued");
        app.over(&next["send"], json!({"taken": {}}));
        app.does(json!({"dictation_began": {}}));
        app.call(json!({"s": "a", "do": {"cancel_began": {"id": id}}}));
        app.cancelled(2, &id);
        let said = json!({"dictated": {"text": "two", "send": true, "sure": true}});
        assert_eq!(app.does(said), json!(null));
        assert_eq!(app.shown["draft"], "one two");
        assert_eq!(app.shown["composer"]["note"]["key"], LOOK_IT_OVER);
    }

    #[test]
    fn what_goes_while_only_images_come_back_leaves() {
        let mut app = App::new();
        app.images = vec![("i1", None)];
        let send = app.does(json!({"send": {}}))["upload"]["send"].take();
        app.images = vec![("i1", Some("u1"))];
        let up = json!({"uploaded": {"send": send, "images": ["i1"], "ids": ["u1"]}});
        let one = app.does(up)["send"]["attempt"]["command_id"].take();
        app.does(json!({"handed": {"send": send}}));
        app.says(1, &one, "queued");
        app.over(&send, json!({"taken": {}}));
        app.images = vec![];
        app.write("two");
        let next = app.does(json!({"send": {}}))["send"].take();
        app.does(json!({"handed": {"send": next["send"]}}));
        app.call(json!({"s": "a", "do": {"cancel_began": {"id": one}}}));
        app.cancelled(2, &one);
        app.images = vec![("i2", None)];
        app.over(&next["send"], json!({"taken": {}}));
        assert_eq!(app.shown["draft"], "");
    }

    #[test]
    fn what_the_mac_was_seen_to_have_during_the_upload_does_not_go_again() {
        let mut app = App::new();
        app.images = vec![("i1", Some("u1"))];
        app.write("look");
        let send = app.does(json!({"send": {}}))["upload"]["send"].take();
        let uploaded =
            |send: &Value| json!({"uploaded": {"send": send, "images": ["i1"], "ids": ["u1"]}});
        let id = app.does(uploaded(&send))["send"]["attempt"]["command_id"].take();
        app.does(json!({"handed": {"send": send}}));
        app.over(&send, json!({"lost": {"why": "No answer."}}));
        assert_eq!(app.error(), "No answer.");
        assert_eq!(app.shown["draft"], "look");
        // Sent again, and seen on the Mac before it goes.
        let send = app.does(json!({"send": {}}))["upload"]["send"].take();
        app.says(1, &id, "delivered");
        assert_eq!(app.does(uploaded(&send)), Value::Null);
        assert!(!app.is_sending());
        assert_eq!(
            (app.shown["draft"].as_str(), app.error()),
            (Some(""), &Value::Null)
        );
        // With its images gone, nothing goes either.
        app.write("look");
        let send = app.does(json!({"send": {}}))["upload"]["send"].take();
        app.images.clear();
        let none = json!({"uploaded": {"send": send, "images": [], "ids": []}});
        assert_eq!(app.does(none), Value::Null);
        assert!(!app.is_sending());
    }

    #[test]
    fn the_same_goes_as_the_same_command_only_while_the_mac_may_have_it() {
        let mut app = App::new();
        app.write("go on");
        let mut goes = |handed: bool, how: Value| {
            let next = app.does(json!({"send": {}}));
            let send = &next["send"]["send"];
            if handed {
                app.does(json!({"handed": {"send": send}}));
            }
            app.over(send, how);
            next["send"]["attempt"]["command_id"].clone()
        };
        let lost = || json!({"lost": {"why": "No answer."}});
        let never_left = goes(false, lost());
        let left = goes(true, lost());
        assert_ne!(never_left, left);
        // Not handed over this time, but it was before.
        assert_eq!(goes(false, lost()), left);
        assert_eq!(
            goes(
                true,
                json!({"refused": {"attachments": false, "why": "No."}})
            ),
            left
        );
        assert_ne!(goes(true, json!({"taken": {}})), left);
    }

    #[test]
    fn the_same_words_are_the_same_however_their_accents_are_written() {
        let mut app = App::new();
        let mut goes = |text: &str| {
            app.write(text);
            let next = app.does(json!({"send": {}}));
            let send = &next["send"]["send"];
            app.does(json!({"handed": {"send": send}}));
            app.over(send, json!({"lost": {"why": "No answer."}}));
            next["send"]["attempt"]["command_id"].clone()
        };
        let first = goes("caf\u{e9}");
        assert_eq!(goes("cafe\u{301}"), first);
        assert_ne!(goes("cafe"), first);
    }

    #[test]
    fn an_error_is_over_once_the_mac_is_seen_to_have_it() {
        let mut app = App::new();
        app.write("go on");
        let next = app.does(json!({"send": {}}));
        app.does(json!({"handed": {"send": next["send"]["send"]}}));
        app.over(
            &next["send"]["send"],
            json!({"lost": {"why": "No answer."}}),
        );
        app.write("go on, slowly");
        assert_eq!(app.error(), "No answer.");
        app.says(1, &next["send"]["attempt"]["command_id"], "queued");
        assert_eq!(
            (app.error(), app.shown["draft"].as_str()),
            (&Value::Null, Some("go on, slowly"))
        );
    }

    #[test]
    fn a_new_composer_hears_nothing_of_what_the_last_one_sent() {
        let mut app = App::new();
        app.write("go on");
        let send = app.does(json!({"send": {}}))["send"]["send"].take();
        app.does(json!({"handed": {"send": send}}));
        app.does(json!({"opened": {}}));
        assert!(!app.is_sending());
        app.over(
            &send,
            json!({"refused": {"attachments": true, "why": "No."}}),
        );
        assert_eq!(app.error(), &Value::Null);
        // ...but its images are uploaded anew, and it waits no more.
        assert_eq!(app.told, json!({"forget": true}));
        assert_eq!(
            (&app.shown["pending"], &app.shown["unanswered"]),
            (&json!([]), &json!([]))
        );
        // Nor does its end end what the new one sends.
        let first = app.does(json!({"send": {}}))["send"]["send"].take();
        app.does(json!({"opened": {}}));
        let second = app.does(json!({"send": {}}))["send"]["send"].take();
        app.over(&first, json!({"not_uploaded": {}}));
        assert!(app.is_sending());
        app.over(&second, json!({"taken": {}}));
        assert_eq!(app.shown["draft"], "");
    }

    #[test]
    fn the_same_words_for_other_images_stay() {
        let mut app = App::new();
        app.images = vec![("i1", Some("u1"))];
        app.write("look");
        let send = app.does(json!({"send": {}}))["upload"]["send"].take();
        app.does(json!({"uploaded": {"send": send, "images": ["i1"], "ids": ["u1"]}}));
        app.does(json!({"handed": {"send": send}}));
        app.does(json!({"opened": {}}));
        app.images = vec![("i2", None)];
        app.over(&send, json!({"taken": {}}));
        assert_eq!(app.shown["draft"], "look");
    }

    #[test]
    fn images_sent_without_words_leave_when_one_comes_back_meanwhile() {
        let mut app = App::new();
        app.write("one");
        let mut next = app.does(json!({"send": {}}))["send"].take();
        let one = next["attempt"]["command_id"].take();
        app.does(json!({"handed": {"send": next["send"]}}));
        app.says(1, &one, "queued");
        app.over(&next["send"], json!({"taken": {}}));
        // Only an image, whose answer is lost.
        app.images = vec![("i1", Some("u1"))];
        let send = app.does(json!({"send": {}}))["upload"]["send"].take();
        let mut next =
            app.does(json!({"uploaded": {"send": send, "images": ["i1"], "ids": ["u1"]}}));
        let two = next["send"]["attempt"]["command_id"].take();
        app.does(json!({"handed": {"send": send}}));
        app.over(&send, json!({"lost": {"why": "Not connected"}}));
        app.call(json!({"s": "a", "do": {"cancel_began": {"id": one}}}));
        app.cancelled(2, &one);
        assert_eq!(app.shown["draft"], "one");
        // Another image is there by now, as when the one before had some.
        app.images.push(("i2", None));
        app.says(3, &two, "queued");
        assert_eq!(app.shown["draft"], "one");
        assert_eq!(app.told["clear"], json!(["i1"]));
    }

    #[test]
    fn the_same_words_for_other_images_stay_when_only_images_come_back() {
        let mut app = App::new();
        // Only an image, in the queue.
        app.images = vec![("i0", Some("u0"))];
        let send = app.does(json!({"send": {}}))["upload"]["send"].take();
        let mut next =
            app.does(json!({"uploaded": {"send": send, "images": ["i0"], "ids": ["u0"]}}));
        let first = next["send"]["attempt"]["command_id"].take();
        app.does(json!({"handed": {"send": send}}));
        app.says(1, &first, "queued");
        app.over(&send, json!({"taken": {}}));
        app.images = vec![("i1", Some("u1"))];
        app.write("look");
        let send = app.does(json!({"send": {}}))["upload"]["send"].take();
        app.does(json!({"uploaded": {"send": send, "images": ["i1"], "ids": ["u1"]}}));
        app.does(json!({"handed": {"send": send}}));
        app.does(json!({"opened": {}}));
        app.images = vec![("i2", None)];
        app.call(json!({"s": "a", "do": {"cancel_began": {"id": first}}}));
        app.cancelled(2, &first);
        app.over(&send, json!({"taken": {}}));
        assert_eq!(app.shown["draft"], "look");
    }

    #[test]
    fn dictation_sends_itself_as_words_alone_and_only_in_front() {
        let mut app = App::new();
        let said = |text: &str, sure: bool| json!({"dictated": {"text": text, "send": true, "sure": sure}});
        app.does(json!({"dictation_began": {}}));
        // Tapped, it would be the app's own.
        let next = app.does(said("/copy", true));
        assert_eq!(next["send"]["attempt"]["text"], "/copy");
        assert_eq!(next["send"]["attempt"]["command"], Value::Null);
        app.over(&next["send"]["send"], json!({"taken": {}}));
        app.does(json!({"dictation_began": {}}));
        assert_eq!(app.does(said("go on", false)), Value::Null);
        assert_eq!(app.shown["composer"]["note"]["key"], LOOK_IT_OVER);
        // Something was written before it.
        app.does(json!({"dictation_began": {}}));
        assert_eq!(app.shown["composer"]["note"], Value::Null);
        assert_eq!(app.does(said("slowly", true)), Value::Null);
        assert_eq!(app.shown["draft"], "go on slowly");
        app.write("/copy");
        assert!(app.does(json!({"send": {}}))["perform"]["command"].is_u64());
    }

    #[test]
    fn dictation_held_back_stays_to_be_looked_over() {
        let mut app = App::new();
        app.does(json!({"dictation_began": {}}));
        let said = json!({"dictated": {"text": "go on", "send": true, "sure": true}});
        let next = app.does(said);
        app.write("go on, slowly");
        app.over(&next["send"]["send"], json!({"held": {}}));
        assert!(!app.is_sending());
        assert_eq!(app.shown["composer"]["note"]["key"], LOOK_IT_OVER);
        assert_eq!(app.shown["draft"], "go on, slowly");
        // It never left: the same words are another instruction.
        assert_eq!(app.shown["unanswered"], json!([]));
    }

    #[test]
    fn a_built_in_whose_answer_was_lost_is_the_same_command_for_ten_minutes() {
        let mut app = App::new();
        let mut at = |now: i64, what: Value| app.call(json!({"now": now, "s": "a", "do": what}));
        let sending = json!({"sending": {"name": "compact", "args": "keep the API"}});
        let first = at(1, sending.clone());
        let lost = json!({"command_failed": {"id": first, "refused": false}});
        at(1, lost.clone());
        assert_eq!(at(30_000, sending.clone()), first);
        at(30_000, lost);
        assert_ne!(at(600_001, sending), first);
    }
}
