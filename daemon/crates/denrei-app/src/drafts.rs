//! What is written and not sent, for the app to keep across its restarts: the words in the composer
//! of each session, and those of New Session. Their images aren't kept.

use std::{collections::BTreeMap, sync::Arc};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    Host,
    session::{Attempt, Left, Session},
};

/// How long the words for a session that isn't here are kept: it may be resumed.
const KEPT: i64 = 7 * 24 * 60 * 60 * 1000;

/// The words in a session's composer.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Words {
    text: String,
    /// When they were written, by the device's clock in milliseconds.
    at: i64,
    /// The instructions sent with them whose answers haven't come. Once the Mac is seen to have one,
    /// its words go, and sent again unchanged, it runs once.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sent: Vec<Sent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Sent {
    attempt: Arc<Attempt>,
    /// What the composer had.
    draft: String,
    /// What came back above that since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    above: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Drafts {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    sessions: BTreeMap<String, Words>,
    /// Those of New Session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    new: Option<String>,
    /// ...from before the app was started again, until New Session takes them.
    #[serde(skip)]
    waiting: Option<String>,
    /// The app has others.
    #[serde(skip)]
    changed: bool,
    /// The Mac is: nothing of it is kept any more.
    #[serde(skip)]
    forgotten: bool,
}

impl Drafts {
    /// What the app kept, as it starts.
    pub fn restore(&mut self, kept: &Value) {
        if let Ok(kept) = Self::deserialize(kept) {
            *self = kept;
            self.waiting.clone_from(&self.new);
        }
    }

    pub fn forget(&mut self) {
        *self = Self {
            changed: true,
            forgotten: true,
            ..Self::default()
        };
    }

    /// For New Session as it opens.
    pub fn take_new(&mut self) -> Option<String> {
        self.waiting.take()
    }

    fn put(&mut self, s: &str, session: &Session, now: i64) {
        let sent = session.sent_from_composer();
        let none = session.draft.trim().is_empty();
        let text = if none { "" } else { &*session.draft };
        match self.sessions.get(s) {
            Some(was) if was.text == text && was.sent == sent => return,
            None if none && sent.is_empty() => return,
            _ => self.changed = true,
        }
        if none && sent.is_empty() {
            self.sessions.remove(s);
        } else {
            let words = Words {
                text: text.to_owned(),
                at: now,
                sent,
            };
            self.sessions.insert(s.to_owned(), words);
        }
    }
}

impl Session {
    /// What went out from the composer, or is about to, and has no answer, also when the composer
    /// was changed since: its words may be sent again.
    fn sent_from_composer(&self) -> Vec<Sent> {
        let going = |id: &String| self.composer.keeps(id);
        let left = self.left.iter().filter(|l| !going(&l.command_id));
        let left = left.filter_map(|l| {
            let mut unanswered = self.unanswered().iter();
            let attempt = unanswered.find(|a| a.command_id == l.command_id)?;
            Some((attempt, &l.draft, &l.above))
        });
        self.composer
            .going()
            .chain(left)
            .map(|(attempt, draft, above)| Sent {
                attempt: attempt.clone(),
                draft: draft.clone(),
                above: above.clone(),
            })
            .collect()
    }

    fn write_again(&mut self, words: Words) {
        self.draft = words.text;
        for Sent {
            attempt,
            draft,
            above,
        } in words.sent
        {
            self.left.push(Left {
                command_id: attempt.command_id.clone(),
                draft,
                above,
                images: None,
            });
            self.await_again(attempt);
        }
    }
}

impl Host {
    /// The words kept for session `id`, which is new here, go to its composer.
    pub(crate) fn write_again(&mut self, id: &str) {
        let words = self.drafts.sessions.get(id).cloned();
        if let Some(words) = words
            && let Some(session) = self.session(id)
        {
            session.write_again(words);
        }
    }

