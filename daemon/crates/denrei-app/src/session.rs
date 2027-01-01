//! What the app knows about one session: its state, its timeline and what waits to be sent.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::commands::{self, Case, Commands, Instruction, Offered, Typed};
use crate::compose::{Composer, ComposerShown};
use crate::event::{
    Approval, AtMac, Body, Event, Notice, PromptCommand, PromptState, Raw, Summary, ToolFinished,
    ToolStarted, turn,
};
use crate::images::{Images, Uploaded};
use crate::json::Read;
use crate::launches::{CopyShown, Copying};
use crate::markdown;
use crate::may::{May, Section};
use crate::new_id;
use crate::rows::{Delivery, Failure, Files, Kind, NextStep, Row, Rows, Tool, ToolEnd};
use crate::settings::Choice;
use crate::side::Side;
use crate::tasks::{self, Task, Tasks};
use crate::text::{LINE_ENDS, MacText, Text, has, known, same, say, tr};

pub(crate) const CLAUDE_WORKTREES: &str = "/.claude/worktrees/";
pub(crate) const CODEX_WORKTREES: &str = "/.codex/worktrees/";
const INFO: &str = "info";
const WARN: &str = "warn";

/// How long a command whose answer never came is sent again as the same.
const AGAIN: i64 = 600_000;

/// An instruction as it goes to the Mac. Sent again unchanged, it keeps its command, so it runs
/// once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Attempt {
    pub text: String,
    pub attachments: Vec<String>,
    pub command: Option<PromptCommand>,
    pub command_id: String,
    pub sent_at: i64,
}

impl Attempt {
    /// It is this instruction.
    pub fn is(&self, text: &str, attachments: &[String], command: Option<&PromptCommand>) -> bool {
        same(&self.text, text)
            && self.attachments == attachments
            && match (&self.command, command) {
                (Some(one), Some(other)) => one.same(other),
                (one, other) => one.is_none() && other.is_none(),
            }
    }
}

/// An instruction that hasn't reached the agent yet, shown at the end of the timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Pending {
    pub command_id: String,
    pub text: String,
    pub images: i32,
    pub delivery: Delivery,
    pub command: Option<PromptCommand>,
    /// How many times the Mac refused it before.
    pub failures: u32,
    /// Its text isn't all the Mac has of it.
    pub partial: bool,
}

/// What the session's running turn is doing, for the row at the end of its timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Activity {
    Thinking,
    Running {
        name: String,
        /// What it is about, as shown, and whole for a screen reader.
        about: String,
        whole: String,
    },
    Approval,
    WaitingAtMac,
    Stopping,
}

/// What a session is called.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Title {
    pub text: String,
    /// It is an instruction's line, which the app cuts to a length.
    pub long: bool,
}

/// A built-in command (`session.command`) sent from here, until what came of it is known.
#[derive(Clone)]
struct SentCommand {
    id: String,
    name: String,
    args: String,
    /// What the composer had for it.
    written: String,
    at: i64,
    state: SentState,
    /// The composer as it was once `written` was back in it.
    restored: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SentState {
    Sent,
    /// The Mac answered that it runs it.
    Taken,
    /// The answer didn't come: the Mac may have it.
    Lost,
}

/// The composer as an unanswered instruction left it: its words stay there, to be sent again.
pub(crate) struct Left {
    pub command_id: String,
    pub draft: String,
    /// What came back above that since: words, or none when only images did.
    pub above: Option<String>,
    pub images: Option<Uploaded>,
}

/// What stays in the composer once what was sent from it as `sent` goes: what came back `above` it
/// since. None when it was changed since: all of it stays. `as_sent`: with the same images.
pub(crate) fn rest(now: &str, sent: &str, above: Option<&str>, as_sent: bool) -> Option<String> {
    if as_sent && same(now, sent) {
        return Some(String::new());
    }
    above
        .filter(|above| is_above(now, above, sent))
        .map(|above| above.trim_end().to_owned())
}

/// `now` is `above`, then `sent`: of one without words, only what is above, with no line after it.
pub(crate) fn is_above(now: &str, above: &str, sent: &str) -> bool {
    same(now.trim_end(), format!("{above}{sent}").trim_end())
}

/// What was handed over, for the composer to have back if the Mac drops it.
#[derive(Clone)]
struct Handed {
    id: String,
    text: String,
    draft: String,
    attachments: Vec<String>,
    /// Answered: its words left the composer, and the same ones there are another instruction's.
    gone: bool,
}

struct Call {
    id: Option<String>,
    name: String,
    summary: String,
}

/// Something by command, for the latest ones.
struct ByCommand<T> {
    of: HashMap<String, T>,
    order: VecDeque<String>,
}

impl<T> Default for ByCommand<T> {
    fn default() -> Self {
        Self {
            of: HashMap::new(),
            order: VecDeque::new(),
        }
    }
}

impl<T> ByCommand<T> {
    /// The one that had to go for it, if any.
    fn keep(&mut self, key: &str, value: T) -> Option<String> {
        if self.of.insert(key.to_owned(), value).is_none() {
            self.order.push_back(key.to_owned());
        }
        if self.order.len() <= 64 {
            return None;
        }
        let gone = self.order.pop_front()?;
        self.of.remove(&gone);
        Some(gone)
    }
}

/// The latest 32 of something.
#[derive(Default)]
struct Latest(Arc<Vec<String>>);

impl Latest {
    fn add(&mut self, one: &str) {
        if self.has(one) {
            return;
        }
        let list = Arc::make_mut(&mut self.0);
        list.push(one.to_owned());
        if list.len() > 32 {
            list.remove(0);
        }
    }

    fn has(&self, one: &str) -> bool {
        self.0.iter().any(|s| s == one)
    }
}

pub(crate) struct Session {
    summary: Summary,
    pub rows: Rows,
    /// The latest final reply that came live: read aloud when that is on.
    latest_reply: Option<Arc<(String, String)>>,
    pub side: Side,
    /// The running turn's generation: a new one means the last turn's tools aren't running.
    turn_gen: Option<i64>,
    /// The tools running, the latest last.
    running: Vec<Call>,
    /// The latest turn was stopped, and none has begun since.
    turn_stopped: bool,
    /// When the running turn started, by the Mac's clock, or when this device first saw it run.
    turn_since: Option<i64>,
    /// How far each instruction sent from a device got.
    deliveries: ByCommand<Delivery>,
    /// Instructions refused or discarded after they were handed over.
    failures: ByCommand<Failure>,
    /// Instructions not yet delivered, the latest last.
    pending: Vec<Arc<Pending>>,
    /// Sent or about to be, with no answer yet: any may have reached the Mac.
    unanswered: Vec<Arc<Attempt>>,
    pub left: Vec<Left>,
    /// The failures of an instruction sent again, for its new row.
    resent: Option<(String, u32)>,
    refused: Latest,
    handed: VecDeque<Handed>,
    dropped: Latest,
    images_back: Latest,
    /// The open approval, if any (only the latest can be answered).
    approval: Option<Arc<Approval>>,
    /// Between a welcome and its `caught_up`. The welcome says only whether an approval is open,
    /// not which: until the replay is over, one kept from before shows but can't be answered.
    catching_up: bool,
    /// Unsent text in the composer.
    pub draft: String,
    /// The images there, as the app said with what it asks now.
    pub images: Images,
    last_seq: i64,
    last_activity: i64,
    /// The Mac no longer lists it: only a live update, or a welcome with it, brings it back.
    gone: bool,
    /// The latest assistant line, for the session list.
    last_line: Option<String>,
    /// The latest instruction's first line: names a session that has no title.
    last_prompt: Option<String>,
    /// Its conversation's title, as the Mac last listed it among the past ones.
    conversation_title: Option<String>,
    sent: Vec<SentCommand>,
    /// The Mac can take an instruction out of its queue.
    pub cancels: bool,
    /// The instructions Cancel was tapped for, while the Mac hasn't answered.
    cancelling: Vec<String>,
    /// Those cancelled from here, whose words come back.
    cancelled_here: HashSet<String>,
    pub copy: Copying,
    pub commands: Commands,
    pub composer: Composer,
    pub tasks: Tasks,
}

impl Session {
    pub fn new(summary: Summary) -> Self {
        Self {
            summary,
            rows: Rows::default(),
            latest_reply: None,
            side: Side::default(),
            turn_gen: None,
            running: Vec::new(),
            turn_stopped: false,
            turn_since: None,
            deliveries: ByCommand::default(),
            failures: ByCommand::default(),
            pending: Vec::new(),
            unanswered: Vec::new(),
            left: Vec::new(),
            resent: None,
            refused: Latest::default(),
            handed: VecDeque::new(),
            dropped: Latest::default(),
            images_back: Latest::default(),
            approval: None,
            catching_up: false,
            draft: String::new(),
            images: Images::default(),
            last_seq: 0,
            last_activity: 0,
            gone: false,
            last_line: None,
            last_prompt: None,
            conversation_title: None,
            sent: Vec::new(),
            cancels: false,
            cancelling: Vec::new(),
            cancelled_here: HashSet::new(),
            copy: Copying::default(),
            commands: Commands::default(),
            composer: Composer::default(),
            tasks: Tasks::default(),
        }
    }

    pub fn summary(&self) -> &Summary {
        &self.summary
    }

    fn set_summary(&mut self, summary: Summary) {
        // The title the Mac listed may have been the name the user gave: not to come back once
        // that is cleared.
        if summary.label() != self.summary.label() {
            self.conversation_title = None;
        }
        self.summary = summary;
    }

    /// An approval is open.
    pub fn asks(&self) -> bool {
        self.approval.is_some()
    }

    // What it is called, and where it is

    /// The user named it.
    pub fn named(&self) -> bool {
        self.summary.label().is_some_and(|l| !l.is_empty())
    }

    /// What the composer has, as it is sent.
    pub fn instruction(&self) -> Instruction {
        Instruction::of(&self.draft, self.commands.latest(), self.summary.agent())
    }

    /// The command the composer names that runs now, by its place among those offered, with its
    /// arguments: the app or the Mac's denrei runs it, not the agent.
    pub fn runs_now(&self) -> Option<(usize, String)> {
        let agent = self.summary.agent();
        commands::runs_now(&self.draft, self.commands.latest(), agent)
    }

    pub fn set_conversation_title(&mut self, title: Option<String>) {
        self.conversation_title = title;
    }

    /// The user's name for it, else the agent's title, else its conversation's or its latest
    /// instruction.
    pub fn title(&self) -> Title {
        let named = self.summary.label().filter(|l| !l.is_empty());
        let titled = || {
            let title = self.summary.title()?.trim();
            (!title.is_empty() && !self.names_directory(title)).then_some(title)
        };
        let short = named
            .or_else(titled)
            .or(self.conversation_title.as_deref())
            .map(str::to_owned);
        let long = short.is_none() && self.last_prompt.is_some();
        Title {
            text: short
                .or_else(|| self.last_prompt.clone())
                .unwrap_or_else(|| self.directory()),
            long,
        }
    }

    /// The name of the directory it runs in; in a worktree an agent made, of the repository's.
    pub fn directory(&self) -> String {
        file_name(&home(self.summary.cwd())).to_owned()
    }

    /// `title` is only the name of its directory, or of the repository its worktree is of.
    fn names_directory(&self, title: &str) -> bool {
        let cwd = self.summary.cwd();
        same(title, &self.directory())
            || same(title, file_name(cwd))
            || cwd
                .split_once(CLAUDE_WORKTREES)
                .is_some_and(|(repository, _)| same(title, file_name(repository)))
    }

    // The turn

    /// What the running turn is doing; nothing while none runs.
    pub fn activity(&self) -> Option<Activity> {
        if !self.summary.active() || !self.summary.rc() {
            return None;
        }
        let at_mac = self.summary.at_mac();
        match self.summary.turn() {
            turn::AWAITING_APPROVAL => Some(Activity::Approval),
            turn::STOPPING => Some(Activity::Stopping),
            turn::RUNNING => Some(self.working()),
            _ if at_mac == Some(AtMac::Busy) => Some(self.working()),
            _ if at_mac == Some(AtMac::Waiting) => Some(Activity::WaitingAtMac),
            _ => None,
        }
    }

    fn working(&self) -> Activity {
        let Some(call) = self.running.last() else {
            return Activity::Thinking;
        };
        let whole = about(&call.name, &call.summary);
        let shown = match call.name.as_str() {
            "Read" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => {
                relative(whole, self.summary.cwd()).unwrap_or(whole)
            }
            _ => whole,
        };
        Activity::Running {
            name: call.name.clone(),
            about: shown.to_owned(),
            whole: whole.to_owned(),
        }
    }

    pub fn turn_runs(&self) -> bool {
        self.summary.turn() != turn::IDLE || self.summary.at_mac().is_some()
    }

    pub fn activity_since(&self) -> Option<i64> {
        if self.summary.turn() == turn::IDLE {
            self.summary.at_mac_since()
        } else {
            self.turn_since
        }
    }

    /// The timeline ends with the row of the tool running: what the activity says is on screen
    /// just above.
    pub fn tool_shown_last(&self) -> bool {
        matches!(self.activity(), Some(Activity::Running { .. }))
            && self.pending.is_empty()
            && self
                .running
                .last()
                .is_some_and(|call| self.rows.ends_with_running(call.id.as_deref()))
    }

    /// A turn runs that Stop ends.
    pub fn stoppable(&self) -> bool {
        matches!(self.summary.turn(), turn::RUNNING | turn::AWAITING_APPROVAL)
            && !self.summary.aside()
    }

    /// It was started in a terminal at the Mac: Stop ends it there, so it asks first.
    pub fn stops_at_mac(&self) -> bool {
        self.stoppable() && self.summary.turn_at_mac()
    }

    /// The turn Stop ends.
    pub fn stop_gen(&self) -> Option<i64> {
        self.summary.turn_gen().or(self.turn_gen)
    }

    fn note_turn_seen(&mut self, now: i64) {
        self.turn_since = if self.summary.turn() == turn::IDLE {
            None
        } else {
            self.turn_since.or(Some(now))
        };
    }

    // Instructions

    /// The command for this instruction: the unanswered one if it is the same, else a new one.
    pub fn attempt(
        &mut self,
        text: String,
        attachments: Vec<String>,
        command: Option<PromptCommand>,
        now: i64,
    ) -> Arc<Attempt> {
        let same = self
            .unanswered
            .iter()
            .find(|a| a.is(&text, &attachments, command.as_ref()));
        if let Some(same) = same {
            return same.clone();
        }
        let new = Arc::new(Attempt {
            text,
            attachments,
            command,
            command_id: new_id(),
            sent_at: now,
        });
        self.unanswered.push(new.clone());
        new
    }

    pub fn unanswered(&self) -> &[Arc<Attempt>] {
        &self.unanswered
    }

    /// One sent before the app was started again.
    pub fn await_again(&mut self, attempt: Arc<Attempt>) {
        self.unanswered.push(attempt);
    }

    /// Whether the Mac got it isn't known yet.
    pub fn awaits(&self, command_id: &str) -> bool {
        self.unanswered.iter().any(|a| a.command_id == command_id)
    }