    /// All of the Mac's sessions are here by now.
    pub(crate) fn drop_old_drafts(&mut self, now: i64) {
        let (here, drafts) = (&self.sessions, &mut self.drafts);
        let before = drafts.sessions.len();
        drafts
            .sessions
            .retain(|id, words| here.contains_key(id) || now - words.at < KEPT);
        drafts.changed |= drafts.sessions.len() != before;
    }

    /// All the app is to keep in place of what it has, if that is something else.
    pub(crate) fn drafts_to_keep(&mut self, now: i64) -> serde_json::Result<Option<Value>> {
        let drafts = &mut self.drafts;
        if drafts.forgotten {
            let told = !std::mem::take(&mut drafts.changed);
            return Ok((!told).then(|| Value::Object(Default::default())));
        }
        for (s, shown) in self.sessions.iter().filter(|(_, shown)| shown.touched) {
            drafts.put(s, &shown.session, now);
        }
        let written = self.form.as_ref().and_then(|form| form.unsent());
        let written = written.filter(|words| !self.launches.has_words(words));
        let new = written.or(drafts.waiting.as_deref());
        if new != drafts.new.as_deref() {
            drafts.new = new.map(str::to_owned);
            drafts.changed = true;
        }
        let changed = std::mem::take(&mut drafts.changed);
        changed.then(|| serde_json::to_value(drafts)).transpose()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const DAY: i64 = 24 * 60 * 60 * 1000;

    /// A Mac's sessions `a` and `b`, and what the app has kept, by which it is started again.
    #[derive(Default)]
    struct App {
        host: Host,
        kept: Value,
        now: i64,
    }

    impl App {
        fn new() -> Self {
            let mut app = Self::default();
            app.connect(&["a", "b"], &[]);
            app
        }

        fn call(&mut self, mut call: Value) -> Value {
            call["now"] = self.now.into();
            let said = self.host.call(&call.to_string()).unwrap();
            let mut said: Value = serde_json::from_slice(&said).unwrap();
            if let Some(drafts) = said.get("drafts") {
                self.kept = drafts.clone();
            }
            said["answer"].take()
        }

        fn connect(&mut self, sessions: &[&str], events: &[Value]) {
            let listed = |id: &&str| json!({"id": id, "agent": "claude", "cwd": "/src/shop", "surface": "launched", "rc": true, "status": "active", "turn": "idle"});
            let sessions: Vec<_> = sessions.iter().map(listed).collect();
            self.call(json!({"message": {"t": "welcome", "host": {}, "sessions": sessions}}));
            for event in events {
                self.call(json!({"message": event}));
            }
            self.call(json!({"message": {"t": "caught_up"}}));
            self.call(
                json!({"mac": {"online": true, "resumes": [], "catalogs": {}, "defaults": []}}),
            );
        }

        fn start_again(&mut self) {
            self.host = Host::default();
            let kept = json!({"drafts": self.kept});
            self.call(json!({"launches": {"kept": kept}}));
        }

        fn does(&mut self, s: &str, what: Value) -> Value {
            self.call(json!({"s": s, "do": what}))
        }

        fn write(&mut self, s: &str, text: &str) {
            self.does(s, json!({"write": {"text": text}}));
        }

        /// Sends what the composer has, up to where the channel took it: its command.
        fn send(&mut self, s: &str) -> String {
            let composer =
                |what: Value| json!({"composer": {"images": [], "sendable": true, "do": what}});
            let next = self.does(s, composer(json!({"send": {}})));
            let send = &next["send"];
            self.does(s, composer(json!({"handed": {"send": send["send"]}})));
            send["attempt"]["command_id"].as_str().unwrap().to_owned()
        }

        fn written(&self, s: &str) -> &str {
            &self.host.sessions[s].session.draft
        }

        fn form(&mut self, what: Value) -> Value {
            let n = self.host.forms;
            self.call(json!({"form": {"n": n, "do": what}}))
        }

        fn open_form(&mut self) -> String {
            self.form(json!({"open": {"agent": "claude", "remembered": {}}}));
            self.host
                .form
                .as_ref()
                .unwrap()
                .unsent()
                .unwrap_or_default()
                .to_owned()
        }
    }

    #[test]
    fn what_is_written_is_there_after_a_restart_until_it_goes() {
        let mut app = App::new();
        app.write("a", "one");
        app.write("b", "two");
        app.write("b", " ");
        app.start_again();
        app.connect(&["a", "b"], &[]);
        assert_eq!((app.written("a"), app.written("b")), ("one", ""));
        app.write("a", "");
        assert_eq!(app.kept, json!({}));
    }

    #[test]
    fn only_what_changed_is_told() {
        let mut app = App::new();
        app.write("a", "one");
        app.kept = Value::Null;
        app.write("a", "one");
        app.connect(&["a", "b"], &[]);
        assert_eq!(app.kept, Value::Null);
    }

    #[test]
    fn what_the_mac_has_goes_once_that_is_seen() {
        for (then, left) in [("", ""), (" and more", "one and more")] {
            let mut app = App::new();
            app.write("a", "one");
            let command = app.send("a");
            app.start_again();
            app.connect(&["a"], &[]);
            assert_eq!(app.written("a"), "one", "until the answer is known");
            let more = format!("one{then}");
            app.write("a", &more);
            app.start_again();
            let seen = json!({"t": "event", "s": "a", "seq": 1, "at": 1, "kind": "message.user", "text": "one", "origin": "device", "command_id": command});
            app.connect(&["a"], &[seen]);
            assert_eq!(app.written("a"), left);
            assert_eq!(app.kept == json!({}), left.is_empty());
        }
    }

    #[test]
    fn sent_again_after_a_restart_it_is_the_same_command() {
        let mut app = App::new();
        app.write("a", "one");
        let command = app.send("a");
        app.start_again();
        app.connect(&["a"], &[]);
        assert_eq!(app.send("a"), command);
        app.write("a", "two");
        app.start_again();
        app.connect(&["a"], &[]);
        assert_ne!(app.send("a"), command);
    }

    #[test]
    fn changed_and_changed_back_it_is_the_same_command() {
        for between in ["one and more", ""] {
            let mut app = App::new();
            app.write("a", "one");
            let command = app.send("a");
            app.write("a", between);
            app.start_again();
            app.connect(&["a"], &[]);
            assert_eq!(app.written("a"), between);
            app.write("a", "one");
            assert_eq!(app.send("a"), command);
        }
    }

    #[test]
    fn a_command_is_kept_before_it_goes_out() {
        let mut app = App::new();
        app.write("a", "one");
        let send = json!({"composer": {"images": [], "sendable": true, "do": {"send": {}}}});
        let next = app.does("a", send);
        let kept = &app.kept["sessions"]["a"]["sent"];
        assert_eq!(kept.as_array().unwrap().len(), 1);
        assert_eq!(kept[0]["attempt"], next["send"]["attempt"]);
        let over = json!({"send": next["send"]["send"], "how": {"taken": {}}});
        app.does(
            "a",
            json!({"composer": {"images": [], "sendable": true, "do": {"over": over}}}),
        );
        assert_eq!(app.kept, json!({}));
    }

    #[test]
    fn words_for_a_session_that_isnt_here_are_kept_a_week() {
        let mut app = App::new();
        app.write("a", "one");
        app.start_again();
        app.now = 6 * DAY;
        app.connect(&["b"], &[]);
        app.connect(&["a", "b"], &[]);
        assert_eq!(app.written("a"), "one", "resumed");
        app.start_again();
        app.now = 8 * DAY;
        app.connect(&["b"], &[]);
        assert_eq!(app.kept, json!({}));
    }

    #[test]
    fn new_sessions_words_are_there_when_it_is_opened_again() {
        let mut app = App::new();
        assert_eq!(app.open_form(), "");
        app.form(json!({"write": "one"}));
        app.start_again();
        app.connect(&["a"], &[]);
        assert_eq!(app.kept, json!({"new": "one"}), "also while it isn't open");
        assert_eq!(app.open_form(), "one");
        app.form(json!({"cancel": {}}));
        assert_eq!(app.kept, json!({}));
        assert_eq!(app.open_form(), "");
    }

    #[test]
    fn what_a_launch_has_isnt_kept_twice() {
        let mut app = App::new();
        app.open_form();
        app.form(json!({"write": "one"}));
        let request = json!({"agent": "claude", "path": "/src/shop", "prompt": "one"});
        app.form(json!({"send": {"request": request}}));
        assert_eq!(app.kept, json!({}), "the request is kept with the launches");
        let sent = app.host.launches.unanswered.as_ref().unwrap();
        let command = sent.command.clone();
        app.form(json!({"refused": {"command": command, "why": {"key": "No"}, "in_app": false}}));
        assert_eq!(app.host.form.as_ref().unwrap().unsent(), Some("one"));
        assert_eq!(app.kept, json!({}), "also refused, until that is read");
        app.form(json!({"read": {}}));
        assert_eq!(app.kept, json!({"new": "one"}));
    }

    #[test]
    fn what_a_launch_started_with_is_not_kept() {
        let mut app = App::new();
        app.open_form();
        app.form(json!({"write": "one"}));
        let request = json!({"agent": "claude", "path": "/src/shop", "prompt": "one"});
        app.form(json!({"send": {"request": request}}));
        let command = app
            .host
            .launches
            .unanswered
            .as_ref()
            .unwrap()
            .command
            .clone();
        // The Mac's word comes in place of its answer.
        app.call(json!({"message": {"t": "event", "s": "", "seq": 5, "at": 5, "kind": "launch.updated", "launch": "l1", "agent": "claude", "path": "/src/shop", "state": "starting", "command_id": command}}));
        assert!(app.host.launches.unanswered.is_none());
        assert_eq!(app.kept, json!({}));
    }

    #[test]
    fn a_launch_being_changed_goes_on_being_changed() {
        let mut app = App::new();
        app.open_form();
        let request = json!({"agent": "claude", "path": "/src/shop", "prompt": "one"});
        app.form(json!({"send": {"request": request}}));
        let sent = app.host.launches.unanswered.as_ref().unwrap();
        let unanswered = json!(sent);
        app.form(json!({"lost": {"command": sent.command, "handed": true, "why": {"key": "No"}}}));
        app.form(json!({"change": {}}));
        app.form(json!({"write": "two"}));
        assert_eq!(app.kept, json!({"new": "two"}));
        app.form(json!({"as_it_was": {}}));
        assert_eq!(app.kept, json!({"new": "two"}));
        app.host = Host::default();
        let kept = json!({"drafts": app.kept, "launch.unanswered": unanswered});
        app.call(json!({"launches": {"kept": kept}}));
        assert_eq!(app.open_form(), "", "it shows the request as it was sent");
        app.form(json!({"change": {}}));
        assert_eq!(app.host.form.as_ref().unwrap().unsent(), Some("two"));
        app.form(json!({"cancel": {}}));
        assert_eq!(app.kept, json!({}));
        // The Mac refused it meanwhile.
        let refused = json!({"command": "k", "launch": null, "refusal": {"key": "No"}, "request": unanswered["request"], "attachments_refused": false});
        app.host = Host::default();
        app.kept = json!({"new": "two"});
        let kept = json!({"drafts": app.kept, "launch.settled": refused});
        app.call(json!({"launches": {"kept": kept}}));
        app.open_form();
        app.form(json!({"settled": {}}));
        app.form(json!({"read": {}}));
        assert_eq!(app.host.form.as_ref().unwrap().unsent(), Some("two"));
        assert_eq!(app.kept, json!({"new": "two"}));
    }

    #[test]
    fn a_mac_forgotten_leaves_nothing() {
        let mut app = App::new();
        app.write("a", "one");
        app.send("a");
        app.write("b", "three");
        app.open_form();
        app.form(json!({"write": "two"}));
        app.call(json!({"launches": {"forget": {}}}));
        assert_eq!(app.kept, json!({}));
        app.connect(&["a", "b"], &[]);
        assert_eq!(app.kept, json!({}));
    }
}