    /// The Mac dropped it: its words went back into the composer.
    pub fn was_dropped(&self, command_id: &str) -> bool {
        self.dropped.has(command_id)
    }

    /// ...and its images, to be sent anew.
    pub fn has_images_back(&self, command_id: &str) -> bool {
        self.images_back.has(command_id)
    }

    /// Answered, or never handed to the channel: a new instruction from now on.
    pub fn settled(&mut self, command_id: &str) {
        self.unanswered.retain(|a| a.command_id != command_id);
        self.went(command_id);
    }

    fn went(&mut self, command_id: &str) {
        if let Some(sent) = self.handed.iter_mut().find(|h| h.id == command_id) {
            sent.gone = true;
        }
    }

    /// What the Mac says of instruction `command_id` shows that it has it, which is as good as its
    /// answer: the same words are a new instruction from now on. With `gone`, those left in the
    /// composer go, as with the answer, unless the composer was changed since.
    fn seen(&mut self, command_id: &str, gone: bool) {
        self.unanswered.retain(|a| a.command_id != command_id);
        let Some(at) = self.left.iter().position(|l| l.command_id == command_id) else {
            return;
        };
        self.went(command_id);
        let was = self.left.remove(at);
        if !gone {
            return;
        }
        let as_sent = self.images.unchanged_since(was.images.as_ref());
        let Some(rest) = rest(&self.draft, &was.draft, was.above.as_deref(), as_sent) else {
            return;
        };
        self.draft = rest;
        if let Some(sent) = was.images {
            self.images.clear(sent);
        }
    }

    /// Handed to the channel. Until it is delivered, it shows at the end of the timeline; its text
    /// is kept a while, for the composer to have it back if the Mac drops it. `draft` is the
    /// composer's text, of which a slash command's is made.
    pub fn handed_over(
        &mut self,
        command_id: String,
        text: String,
        attachments: Vec<String>,
        command: Option<PromptCommand>,
        draft: String,
    ) {
        self.left.retain(|l| l.command_id != command_id);
        if self.is_pending(&command_id) {
            // Sent again after an unknown outcome.
            self.deliver(
                &command_id,
                &Delivery::Sending,
                Some(&Delivery::Unconfirmed),
            );
        } else if !self.deliveries.of.contains_key(&command_id) && !self.rows.has(&command_id) {
            let again = self.resent.take();
            let failures = again.filter(|(t, _)| same(t, &text)).map_or(0, |(_, n)| n);
            self.pending.push(Arc::new(Pending {
                command_id: command_id.clone(),
                text: text.clone(),
                images: count(attachments.len()),
                delivery: Delivery::Sending,
                command,
                failures,
                partial: false,
            }));
            // A queue holds 50, and more may be on their way.
            if self.pending.len() > 64 {
                self.pending.remove(0);
            }
        }
        self.keep(Handed {
            id: command_id,
            text,
            draft,
            attachments,
            gone: false,
        });
    }

    /// The instruction a launch was sent with, which wasn't delivered: kept as those sent from the
    /// composer.
    pub fn launched_with(&mut self, command_id: String, text: String, attachments: Vec<String>) {
        if text.is_empty() && attachments.is_empty() {
            return;
        }
        let images = count(attachments.len());
        let kept = self.keep(Handed {
            id: command_id.clone(),
            text: text.clone(),
            draft: text.clone(),
            attachments,
            gone: false,
        });
        if kept && !self.is_pending(&command_id) {
            self.pending.push(Arc::new(Pending {
                command_id,
                text,
                images,
                delivery: Delivery::Sending,
                command: None,
                failures: 0,
                partial: false,
            }));
        }
    }

    fn keep(&mut self, one: Handed) -> bool {
        if self.handed.iter().any(|h| h.id == one.id) {
            return false;
        }
        self.handed.push_back(one);
        // Those still waiting stay longest: their words may be asked for.
        if self.handed.len() > 64 {
            let over = self.handed.iter().position(|h| !self.is_pending(&h.id));
            self.handed.remove(over.unwrap_or(0));
        }
        true
    }

    fn is_pending(&self, command_id: &str) -> bool {
        self.pending.iter().any(|p| p.command_id == command_id)
    }

    /// `from`: only one that got that far.
    fn deliver(&mut self, command_id: &str, delivery: &Delivery, from: Option<&Delivery>) {
        for p in &mut self.pending {
            if p.command_id == command_id && from.is_none_or(|from| p.delivery == *from) {
                Arc::make_mut(p).delivery = delivery.clone();
            }
        }
    }

    /// The Mac refused it in its result: the composer keeps it and says why, so no row shows it.
    pub fn refused(&mut self, command_id: &str) {
        self.pending.retain(|p| p.command_id != command_id);
        self.remove_failed(command_id);
        self.refused.add(command_id);
    }

    fn remove_failed(&mut self, command_id: &str) {
        self.rows
            .remove(|id| id.strip_prefix("failed-") == Some(command_id));
    }

    /// Whether the Mac got it isn't known. `draft` and `images` are what the composer sent. False
    /// when what the Mac said of it came first: it has it, and this changes nothing.
    pub fn unanswered_as(
        &mut self,
        command_id: String,
        draft: String,
        images: Option<Uploaded>,
    ) -> bool {
        if !self.awaits(&command_id) {
            return false;
        }
        self.deliver(
            &command_id,
            &Delivery::Unconfirmed,
            Some(&Delivery::Sending),
        );
        self.left.push(Left {
            command_id,
            draft,
            above: None,
            images,
        });
        true
    }

    pub fn cancel_began(&mut self, command_id: String) {
        if !self.cancelling.contains(&command_id) {
            self.cancelling.push(command_id.clone());
        }
        self.cancelled_here.insert(command_id);
    }

    pub fn cancel_answered(&mut self, command_id: &str) {
        self.cancelling.retain(|c| c != command_id);
    }

    /// The Mac took it out of its queue. Cancelled from here, it is in the composer again, with
    /// its images: above what was written there meanwhile.
    fn cancelled(&mut self, command_id: &str) {
        let at = self.handed.iter().position(|h| h.id == command_id);
        let sent = at.and_then(|i| self.handed.remove(i));
        let here = self.cancelled_here.remove(command_id);
        let Some(prompt) = self.pending.iter().find(|p| p.command_id == command_id) else {
            return;
        };
        if !here || sent.is_none() && prompt.partial {
            return;
        }
        // Still there as it was sent, when this comes before the answer to its sending: it stays.
        let left = sent.as_ref().is_some_and(|s| {
            !s.gone
                && same(&self.draft, &s.draft)
                && self.images.uploaded().eq(s.attachments.iter())
        });
        if !left {
            let back = sent.as_ref().map_or(&prompt.text, |s| &s.draft).clone();
            self.put_above(command_id, &back);
        }
        self.dropped.add(command_id);
        if let Some(sent) = sent
            && !sent.attachments.is_empty()
        {
            // More than an instruction can have aren't thrown away: the user takes some out.
            self.images.put_back(&sent.attachments);
            self.images_back.add(command_id);
        }
    }

    /// The composer sends an instruction again: the old row goes, and the new one counts its
    /// failures.
    pub fn resending(&mut self, command_id: &str, text: String) {
        let failures = self.failures.of.get(command_id).map_or(0, |f| f.count);
        self.resent = Some((text, failures));
        self.remove_failed(command_id);
    }

    /// Whether an instruction the Mac dropped goes back into the composer, rather than staying as
    /// a row that wasn't delivered: an image of it was gone, or another app had just opened the
    /// conversation or archived it. With the latter its images come back too, if there is room.
    fn comes_back(&mut self, sent: &Handed, body: &PromptState) -> bool {
        let code = body.reason.as_ref().and_then(MacText::code);
        if body.state == "rejected" {
            return code == Some("attachment_gone");
        }
        if body.state != "discarded"
            || !matches!(code, Some("codex_open_in_app" | "codex_archived"))
        {
            return false;
        }
        if sent.attachments.is_empty() {
            return true;
        }
        if !self.images.room_for(&sent.attachments) {
            return false;
        }
        self.images.put_back(&sent.attachments);
        self.images_back.add(&sent.id);
        true
    }

    // Slash commands the Mac's denrei runs

    /// Command `name` goes out, taken from the composer: the id to send it by. One whose answer
    /// never came may have reached the Mac, so the same sent again a moment later has the same id.
    pub fn sending(&mut self, name: String, args: String, now: i64) -> String {
        let written = std::mem::take(&mut self.draft).trim().to_owned();
        let lost = self
            .sent
            .iter_mut()
            .rev()
            .find(|c| c.name == name && same(&c.args, &args) && c.state == SentState::Lost);
        if let Some(lost) = lost
            && now.saturating_sub(lost.at) < AGAIN
        {
            // What went back into the composer went with it: what is there from now on is new.
            (lost.state, lost.restored) = (SentState::Sent, None);
            return lost.id.clone();
        }
        let id = new_id();
        self.sent.push(SentCommand {
            id: id.clone(),
            name,
            args,
            written,
            at: now,
            state: SentState::Sent,
            restored: None,
        });
        if self.sent.len() > 8 {
            self.sent.remove(0);
        }
        id
    }

    fn mark(&mut self, id: &str, state: SentState) {
        for c in self.sent.iter_mut().filter(|c| c.id == id) {
            c.state = state;
        }
    }

    pub fn command_taken(&mut self, id: &str) {
        self.mark(id, SentState::Taken);
    }

    /// It didn't go through: its words are back in the composer.
    pub fn command_failed(&mut self, id: &str, refused: bool) {
        // What came of it was seen already: only its answer was lost.
        let Some(command) = self.sent.iter().find(|c| c.id == id).cloned() else {
            return;
        };
        self.stop_running(&command.name, Some(id));
        if refused {
            self.sent.retain(|c| c.id != id);
        } else {
            self.mark(id, SentState::Lost);
        }
        self.give_back(&command);
    }

    /// Beside what was written since, only when there is more to them than the command's name.
    fn give_back(&mut self, command: &SentCommand) {
        let now = self.draft.trim();
        if now.is_empty() {
            self.draft = command.written.clone();
        } else if !command.args.is_empty() && !has(now, &command.written) {
            self.append_to_draft(&command.written);
        } else {
            return;
        }
        for c in self.sent.iter_mut().filter(|c| c.id == command.id) {
            c.restored = Some(self.draft.clone());
        }
    }

    /// What came of a command: it is over. Words that went back, as its answer was lost, go again.
    fn command_over(&mut self, id: Option<&str>, name: &str) -> Option<SentCommand> {
        let at = self.sent.iter().position(|c| match id {
            Some(id) => c.id == id,
            None => c.name == name,
        })?;
        let command = self.sent.remove(at);
        // Only as they were put there: what was written since is the user's.
        if command.state == SentState::Lost
            && let Some(restored) = command.restored.as_ref()
            && same(restored, &self.draft)
        {
            let rest = restored.strip_suffix(&command.written);
            self.draft = rest.unwrap_or(restored).trim().to_owned();
        }
        Some(command)
    }

    /// After what is in the composer, with a space between.
    fn append_to_draft(&mut self, text: &str) {
        let now = self.draft.trim();
        self.draft = if now.is_empty() {
            text.to_owned()
        } else {
            format!("{now} {text}")
        };
    }

    /// Written for it before it was here.
    pub fn given(&mut self, text: &str, images: Vec<String>) {
        if !text.is_empty() && !same(self.draft.trim(), text) {
            self.append_to_draft(text);
        }
        self.images.take(images);
    }

    /// The copy it was asked for is there, with what the composer had: `draft` and `images`.
    pub fn copied(&mut self, draft: &str, images: Option<Uploaded>) {
        if same(&self.draft, draft) {
            self.draft.clear();
        }
        if let Some(images) = images {
            self.images.clear(images);
        }
    }

    fn stop_running(&mut self, name: &str, command: Option<&str>) {
        self.rows.remove(|id| {
            let of = id
                .strip_prefix("running-")
                .and_then(|r| r.strip_prefix(name))
                .and_then(|r| r.strip_prefix('-'));
            of.is_some_and(|id| command.is_none_or(|c| c == id))
        });
    }

    /// The line that says a command runs, until what it says comes, or it fails.
    pub fn running_notice(&mut self, name: &str, command: &str, now: i64) {
        self.note(
            format!("running-{name}-{command}"),
            say("Running %@", [format!("/{name}").into()]),
            INFO,
            now,
        );
    }

    // The timeline

    /// Something the app itself says there.
    pub fn local_notice(&mut self, text: Text, level: &str, now: i64) {
        self.note(format!("local-{}", new_id()), text, level, now);
    }

    fn note(&mut self, id: String, text: Text, level: &str, at: i64) {
        self.note_with(id, text, level, at, None);
    }

    fn note_with(&mut self, id: String, text: Text, level: &str, at: i64, next: Option<NextStep>) {
        let level = level.to_owned();
        self.rows
            .add(Row::new(id, at, Kind::Notice { text, level, next }));
    }

    /// A device's instruction, with what is known of how it went.
    fn add_instruction(&mut self, mut row: Row, command_id: Option<String>) {
        if let Some(id) = &command_id {
            row.fate.delivery = self.deliveries.of.get(id).cloned();
            row.fate.failure = self.failures.of.get(id).cloned();
        }
        row.command_id = command_id;
        self.rows.add(row);
    }

    // What the Mac says

    /// A welcome listed the session: its summary is the current state.
    pub fn welcomed(&mut self, summary: Summary, now: i64) {
        self.set_summary(summary);
        self.gone = false;
        self.catching_up = true;
        self.side.catching_up();
        if self.summary.turn() != turn::AWAITING_APPROVAL {
            self.approval = None;
        }
        self.note_turn_seen(now);
    }

    /// The replay after the welcome is over: what shows now is current.
    pub fn caught_up(&mut self) {
        self.catching_up = false;
        // Some history may be gone, and with it what became of instructions shown as queued: the
        // latest are the ones the Mac still has.
        let queued = |p: &Arc<Pending>| matches!(p.delivery, Delivery::Queued(_));
        let mut over = self
            .pending
            .iter()
            .filter(|p| queued(p))
            .count()
            .saturating_sub(self.summary.queue());
        self.pending.retain(|p| {
            if over > 0 && queued(p) {
                over -= 1;
                return false;
            }
            true
        });
    }

    pub fn gap(&mut self, reset: bool, now: i64) {
        if reset {
            // Another history: what was applied belongs to the old one.
            self.rows.clear();
            self.approval = None;
            self.last_seq = 0;
            self.last_line = None;
            self.last_prompt = None;
            self.pending.clear();
            self.side.reset();
            self.turn_gen = None;
            self.turn_since = None;
            self.turn_stopped = false;
            self.running.clear();
            self.note_turn_seen(now);
        }
        let text = if reset {
            tr("The Mac's history was reset.")
        } else {
            tr("Earlier history is no longer available.")
        };
        self.note(format!("gap-{}", new_id()), text, INFO, now);
    }

    /// The Mac no longer lists the session: nothing about it can be answered from here.
    pub fn mark_closed(&mut self) {
        self.gone = true;
        self.close();
        self.pending.clear();
    }

    fn close(&mut self) {
        self.summary.close();
        self.approval = None;
    }

    /// Applies one event; those at or below the cursor were applied already. History (the replay)
    /// adds to the timeline; only `live` events change the session's state, which the welcome
    /// gave.
    pub fn apply(&mut self, event: Event, live: bool, now: i64) {
        let Event { seq, at, body, .. } = event;
        if seq <= self.last_seq {
            return;
        }
        self.last_seq = seq;
        self.last_activity = self.last_activity.max(at);
        let id = seq.to_string();
        match body {
            Body::Updated(summary) => {
                if live {
                    self.set_summary(summary);
                    self.gone = false;
                    self.note_turn_seen(now);
                }
            }
            Body::Connected { device } => {
                let text = started(device, !self.rows.is_empty());
                self.note(id, text, INFO, at);
            }
            Body::Disconnected { device, reason } => {
                self.note(id, ended(device, &reason), INFO, at);
                self.approval = None;
            }
            Body::User {
                device,
                mac,
                command_id,
                text,
                attachments,
                command,
            } => {
                // The ChatGPT app ends some with a line break, which would show as an empty line.
                let text = text.trim_matches(['\n', '\r']).to_owned();
                let written = command.as_ref().map(|c| c.text(self.summary.agent()));
                if let Some(line) = lines(written.as_ref().unwrap_or(&text)).next() {
                    self.last_prompt = Some(line.trim().to_owned());
                }
                let kind = Kind::User {
                    text,
                    device,
                    mac,
                    attachments,
                };
                let mut row = Row::new(id, at, kind);
                row.command = command;
                self.add_instruction(row, command_id.clone());
                // Its `prompt.state` came just before it, and says how far it got.
                if let Some(command_id) = command_id {
                    self.pending.retain(|p| p.command_id != command_id);
                    self.seen(&command_id, true);
                }
            }
            Body::Assistant {
                last,
                markdown,
                files,
            } => {
                let line = markdown::last_line(&markdown);
                if let Some(line) = line.or_else(|| lines(&markdown).last().map(str::to_owned)) {
                    self.last_line = Some(line);
                }
                if live && last {
                    self.latest_reply = Some(Arc::new((id.clone(), markdown.clone())));
                }
                // Read from the transcript before Stop brought it as the reply: shown once.
                let shown = last.then(|| self.rows.said(&markdown)).flatten();
                let kind = Kind::Assistant {
                    markdown,
                    last,
                    files: (!files.is_empty()).then_some(Files { seq, files }),
                };
                match shown {
                    Some(i) => self.rows.set(i, kind),
                    None => self.rows.add(Row::new(id, at, kind)),
                }
            }
            Body::ToolStarted(tool) => self.tool_started(id, at, tool),
            Body::ToolFinished(end) => self.tool_finished(id, at, end),
            // From history, only while the welcome said one is open: the latest not resolved later
            // in the replay is that one.
            Body::ApprovalRequested(request) => {
                if live || self.summary.turn() == turn::AWAITING_APPROVAL {
                    self.approval = Some(request);
                }
            }
            Body::ApprovalResolved { n, decision } => {
                if let Some(asked) = self.approval.take_if(|a| a.n == n) {
                    // A tool denied never runs, and no tool.finished comes for it.
                    if decision == "deny" {
                        self.denied(&asked.tool);
                    }
                }
                self.note(id, decided(&decision), INFO, at);
            }
            Body::Turn { state, generation } => self.turn(&state, generation, at, live),
            Body::Prompt(body) => self.prompt_state(id, at, body),
            Body::Notice(notice) => self.notice(id, at, notice),
            Body::Output {
                command_id,
                name,
                args,
                text,
                format,
            } => {
                self.stop_running(&name, command_id.as_deref());
                self.command_over(command_id.as_deref(), &name);
                let title = args.filter(|_| name == "btw");
                let kind = Kind::Output {
                    name,
                    text,
                    title,
                    format,
                };
                self.rows.add(Row::new(id, at, kind));
            }
            Body::Side(update) => self.side.apply(update, live),
            // Host-wide: `Launches` keeps launches.
            Body::Launch(_) | Body::Unknown => {}
        }
        if self.gone {
            self.close();
        }
    }

    fn tool_started(&mut self, row: String, at: i64, tool: ToolStarted) {
        let ToolStarted {
            id,
            name,
            summary,
            input,
            diff,
            diff_detail,
            subagent,
        } = tool;
        self.running.retain(|c| id.is_none() || c.id != id);
        self.running.push(Call {
            id: id.clone(),
            name: name.clone(),
            summary: summary.clone(),
        });
        if self.running.len() > 16 {
            self.running.remove(0);
        }
        self.add_tool(
            row,
            at,
            Tool {
                id,
                name: Text::Plain(name),
                summary,
                input,
                diff,
                diff_detail,
                subagent,
                end: ToolEnd::default(),
            },
        );
    }

    fn add_tool(&mut self, row: String, at: i64, tool: Tool) {
        self.rows.add(Row::new(row, at, Kind::Tool(Box::new(tool))));
    }

    fn tool_finished(&mut self, row: String, at: i64, body: ToolFinished) {
        // That tool use, or without an id the latest one.
        let call = self
            .running
            .iter()
            .rposition(|c| body.id.is_none() || c.id == body.id);
        if let Some(call) = call {
            self.running.remove(call);
        }
        if let Some(i) = self.rows.unended_tool(body.id.as_deref()) {
            let end = ToolEnd {
                ok: (!body.lost).then_some(body.ok),
                untold: body.lost,
                denied: false,
                excerpt: body.excerpt,
                image: body.image,
            };
            self.rows.end_tool(i, end);
        } else if body.image.is_some() {
            // Its start isn't in the timeline: the image still shows.
            let tool = Tool {
                id: body.id,
                name: tr("Image"),
                summary: String::new(),
                input: None::<Raw>,
                diff: None,
                diff_detail: None,
                subagent: false,
                end: ToolEnd {
                    ok: Some(body.ok),
                    excerpt: body.excerpt,
                    image: body.image,
                    ..ToolEnd::default()
                },
            };
            self.add_tool(row, at, tool);
        }
    }

    fn denied(&mut self, tool: &str) {
        let Some(at) = self.running.iter().rposition(|c| same(&c.name, tool)) else {
            return;
        };
        let call = self.running.remove(at);
        if let Some(i) = self.rows.open_tool(call.id.as_deref(), &call.name) {
            let end = ToolEnd {
                ok: Some(false),
                denied: true,
                ..ToolEnd::default()
            };
            self.rows.end_tool(i, end);
        }
    }

    fn turn(&mut self, state: &str, generation: i64, at: i64, live: bool) {
        // The summary that follows says whether it is a subagent's.
        if live {
            self.summary.set_turn(state, generation);
        }
        if state == turn::RUNNING {
            self.turn_stopped = false;
        }
        if state == turn::IDLE {
            self.turn_gen = None;
            self.turn_since = None;
            self.calls_over();
        } else if self.turn_gen != Some(generation) {
            // A new turn: the last one's tools aren't running (its idle may be missed).
            if self.turn_gen.is_some() {
                self.calls_over();
            }
            self.turn_gen = Some(generation);
            self.turn_since = Some(at);
        }
    }

    /// The turn is over, and its tools with it. Claude Code gives each call's result within the
    /// turn, so one still without has none: the process ended, or the daemon restarted. A
    /// background subagent's goes on, until the Mac says that it was stopped (`notice`). So
    /// does a command of Codex's, which is told of once it is over.
    fn calls_over(&mut self) {
        self.running.clear();
        if self.summary.agent() == "claude" {
            self.rows.end_running_tools(false);
        }
    }

    fn prompt_state(&mut self, row: String, at: i64, mut body: PromptState) {
        let queued = body.queued.take();
        let command = body.command_id.as_str();
        let state = body.state.as_str();
        let over = matches!(state, "discarded" | "rejected");
        // `/compact`, which waited for its turn like an instruction, and never ran.
        if over && let Some(compact) = self.command_over(Some(command), "compact") {
            self.give_back(&compact);
        }
        // Not known any more, after the app was started again: a failed row has the words and says
        // how many images it had.
        let code = body.reason.as_ref().and_then(MacText::code);
        let cancelled = state == "discarded" && code == Some("cancelled");
        if cancelled {
            self.cancelled(command);
        }
        let words = self.handed.iter().find(|h| h.id == command).cloned();
        let back = words.as_ref().is_some_and(|w| self.comes_back(w, &body));
        if back && let Some(words) = words {
            // Nothing reached the agent: the words go back into the composer, once.
            self.handed.retain(|h| h.id != command);
            self.dropped.add(command);
            if !words.text.is_empty() && !same(self.draft.trim(), &words.text) {
                self.append_to_draft(&words.text);
            }
        }
        let refused = self.refused.has(command);
        let mut shown = self.is_pending(command) || self.rows.has(command);
        // Sent by another device, or before the app was started again: it shows like this device's
        // own.
        if state == "queued"
            && !refused
            && !shown
            && let Some(q) = queued
        {
            self.pending.push(Arc::new(Pending {
                command_id: command.to_owned(),
                text: q.text,
                images: q.images,
                delivery: Delivery::Queued(body.position),
                command: q.command,
                failures: 0,
                partial: q.partial,
            }));
            shown = true;
        }
        let mut kept = false;
        if let Some(delivery) = delivery(state, body.position) {
            // Claude Code: `sent` is only its input still to be written, and `delivered` follows.
            let told = if delivery == Delivery::Sent && self.summary.agent() == "claude" {
                Delivery::Sending
            } else {
                delivery.clone()
            };
            self.tell_delivery(command, told);
            if !matches!(
                delivery,
                Delivery::NotDelivered | Delivery::Sent | Delivery::Delivered
            ) {
                self.deliver(command, &delivery, None);
            } else if let Some(i) = self.pending.iter().position(|p| p.command_id == command) {
                // Handed to the agent (its own row comes next), or dropped.
                let prompt = self.pending.remove(i);
                if delivery == Delivery::NotDelivered && !back && !cancelled && !refused {
                    // Its row stays where it was sent, with why.
                    self.tell_failure(
                        command,
                        Failure {
                            reason: body.reason.as_ref().map(why),
                            count: prompt.failures + 1,
                            images: prompt.images,
                            partial: prompt.partial,
                        },
                    );
                    let kind = Kind::User {
                        text: prompt.text.clone(),
                        device: true,
                        mac: false,
                        attachments: Vec::new(),
                    };
                    let mut row = Row::new(format!("failed-{command}"), at, kind);
                    row.command = prompt.command.clone();
                    self.add_instruction(row, Some(command.to_owned()));
                    kept = true;
                }
            }
        }
        // Not delivered, its words stay in the composer unless its row has them.
        self.seen(command, !back && (kept || !over));
        // `sent` and `delivered` come right before the instruction's own row.
        let quiet = kept
            || refused
            || matches!(state, "sent" | "delivered")
            || shown && (matches!(state, "queued" | "unknown") || cancelled)
            || back && state == "discarded";
        if !quiet {
            let level = if state == "rejected" { WARN } else { INFO };
            let text = told(state, body.position, body.reason.as_ref());
            self.note(row, text, level, at);
        }
    }

    fn tell_delivery(&mut self, command: &str, delivery: Delivery) {
        if let Some(gone) = self.deliveries.keep(command, delivery.clone()) {
            self.rows.fate(&gone, |f| f.delivery = None);
        }
        self.rows
            .fate(command, |f| f.delivery = Some(delivery.clone()));
    }

    fn tell_failure(&mut self, command: &str, failure: Failure) {
        if let Some(gone) = self.failures.keep(command, failure.clone()) {
            self.rows.fate(&gone, |f| f.failure = None);
        }
        self.rows
            .fate(command, |f| f.failure = Some(failure.clone()));
    }

    fn notice(&mut self, id: String, at: i64, body: Notice) {
        let text = body.text.user();
        // The agent's process is gone, and its subagents with it.
        let gone = body.code == "background.stopped"
            || body
                .text
                .detail
                .as_ref()
                .is_some_and(|d| d.str("code") == Some("turn_interrupted"));
        if gone && self.summary.agent() == "claude" {
            self.rows.end_running_tools(true);
        }
        match body.code.as_str() {
            "turn.stopped" => self.turn_stopped = true,
            // Changed a few times in a row, they are said once: the composer shows what they are.
            "launch.settings_changed" => self.rows.unsay(&text),
            "command.failed" => match body.text.detail.as_ref().and_then(|d| d.str("name")) {
                None => self.rows.remove(|id| id.starts_with("running-")),
                Some(name) => {
                    self.stop_running(name, body.command.as_deref());
                    // What it was to do is there to send again.
                    if let Some(command) = self.command_over(body.command.as_deref(), name) {
                        self.give_back(&command);
                    }
                }
            },
            // It may be another device's: one whose answer was lost stays, to be sent again as the
            // same.
            "command.compacted" => self
                .sent
                .retain(|c| c.name != "compact" || c.state != SentState::Taken),
            _ => {}
        }
        self.note_with(id, text, &body.level, at, next_step(&body.text));
    }

    // What the app shows

    pub fn view(&mut self, may: May, online: bool) -> View {
        let commands = self.commands.offered(Case {
            agent: self.summary.agent().to_owned(),
            goes_on: !may.copy && !may.archived,
            side: self.side.offered,
            in_place: may.settings_anytime,
        });
        let composer = self.composer_shown(&may, online);
        let (agent, closed) = (self.summary.agent(), self.summary.closed());
        View {
            composer,
            typed: Typed::of(&self.draft, &commands, agent, closed),
            commands,
            commands_known: self.commands.known(),
            commands_state: self.commands.state.clone(),
            summary: self.summary.clone(),
            section: Section::of(&self.summary),
            may,
            runs: if self.summary.runs_at_mac() {
                Choice::default()
            } else {
                self.summary.running()
            },
            replying: self.summary.running().model,
            title: Some(self.title()),
            directory: self.directory(),
            activity: self.activity(),
            activity_since: self.activity_since(),
            tool_shown_last: self.tool_shown_last(),
            turn_runs: self.turn_runs(),
            turn_stopped: self.turn_stopped,
            stoppable: self.stoppable(),
            stops_at_mac: self.stops_at_mac(),
            stop_gen: self.stop_gen(),
            catching_up: self.catching_up,
            approval: self.approval.clone(),
            draft: self.draft.clone(),
            pending: self.pending.clone(),
            unanswered: self.unanswered.clone(),
            cancels: self.cancels,
            cancelling: self.cancelling.clone(),
            dropped: self.dropped.0.clone(),
            latest_reply: self.latest_reply.clone(),
            last_line: self.last_line.clone(),
            last_seq: self.last_seq,
            last_activity: self.last_activity,
            copy: self.copy.shown.clone(),
            side: self.side.exchanges(),
            side_offered: self.side.offered,
            side_unread: self.side.unread(),
            side_clearing: self.side.clearing.clone(),
            side_asked: self.side.asked,
            tasks: tasks::named(&self.summary),
        }
    }
}

macro_rules! view {
    ($(#[$doc:meta])* struct View { $($field:ident: $type:ty,)* }) => {
        $(#[$doc])*
        #[derive(Default)]
        pub(crate) struct View { $(pub $field: $type,)* }

        impl View {
            /// The fields that differ from what they were, as JSON.
            pub fn since(&self, was: &View) -> serde_json::Result<BTreeMap<&'static str, Value>> {
                let mut out = BTreeMap::new();
                $(if self.$field != was.$field {
                    out.insert(stringify!($field), serde_json::to_value(&self.$field)?);
                })*
                Ok(out)
            }
        }
    };
}

view! {
    /// What is shown of a session beside its rows. The app gets each field as it changes.
    struct View {
        summary: Summary,
        section: Section,
        may: May,
        runs: Choice,
        replying: Option<String>,
        title: Option<Title>,
        directory: String,
        activity: Option<Activity>,
        activity_since: Option<i64>,
        tool_shown_last: bool,
        turn_runs: bool,
        turn_stopped: bool,
        stoppable: bool,
        stops_at_mac: bool,
        stop_gen: Option<i64>,
        catching_up: bool,
        approval: Option<Arc<Approval>>,
        draft: String,
        pending: Vec<Arc<Pending>>,
        unanswered: Vec<Arc<Attempt>>,
        cancels: bool,
        cancelling: Vec<String>,
        dropped: Arc<Vec<String>>,
        latest_reply: Option<Arc<(String, String)>>,
        last_line: Option<String>,
        last_seq: i64,
        last_activity: i64,
        copy: CopyShown,
        side: Vec<Arc<crate::side::Exchange>>,
        side_offered: bool,
        side_unread: bool,
        side_clearing: Option<String>,
        side_asked: u32,
        commands: Arc<Vec<Offered>>,
        commands_known: bool,
        commands_state: commands::State,
        typed: Option<Typed>,
        composer: ComposerShown,
        tasks: Vec<Task>,
    }
}

fn count(n: usize) -> i32 {
    n.try_into().unwrap_or(i32::MAX)
}

/// The lines of `text` that say something.
fn lines(text: &str) -> impl DoubleEndedIterator<Item = &str> {
    text.split(LINE_ENDS).filter(|l| !l.trim().is_empty())
}

pub(crate) fn file_name(path: &str) -> &str {
    match path.trim_end_matches('/').rsplit('/').next() {
        None | Some("") => "/",
        Some(name) => name,
    }
}

/// The directory `cwd` stands for. Claude Code makes a worktree in the repository, under a made-up
/// name: the same place in the repository then. Codex's is named after the repository already.
pub(crate) fn home(cwd: &str) -> String {
    match cwd.split_once(CLAUDE_WORKTREES) {
        None => cwd.to_owned(),
        Some((repository, worktree)) => {
            let below = worktree.find('/').map_or("", |i| &worktree[i..]);
            format!("{repository}{below}")
        }
    }
}

/// What a call is about: the Mac's summary, without the tool's name it starts with.
pub(crate) fn about<'a>(name: &str, summary: &'a str) -> &'a str {
    let Some(rest) = summary
        .strip_prefix(name)
        .or_else(|| after_accented(name, summary))
    else {
        return summary;
    };
    if rest.is_empty() {
        return rest;
    }
    rest.strip_prefix(": ")
        .or_else(|| rest.strip_prefix(' '))
        .unwrap_or(summary)
}

/// What of `summary` comes after `name`, which has its accents written the other way there.
fn after_accented<'a>(name: &str, summary: &'a str) -> Option<&'a str> {
    if summary.is_ascii() {
        return None;
    }
    let ends = summary.match_indices([' ', ':']).map(|(i, _)| i);
    // No text is more than three times as long written the other way.
    ends.chain([summary.len()])
        .take_while(|&i| i <= 3 * name.len())
        .find(|&i| same(&summary[..i], name))
        .map(|i| &summary[i..])
}

/// `path` relative to `cwd`, when it is cleanly under it.
fn relative<'a>(path: &'a str, cwd: &str) -> Option<&'a str> {
    let base = cwd.trim_end_matches('/');
    if !base.starts_with('/') {
        return None;
    }
    let mut rest = path;
    for part in base.split('/') {
        let (its, below) = rest.split_once('/')?;
        if !same(its, part) {
            return None;
        }
        rest = below;
    }
    let clean = rest.split('/').all(|part| !matches!(part, "" | "." | ".."));
    clean.then_some(rest)
}

fn delivery(state: &str, position: Option<i32>) -> Option<Delivery> {
    Some(match state {
        "queued" => Delivery::Queued(position),
        "sent" => Delivery::Sent,
        "delivered" => Delivery::Delivered,
        "discarded" | "rejected" => Delivery::NotDelivered,
        "unknown" => Delivery::Unconfirmed,
        _ => return None,
    })
}

fn started(device: bool, again: bool) -> Text {
    match (device, again) {
        (true, false) => tr("Session started from a device"),
        (true, true) => tr("Session resumed from a device"),
        (false, false) => tr("Session started at the Mac"),
        (false, true) => tr("Session resumed at the Mac"),
    }
}

/// A reason that says no more than that the session ended, and where.
fn plain_end(code: Option<&str>) -> bool {
    matches!(
        code,
        Some(
            "ended_at_mac"
                | "session_ended"
                | "turned_off_at_pc"
                | "turned_off_from_device"
                | "turned_off_daemon_off"
        )
    )
}

fn ended(device: bool, reason: &MacText) -> Text {
    let code = reason.code();
    if code == Some("ended_from")
        && let Some(name) = reason.detail.as_ref().and_then(|d| d.str("device"))
    {
        return say("Session ended from %@", [name.into()]);
    }
    if !plain_end(code) && !reason.english.is_empty() {
        return say("Session ended: %@", [reason.user().into()]);
    }
    if device {
        tr("Session ended from a device")
    } else {
        tr("Session ended at the Mac")
    }
}

/// Why an instruction wasn't delivered. One discarded as remote control went off was as the session
/// ended.
fn why(reason: &MacText) -> Text {
    if reason.code() != Some("rc_turned_off") {
        return reason.user();
    }
    reason
        .detail
        .as_ref()
        .and_then(|d| d.obj("reason"))
        .filter(|inner| !plain_end(inner.str("code")))
        .and_then(known)
        .unwrap_or_else(|| tr("the session ended"))
}

fn decided(decision: &str) -> Text {
    match decision {
        "allow" => tr("Allowed"),
        "allow_session" => tr("Allowed for this session"),
        "deny" => tr("Denied"),
        "expired" => tr("The approval expired"),
        "pc" => tr("Answered at the Mac"),
        "handed_back" => tr("Handed back to the Mac"),
        _ => Text::Plain(decision.to_owned()),
    }
}

/// What a line of the timeline says of an instruction that has no row of its own.
fn told(state: &str, position: Option<i32>, reason: Option<&MacText>) -> Text {
    match (state, reason) {
        ("queued", _) => match position {
            Some(n) => say("Queued (position %lld)", [n.into()]),
            None => tr("Queued"),
        },
        ("discarded", Some(reason)) => say("Discarded: %@", [why(reason).into()]),
        ("discarded", None) => tr("Discarded"),
        ("rejected", Some(reason)) if reason.code() == Some("attachment_gone") => {
            tr("Not sent: an image was no longer kept on the Mac, so nothing reached the agent.")
        }
        ("rejected", Some(reason)) => say("Not sent: %@", [why(reason).into()]),
        ("rejected", None) => tr("Not sent"),
        _ => tr("May not have arrived"),
    }
}

/// What can be done about a session that was stopped.
fn next_step(text: &MacText) -> Option<NextStep> {
    let stopped = tr("The session was stopped. It can be continued at the Mac.");
    let (title, next) = match text.code()? {
        "claude_not_resumed" => (
            tr("Claude Code couldn't be resumed"),
            tr("The next instruction tries again. It can also be continued at the Mac."),
        ),
        "claude_resume_stopped" => (tr("Claude Code couldn't be resumed"), stopped),
        "claude_settings_stopped" => (
            tr("Claude Code couldn't restart with the new settings"),
            stopped,
        ),
        _ => return None,
    };
    let hint = text.detail.as_ref()?.some("hint").map(str::to_owned);
    Some(NextStep { title, next, hint })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::Host;

    /// The same text: as it is typed, and as the Finder writes it.
    const TYPED: &str = "caf\u{e9} ガイド";
    const APART: &str = "cafe\u{301} カ\u{3099}イト\u{3099}";

    /// Session `a` of a Mac that is connected.
    struct App {
        host: Host,
        draft: Option<String>,
        /// How many rows its timeline has.
        rows: usize,
        /// What the last change of its timeline put there.
        entries: Value,
    }

    impl App {
        fn new() -> Self {
            let mut app = Self {
                host: Host::default(),
                draft: None,
                rows: 0,
                entries: Value::Null,
            };
            app.said(json!({"t": "welcome", "host": {}, "sessions": [{
                "id": "a", "agent": "claude", "cwd": "/src/shop", "surface": "launched", "rc": true, "status": "active", "turn": "idle",
            }]}));
            app.said(json!({"t": "caught_up"}));
            app
        }

        fn call(&mut self, mut call: Value) -> Value {
            call["now"] = 1.into();
            let answer = self.host.call(&call.to_string()).unwrap();
            let mut answer: Value = serde_json::from_slice(&answer).unwrap();
            for change in answer["changes"].as_array().unwrap() {
                if let Some(draft) = change["set"].get("draft") {
                    self.draft = draft.as_str().map(str::to_owned);
                }
                for row in change["rows"].as_array().into_iter().flatten() {
                    self.rows += usize::from(row.get("add").is_some());
                    self.rows -= usize::from(row.get("remove").is_some());
                }
                if let Some(entries) = change.pointer("/layout/0/then") {
                    self.entries = entries.clone();
                }
            }
            answer["answer"].take()
        }

        fn said(&mut self, message: Value) {
            self.call(json!({"message": message}));
        }

        fn does(&mut self, what: Value) -> Value {
            self.call(json!({"s": "a", "do": what}))
        }

        fn write(&mut self, text: &str) {
            self.does(json!({"write": {"text": text}}));
            self.draft = Some(text.to_owned());
        }

        fn command(&mut self) -> Value {
            self.does(json!({"sending": {"name": "context", "args": TYPED}}))
        }

        fn over(&mut self, command: &Value) {
            self.said(json!({
                "t": "event", "s": "a", "seq": 1, "at": 1, "kind": "command.output", "name": "context", "text": "out", "command_id": command,
            }));
        }
    }

    #[test]
    fn what_is_written_after_a_command_went_again_stays() {
        let mut app = App::new();
        let words = format!("/context {TYPED}");
        app.write(&words);
        let id = app.command();
        let lost = json!({"command_failed": {"id": id, "refused": false}});
        app.does(lost.clone());
        assert_eq!(app.draft.as_deref(), Some(&*words), "it is back");
        assert_eq!(app.command(), id);
        // Typed anew before the answer is given up.
        app.write(&words);
        app.does(lost);
        app.over(&id);
        assert_eq!(app.draft.as_deref(), Some(&*words));
    }

    #[test]
    fn words_that_went_back_go_once_it_ran_whichever_way_they_are_written() {
        let mut app = App::new();
        app.write(&format!("/context {TYPED}"));
        let id = app.command();
        app.does(json!({"command_failed": {"id": id, "refused": false}}));
        app.write(&format!("/context {APART}"));
        app.over(&id);
        assert_eq!(app.draft.as_deref().unwrap_or_default(), "");
    }

    #[test]
    fn words_the_mac_has_leave_the_composer_whichever_way_they_are_written() {
        let mut app = App::new();
        app.write(TYPED);
        let sent = app.does(json!({"attempt": {"text": TYPED, "attachments": []}}));
        app.does(json!({"handed_over": {"id": sent["command_id"], "text": TYPED, "attachments": [], "draft": TYPED}}));
        app.does(json!({"unanswered": {"id": sent["command_id"], "draft": TYPED}}));
        app.write(APART);
        app.said(json!({
            "t": "event", "s": "a", "seq": 1, "at": 1, "kind": "prompt.state", "command_id": sent["command_id"], "state": "delivered",
        }));
        assert_eq!(app.draft.as_deref().unwrap_or_default(), "");
    }

    #[test]
    fn a_reply_read_before_it_was_said_is_shown_once_whichever_way_it_is_written() {
        let mut app = App::new();
        let mut says = |seq: i64, last: bool, text: &str| {
            app.said(json!({
                "t": "event", "s": "a", "seq": seq, "at": seq, "kind": "message.assistant", "final": last, "markdown": text,
            }));
            app.rows
        };
        assert_eq!(says(1, false, APART), 1);
        assert_eq!(says(2, true, TYPED), 1);
        assert_eq!(says(3, true, "cafe"), 2);
    }

    #[test]
    fn a_notice_said_again_is_one_whichever_way_it_is_written() {
        let mut app = App::new();
        let mut says = |seq: i64, code: &str, text: &str| {
            app.said(json!({
                "t": "event", "s": "a", "seq": seq, "at": seq, "kind": "notice", "code": code, "level": "info", "text": text,
            }));
            (app.rows, app.entries.clone())
        };
        assert_eq!(says(1, "said", TYPED), (1, json!([{"notice": 1}])));
        assert_eq!(says(2, "said", APART), (2, json!([{"notice": 2}])));
        // This one takes the place of the last.
        assert_eq!(says(3, "launch.settings_changed", TYPED).0, 2);
    }

    #[test]
    fn what_a_call_is_about_is_without_the_tools_name() {
        for (summary, says) in [
            (TYPED.to_owned(), ""),
            (APART.to_owned(), ""),
            (format!("{TYPED}: a b.md"), "a b.md"),
            (format!("{APART}: a b.md"), "a b.md"),
            (format!("{APART} a: b.md"), "a: b.md"),
            (format!("{APART}s a"), &*format!("{APART}s a")),
        ] {
            assert_eq!(about(TYPED, &summary), says, "{summary}");
        }
        assert_eq!(about("Read", "Reader a"), "Reader a");
        assert_eq!(
            about("K", "\u{212a}: a"),
            "a",
            "a letter with a sign of its own"
        );
    }

    #[test]
    fn a_path_is_shown_from_the_directory_it_is_under() {
        // As the Finder names a folder, and as an agent may write it.
        let (finders, written) = (
            "/Users/me/カ\u{3099}イト\u{3099}",
            "/Users/me/ガイド/a/b.md",
        );
        assert_eq!(relative(written, finders), Some("a/b.md"));
        assert_eq!(relative("/src/shop/a.md", "/src/shop/"), Some("a.md"));
        for path in [
            "/src/shop",
            "/src/shop/",
            "/src/shops/a",
            "/src/shop/../a",
            "src/shop/a",
        ] {
            assert_eq!(relative(path, "/src/shop"), None, "{path}");
        }
        assert_eq!(relative("/a", "/"), None);
        assert_eq!(relative("/a", ""), None);
    }
}
