//! What the apps tell the user: the key of a text in the apps' string catalogs, which is its
//! English, with what fills its holes. The app translates it.

use std::borrow::Cow;
use std::fmt;

use icu_normalizer::properties::CanonicalCombiningClassMapBorrowed;
use icu_normalizer::{ComposingNormalizerBorrowed, DecomposingNormalizerBorrowed};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use serde_json::Value;

use crate::json::{Object, Read};

/// What ends a line.
pub(crate) const LINE_ENDS: [char; 7] = [
    '\n', '\u{b}', '\u{c}', '\r', '\u{85}', '\u{2028}', '\u{2029}',
];

// Texts that are written, shown or name a file are compared by these. Ids, codes and what else the
// protocol has as a word of its own are compared as they are.

/// `text` with each accent a part of its letter, where there is such a letter. The names of files made
/// in the Finder have them as characters of their own, which look the same. Nothing is copied of a
/// text that is like this already, as nearly all are.
pub(crate) fn composed(text: &str) -> Cow<'_, str> {
    if text.is_ascii() {
        return Cow::Borrowed(text);
    }
    ComposingNormalizerBorrowed::new_nfc().normalize(text)
}

/// The same text, whichever way its accents are written.
pub(crate) fn same(one: &str, other: &str) -> bool {
    one == other || !(one.is_ascii() && other.is_ascii()) && composed(one) == composed(other)
}

/// `text` has `part` in it, and not only the letter of one with an accent.
pub(crate) fn has(text: &str, part: &str) -> bool {
    composed(text).contains(&*composed(part))
}

/// `text` as a search reads it: upper and lower case are the same, and so are a letter with an
/// accent and without, and a character in full and in half width. The marks of kana are part of
/// their letter (`カ` isn't `ガ`).
fn plain(text: &str) -> String {
    let lower = text.to_lowercase();
    if lower.is_ascii() {
        return lower;
    }
    let classes = CanonicalCombiningClassMapBorrowed::new();
    let letters: String = DecomposingNormalizerBorrowed::new_nfkd()
        .normalize_iter(lower.chars())
        // 8 is the class of the marks of kana, 9 of those that take a consonant's vowel, as in
        // Hindi. Variation selectors have none.
        .filter(|&c| {
            matches!(classes.get_u8(c), 0 | 8 | 9)
                && !matches!(c, '\u{fe00}'..='\u{fe0f}' | '\u{e0100}'..='\u{e01ef}')
        })
        .collect();
    // Some have capitals only in the forms taken apart (`Ⓐ` has none left, `㎒` does).
    let letters = letters.to_lowercase().replace('ß', "ss").replace('ς', "σ");
    composed(&letters).into_owned()
}

/// A search among titles.
#[derive(Deserialize)]
pub(crate) struct Search {
    query: String,
    titles: Vec<String>,
}

impl Search {
    /// Whether each title has every word of the query, in any order. All do, for one without words.
    pub fn found(&self) -> Vec<bool> {
        let words: Vec<String> = self.query.split_whitespace().map(plain).collect();
        let found = |title: &String| {
            let title = plain(title);
            // Nothing is left of an accent alone: no title has it.
            words
                .iter()
                .all(|word| !word.is_empty() && title.contains(word))
        };
        self.titles.iter().map(found).collect()
    }
}

/// A text to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Text {
    /// Shown as it is: an agent's words, a tool's, or those of a Mac with a code this version
    /// doesn't know.
    Plain(String),
    /// A text of the apps' own. `%@` in its key stands for a text, `%lld` for a number.
    Known(Cow<'static, str>, Vec<Hole>),
    /// Several, with a dot between each two.
    Joined(Vec<Text>),
    /// A text, and below it in brackets what says more.
    Noted(Box<Text>, Box<Text>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hole {
    Text(Text),
    Number(i64),
}

impl Text {
    /// Reads the same, whichever way the accents in it are written.
    pub(crate) fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Plain(one), Self::Plain(other)) => same(one, other),
            (Self::Known(one, its), Self::Known(other, others)) => {
                one == other
                    && its.len() == others.len()
                    && its.iter().zip(others).all(|holes| match holes {
                        (Hole::Text(one), Hole::Text(other)) => one.same(other),
                        (one, other) => one == other,
                    })
            }
            (Self::Joined(its), Self::Joined(others)) => {
                its.len() == others.len() && its.iter().zip(others).all(|(a, b)| a.same(b))
            }
            (Self::Noted(one, note), Self::Noted(other, others)) => {
                one.same(other) && note.same(others)
            }
            _ => false,
        }
    }
}

/// A text of the apps' own, without holes.
pub(crate) fn tr(key: &'static str) -> Text {
    Text::Known(key.into(), Vec::new())
}

/// ...and with them filled.
pub(crate) fn say<const N: usize>(key: &'static str, holes: [Hole; N]) -> Text {
    Text::Known(key.into(), holes.into())
}

impl From<&str> for Text {
    fn from(s: &str) -> Self {
        Text::Plain(s.to_owned())
    }
}

impl From<&str> for Hole {
    fn from(s: &str) -> Self {
        Hole::Text(Text::Plain(s.to_owned()))
    }
}

impl From<String> for Hole {
    fn from(s: String) -> Self {
        Hole::Text(Text::Plain(s))
    }
}

impl From<Text> for Hole {
    fn from(t: Text) -> Self {
        Hole::Text(t)
    }
}

impl From<i32> for Hole {
    fn from(n: i32) -> Self {
        Hole::Number(n.into())
    }
}

/// A plain text as itself, one of the apps' own as `{"key", "with"}`, several as an array, and one
/// with more to it as `{"text", "more"}`.
impl Serialize for Text {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Text::Plain(text) => s.serialize_str(text),
            Text::Joined(texts) => texts.serialize(s),
            Text::Known(key, holes) => {
                let mut map = s.serialize_map(None)?;
                map.serialize_entry("key", key)?;
                if !holes.is_empty() {
                    map.serialize_entry("with", holes)?;
                }
                map.end()
            }
            Text::Noted(text, more) => {
                let mut map = s.serialize_map(None)?;
                map.serialize_entry("text", text)?;
                map.serialize_entry("more", more)?;
                map.end()
            }
        }
    }
}

/// A text the app got here before, or one of its own, in the same form.
impl<'de> Deserialize<'de> for Text {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(d)?;
        read(&value).ok_or_else(|| de::Error::custom("not a text"))
    }
}

fn read(value: &Value) -> Option<Text> {
    let o = match value {
        Value::String(text) => return Some(Text::Plain(text.clone())),
        Value::Array(texts) => {
            return texts
                .iter()
                .map(read)
                .collect::<Option<_>>()
                .map(Text::Joined);
        }
        _ => value.as_object()?,
    };
    if let Some(key) = o.string("key") {
        let hole = |v: &Value| match v.as_i64() {
            Some(n) => Some(Hole::Number(n)),
            None => read(v).map(Hole::Text),
        };
        let holes = o.list("with").iter().map(hole).collect::<Option<_>>()?;
        return Some(Text::Known(key.into(), holes));
    }
    let (text, more) = (read(o.get("text")?)?, read(o.get("more")?)?);
    Some(Text::Noted(Box::new(text), Box::new(more)))
}

impl Serialize for Hole {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Hole::Text(text) => text.serialize(s),
            Hole::Number(n) => s.serialize_i64(*n),
        }
    }
}

/// In English.
impl fmt::Display for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (key, holes) = match self {
            Text::Plain(text) => return f.write_str(text),
            Text::Joined(texts) => {
                for (i, text) in texts.iter().enumerate() {
                    f.write_str(if i == 0 { "" } else { " · " })?;
                    text.fmt(f)?;
                }
                return Ok(());
            }
            Text::Noted(text, more) => return write!(f, "{text}\n({more})"),
            Text::Known(key, holes) => (key, holes),
        };
        let mut holes = holes.iter();
        let mut rest = &**key;
        while let Some(at) = rest.find('%') {
            f.write_str(&rest[..at])?;
            rest = &rest[at..];
            rest = rest
                .strip_prefix("%lld")
                .or_else(|| rest.strip_prefix("%@"))
                .unwrap_or_default();
            match holes.next() {
                Some(Hole::Text(text)) => text.fmt(f)?,
                Some(Hole::Number(n)) => n.fmt(f)?,
                None => {}
            }
        }
        f.write_str(rest)
    }
}

/// What denrei on the Mac writes for the user: its English, and what that says by code, with its
/// values (docs/spec/05-protocol.md#text-codes). A code this version knows is shown in the app's
/// language; any other text as it came, like what an agent or a tool wrote.
#[derive(Debug, Clone, Default)]
pub(crate) struct MacText {
    pub english: String,
    pub detail: Option<Object>,
}

impl MacText {
    /// The text in the field `key`, with what the message's `detail` says of it.
    pub fn of(o: &Object, key: &str) -> Option<Self> {
        o.str(key)?;
        Some(Self::or_detail(o, key))
    }

    /// ...or only what `detail` says, when the field is missing.
    pub fn or_detail(o: &Object, key: &str) -> Self {
        Self {
            english: o.text(key),
            detail: o.obj("detail").cloned(),
        }
    }

    pub fn code(&self) -> Option<&str> {
        self.detail.as_ref()?.str("code")
    }

    pub fn known(&self) -> Option<Text> {
        known(self.detail.as_ref()?)
    }

    pub fn user(&self) -> Text {
        self.known()
            .unwrap_or_else(|| Text::Plain(self.english.clone()))
    }
}

/// A reason inside: a text of its own, or a code.
fn reason(d: &Object) -> Option<Text> {
    match d.str("reason") {
        Some(text) => Some(Text::Plain(text.to_owned())),
        None => known(d.obj("reason")?),
    }
}

/// What a code says. None for one this version doesn't know, or without the values it takes.
pub(crate) fn known(d: &Object) -> Option<Text> {
    let code = d.str("code")?;
    if let Some(key) = fixed(code) {
        return Some(tr(key));
    }
    Some(match code {
        "queued_behind" => say(
            "queued; will be delivered when the current turn ends (%lld in queue)",
            [d.int("position")?.into()],
        ),
        "queue_full" => say(
            "%lld instructions are already waiting",
            [d.int("waiting")?.into()],
        ),
        "queue_full_waking" => say(
            "%lld instructions are already waiting; resuming the Codex session to deliver them",
            [d.int("waiting")?.into()],
        ),
        "background_done" => say("A background task finished: %@", [d.str("what")?.into()]),
        "background_stopped_for_mac" => say(
            "The conversation was opened at the Mac, which stopped what ran in the background here: %@",
            [d.str("what")?.into()],
        ),
        "background_stopped_by_restart" => say(
            "Denrei on the Mac restarted, which stopped what ran in the background: %@",
            [d.str("what")?.into()],
        ),
        "launches_full" => say(
            "Denrei keeps %lld sessions at most; end one first",
            [d.int("running")?.into()],
        ),
        "command_not_found" => say(
            "the %@ command wasn't found",
            [d.str("agent")
                .filter(|a| matches!(*a, "claude" | "codex"))?
                .into()],
        ),
        "session_unsafe" => say("the session %@", [unsafe_mode(d.str("mode")?)?.into()]),
        "ended_from" => say("ended from %@", [d.str("device")?.into()]),
        "launch_ended_from" => say("the launch was ended from %@", [d.str("device")?.into()]),
        "rc_turned_off" => say("rc was turned off (%@)", [reason(d)?.into()]),
        "claude_stop_failed" => say("claude stop: %@", [reason(d)?.into()]),
        "app_server_failed" => say(
            "Codex's local app-server didn't start: %@",
            [reason(d)?.into()],
        ),
        "name_taken" => say(
            "a device named \"%@\" is already paired",
            [d.str("name")?.into()],
        ),
        "unsafe_mode_off" => say(
            "The session %@, so rc was turned off.",
            [unsafe_mode(d.str("mode")?)?.into()],
        ),
        "launch_stopped" => say(
            "Denrei stopped %@ this launch started.",
            [started(d.str("agent")?)?.into()],
        ),
        "launch_stop_failed" => say(
            "Denrei couldn't stop %@ this launch started (%@). End tries again; it can also be ended at the Mac.",
            [started(d.str("agent")?)?.into(), reason(d)?.into()],
        ),
        "claude_settings_kept" => say(
            "Claude Code couldn't restart with the new settings (%@). It keeps running with its previous settings.",
            [reason(d)?.into()],
        ),
        "let_go" => tr("Denrei let go of the conversation; you can continue it at the Mac"),
        "released" => say(
            "Denrei let go of the conversation; continue it at the Mac with %@",
            [d.str("hint")?.into()],
        ),
        "claude_too_old" => say(
            "Claude Code %@ is older than %@, the oldest Denrei runs; update Claude Code",
            [d.str("version")?.into(), d.str("minimum")?.into()],
        ),
        "dir_changed" => say(
            "the conversation's directory isn't the one it ran in any more (%@); resume it from a new session",
            [d.str("path")?.into()],
        ),
        "leftover_running" => say(
            "a Claude Code process Denrei ran before it restarted may still run this conversation (pid %@), and Denrei couldn't end it; end it at the Mac, then send again",
            [d.str("pid")?.into()],
        ),
        "records_unreadable" => tr(
            "Claude Code's session records couldn't be read, so it isn't known whether the conversation is open at the Mac",
        ),
        "claude_settings_refused" => say(
            "Claude Code didn't take the new settings (%@). It keeps running with its previous settings.",
            [reason(d)?.into()],
        ),
        "interrupt_failed" => say(
            "Claude Code didn't stop the turn (%@); it goes on",
            [reason(d)?.into()],
        ),
        "claude_not_started" => say(
            "Claude Code didn't start (%@); send the instruction again to try once more",
            [reason(d)?.into()],
        ),
        "claude_exited" => say(
            "Claude Code ended (%@). The next instruction starts it again.",
            [reason(d)?.into()],
        ),
        "claude_settings_stopped" => say(
            "Claude Code couldn't restart with the new settings (%@). The session was stopped and rc is off; continue it at the Mac with %@.",
            [reason(d)?.into(), d.str("hint")?.into()],
        ),
        "codex_too_old" => say(
            "Codex %@ is older than %@, the oldest Denrei runs; update Codex",
            [d.str("version")?.into(), d.str("minimum")?.into()],
        ),
        "codex_not_started" => say(
            "Denrei couldn't open the Codex thread (%@); send the instruction again to try once more",
            [reason(d)?.into()],
        ),
        "codex_exited" => say(
            "Denrei lost the Codex thread (%@). The next instruction opens it again.",
            [reason(d)?.into()],
        ),
        "codex_turn_refused" => say("Codex didn't start the turn (%@)", [reason(d)?.into()]),
        "codex_interrupt_failed" => say(
            "Codex didn't stop the turn (%@); it goes on",
            [reason(d)?.into()],
        ),
        "codex_unsure_work" => say(
            "Still running, and maybe started at the Mac, so Denrei left it: %@. End again to end it too.",
            [d.str("what")?.into()],
        ),
        "codex_work_left" => say(
            "Codex stopped the turn, but Denrei couldn't end the command it was waiting for (%@). Background Tasks shows what still runs.",
            [reason(d)?.into()],
        ),
        "codex_unshown_request" => say(
            "Codex asked for something Denrei can't show (%@); answer it at the Mac",
            [d.str("method")?.into()],
        ),
        "codex_unshown_declined" => say(
            "Codex asked for something Denrei can't show in full (%@), so Denrei declined it",
            [d.str("method")?.into()],
        ),
        "codex_left_to_mac" => say(
            "Codex asked for something (%@) in a turn that may be the Mac's, so Denrei left it to the Mac; answer it there",
            [d.str("method")?.into()],
        ),
        "codex_settings_kept" => say(
            "Codex couldn't switch to the new settings (%@). It runs with the settings it had.",
            [reason(d)?.into()],
        ),
        "claude_not_resumed" => say(
            "Denrei didn't resume Claude Code (%@). The next instruction tries again; it can also be continued at the Mac with %@.",
            [reason(d)?.into(), d.str("hint")?.into()],
        ),
        "claude_resume_stopped" => say(
            "Claude Code couldn't be resumed (%@). The session was stopped and rc is off; continue it at the Mac with %@.",
            [reason(d)?.into(), d.str("hint")?.into()],
        ),
        "wake_failed" => say(
            "Codex didn't resume this session (%@). Queued instructions stay queued; the next one tries again.",
            [reason(d)?.into()],
        ),
        "compacted" => say(
            "Compacted the conversation: %@ → %@ tokens.",
            [
                tokens(d.int("before")?).into(),
                tokens(d.int("after")?).into(),
            ],
        ),
        "turns_left_out" => say(
            "Earlier turns at the Mac aren't shown here (%lld left out).",
            [d.int("count")?.into()],
        ),
        "copied" => say(
            "This is a copy of “%@”. The original stays as it is.",
            [d.str("title")?.into()],
        ),
        "continued_in_copy" => say("it goes on in “%@”", [d.str("title")?.into()]),
        "command_failed" => say(
            "/%@ failed (%@).",
            [d.str("name")?.into(), reason(d)?.into()],
        ),
        "diff_too_large" => say(
            "%@: +%lld -%lld (diff too large to show)",
            [
                d.str("path")?.into(),
                d.int("added")?.into(),
                d.int("removed")?.into(),
            ],
        ),
        "diff_unread" => say(
            "%@: changes a file (diff too large to show)",
            [d.str("path")?.into()],
        ),
        "diff_unavailable" => say("%@: (diff not available)", [d.str("path")?.into()]),
        "approval_at_pc" => say(
            "Approval needed at the Mac (%@): %@",
            [unshown(d.str("why")?)?.into(), d.str("summary")?.into()],
        ),
        "approval_unshown" => say(
            "Denied a request devices can't show (%@): %@",
            [unshown(d.str("why")?)?.into(), d.str("summary")?.into()],
        ),
        "approval_unshown_at_mac" => say(
            "A request devices can't show waits at the Mac (%@): %@",
            [unshown(d.str("why")?)?.into(), d.str("summary")?.into()],
        ),
        _ => return None,
    })
}

fn tokens(n: i32) -> String {
    if n < 1000 {
        n.to_string()
    } else {
        format!("{:.1}k", f64::from(n) / 1000.0)
    }
}

fn started(agent: &str) -> Option<Text> {
    match agent {
        "claude" => Some(tr("the Claude session")),
        "codex" => Some(tr("the Codex turn")),
        _ => None,
    }
}

/// Why a session isn't safe to control from a device: what follows "The session".
fn unsafe_mode(mode: &str) -> Option<Text> {
    Some(match mode {
        "switched_to_bypass" => tr("switched to bypassPermissions"),
        "switched_to_never_ask" => tr("switched to never asking for approval"),
        "unverifiable" => tr("can no longer be verified to run in a sandbox"),
        "danger_full_access" => tr("runs without a sandbox (danger-full-access)"),
        "profile_disabled" => tr("runs with its permission profile disabled"),
        "unrestricted_files" => tr("has unrestricted file-system access"),
        "writes_anywhere" => tr("can write anywhere on the disk"),
        "unclassified_rule" => tr("has a writable file-system rule Denrei can't classify"),
        _ => return None,
    })
}

/// Why devices can't show a request.
fn unshown(why: &str) -> Option<Text> {
    match why {
        "too_many_waiting" => Some(tr("too many requests waiting on devices")),
        "too_large" => Some(tr("too large to show on a device")),
        _ => None,
    }
}

macro_rules! fixed {
    ($($code:ident = $english:literal;)*) => {
        /// The codes that take no values, with their English, which is the key of their text.
        fn fixed(code: &str) -> Option<&'static str> {
            Some(match code {
                $(stringify!($code) => $english,)*
                _ => return None,
            })
        }
    };
}

fixed! {
    // The app's own, where it says why in the Mac's place.
    app_ended_while_away = "It ended while this device wasn't connected.";
    app_not_running = "It isn't running on the Mac any more.";
    nothing_running = "nothing is running";
    already_stopping = "already stopping";
    stop_after_approval = "an approval is waiting at the PC; the turn stops after it is answered";
    stopping = "stopping";
    rc_off = "rc off";
    allowed_once = "no session-wide rule is available for this request; allowed once";
    cancelled = "cancelled";
    ended = "ended";
    already_ended = "already ended";
    starting = "starting";
    discarded = "discarded";
    delivering = "delivering";
    queued_waking = "queued; resuming the Codex session to deliver it";
    queued_starting = "queued; starting Claude Code to deliver it";
    queued_opening = "queued; opening the Codex thread to deliver it";
    busy_releasing = "Denrei lets go of this conversation when its turn ends; send it again once the conversation is free";
    open_at_mac = "the conversation is open at the Mac; close it there, then send again";
    conversation_cleared = "the conversation was cleared, and goes on as a new session";
    ran_in_background = "it ran as a background session, which Denrei doesn't drive; resume the conversation to go on";
    ran_with_exec = "it ran with codex exec, which Denrei doesn't drive; resume the conversation to go on";
    started_at_mac = "it was started at the Mac, where Denrei doesn't drive it; close it there if it is still open, then resume the conversation to go on";
    ended_at_mac = "ended at the Mac with denrei end";
    codex_open_in_app = "the conversation is open in another app at the Mac; quit that app there, or continue in a copy";
    codex_archived = "the conversation is archived in Codex; unarchive it at the Mac first";
    codex_not_unarchived = "Codex couldn't unarchive the conversation; try it at the Mac";
    copy_nothing_yet = "the conversation is still in its first turn, so there is nothing to copy yet; try again once that is done";
    copied_before_turn = "A turn is still running in the original. This copy goes on from before it.";
    codex_no_answer = "Codex didn't answer";
    codex_connection_lost = "the connection to Codex's app-server was lost";
    codex_still_runs = "Codex still runs what the session started";
    session_ending = "Denrei is ending this session";
    codex_unsure_turn = "A turn runs in this conversation that may have been started at the Mac, so Denrei left it. End again to end it too.";
    task_unknown = "the Mac doesn't know this task any more";
    task_over = "it had already ended";
    task_runs_on = "it hasn't stopped yet; try again in a moment";
    task_of_mac = "it was started at the Mac, or may have been";
    task_unread = "its output can't be read now";
    schedule_gone = "it isn't scheduled any more";
    not_queued = "this instruction isn't waiting any more";
    schedule_cancelling = "cancelling it";
    schedule_not_cancelled = "Claude Code didn't cancel what it scheduled";
    schedule_after_turn = "it is cancelled when this turn ends";
    codex_left_at_mac = "What was started at the Mac in this conversation goes on there.";
    queued_not_waiting = "queued, but the agent is not waiting for remote instructions; it will be delivered when its next turn ends";
    restarting = "restarting";
    next_turn = "applies from the next turn";
    unchanged = "unchanged";
    closed = "closed";
    already_closed = "already closed";
    command_running = "running; what it says follows in the session";
    side_asking = "asking beside the conversation";
    compacting = "compacting";
    queued_restarting = "queued; it will be delivered once the session has restarted";
    queued_compacting = "queued; it will be delivered once the conversation is compacted";
    queued_at_mac = "queued; it will be delivered once the conversation is closed at the Mac";
    queued_for_claude_app = "queued; it will be delivered once the Claude app at the Mac is done";
    queued_resuming_claude = "queued; resuming the Claude session to deliver it if it is idle";
    bg_copied = "claude --bg started a copy of the session instead of resuming it";
    bg_resume_unnamed = "claude --bg didn't name the session it resumed";
    restart_timeout = "the session didn't come back within 2 minutes";
    session_moved = "the session's directory changed";
    bad_model = "not a model name Denrei accepts";
    bad_effort = "not an effort level this agent takes";
    bad_mode = "not a permission mode Denrei offers";
    codex_no_mode = "Codex sessions have no permission mode here";
    unsafe_mode_refused = "Denrei doesn't run sessions that bypass permission prompts";
    codex_no_default = "Codex can't take a running session back to its default model, effort or permission mode; choose one";
    busy_turn = "a turn is running; change the settings when it is idle";
    busy_delivery = "an instruction is being delivered; try again in a moment";
    busy_restart = "the session is already changing its settings";
    busy_wake = "Codex is resuming this session; try again in a moment";
    busy_stop = "the session is being stopped";
    busy_compacting = "the session is being compacted; try again when it has finished";
    busy_resuming = "the session is being resumed; try again in a moment";
    busy_running = "a turn is running; try again when it is idle";
    busy_background = "a background task is running; try again when it has finished";
    commands_unavailable = "the agent's commands couldn't be read";
    not_an_agent_command = "the agent can't run this command from a device";
    command_launched_only = "only sessions launched from a device can run this command";
    command_not_offered = "this session doesn't offer this command";
    command_needs_args = "say what to ask after the command";
    side_busy = "an earlier side question is still being answered";
    side_length = "a side question has 1 to 8,000 characters";
    side_not_limited = "this Codex can't be kept to reading files in a side chat, so it wasn't asked";
    bad_command_args = "a command's arguments are at most 2,000 characters, without control characters";
    settings_not_launched = "only sessions launched from a device have settings to change";
    old_exec_running = "the exec from before the restart couldn't be ended";
    bg_failed = "claude --bg failed";
    queue_failed = "codex queue failed";
    unknown_session = "unknown session";
    unknown_launch = "unknown launch";
    session_rc_off = "this session is not connected (rc is off)";
    unsynced = "checking session state, try again in a moment";
    waking = "resuming the Codex session; try again in a moment";
    resuming_claude = "resuming the Claude session if it is idle; try again in a moment";
    stale = "this command was sent too long ago";
    reconnected_since_sent = "the session was reconnected after this command was sent";
    reconnected_since_answered = "the session was reconnected after the message you answered";
    newer_turn = "a newer turn started at the PC after the message you answered";
    stopped_since_sent = "the turn was stopped from this device after this was sent";
    empty_instruction = "the instruction is empty";
    newer_approval = "a newer approval request exists";
    request_closed = "this request is no longer open";
    answer_at_pc = "this request can now only be answered at the PC";
    wait_ended = "the wait for this request ended; answer it at the PC";
    unsandboxed_now = "the session now runs without a sandbox, so rc was turned off; answer it at the PC";
    request_gone = "the request is no longer waiting; answer it at the PC";
    not_the_request = "this request isn't the one you answered; look at it again";
    file_changed = "the file changed since this request was shown; answer it at the PC";
    mode_not_allowed = "this session's permission mode isn't allowed on this Mac any more (attach.allow_unsafe_modes is off); choose another in Settings, then send again";
    releasing = "Denrei is letting go of the conversation; continue it at the Mac once it says it has";
    release_after_turn = "Denrei lets go of the conversation when this turn ends; continue it at the Mac once it says it has";
    unsafe_start = "Claude Code ran in a permission mode Denrei doesn't allow (bypassPermissions), so Denrei ended it";
    no_answer = "Claude Code didn't answer";
    file_changed_denied = "the file changed since this request was shown, so it was denied";
    wait_ended_denied = "the wait for this request ended, so it was denied";
    old_turn = "the turn this stop was meant for has ended";
    end_not_launched = "only sessions launched from a device can be ended";
    close_rc_on = "the session is connected; turn it off first";
    close_launch_active = "it runs as launched from a device; end it instead";
    close_busy = "the session is being stopped; try again once it has stopped";
    bad_cursor = "not a cursor this command returned";
    not_a_candidate = "not a directory this agent was used in";
    worktree_needs_git = "a worktree needs a Git directory";
    history_slow = "reading the agent's history took too long";
    history_unreadable = "the agent's conversations couldn't be read";
    resume_bad_id = "not a conversation id";
    resume_not_found = "the agent has no such conversation";
    resume_other_dir = "the conversation ran in another directory, or its directory is gone";
    resume_running = "the conversation is open elsewhere; close it there first";
    resume_recent = "the conversation was written to in the last 2 minutes, so it may be open elsewhere; close it there, or try again later";
    resume_no_worktree = "a resumed conversation goes on where it ran; leave the worktree off";
    device_uploads_full = "too many images are waiting to be sent from this device";
    host_images_full = "the Mac keeps too many images; send more once older ones are gone";
    session_images_full = "this session keeps too many images; start a new one to send more";
    too_many_images = "at most 6 images go with an instruction";
    image_twice = "an image is named twice";
    image_used = "the image was sent already";
    image_not_usable = "an image isn't an upload of this device that it can send here";
    image_too_large = "an image is at most 10 MiB";
    image_type = "only JPEG and PNG images are taken";
    unknown_attachment = "unknown attachment";
    upload_slow = "the upload took too long; try again";
    upload_writing = "the upload is being written; try again";
    images_busy = "the Mac is busy with other images; try again";
    db_unwritable = "the Denrei daemon can't write its database";
    db_unreadable = "the Denrei daemon can't read its database";
    daemon_stopping = "the Denrei daemon is stopping";
    command_unfinished = "the Denrei daemon couldn't finish the command";
    attachments_unwritable = "the Denrei daemon can't store attachments";
    upload_unwritten = "the Denrei daemon couldn't write the upload";
    upload_unread = "the Denrei daemon couldn't read the upload";
    result_too_large = "the result is too large to send";
    reconnected = "the session was reconnected";
    turn_stopped = "the turn was stopped";
    daemon_restarted = "the Denrei daemon restarted";
    not_continued = "Codex ended the turn without going on with it (another hook may have stopped it); send it again if needed";
    sender_revoked = "the device that sent it was revoked";
    may_not_have_arrived = "this instruction may not have arrived; resend it if needed";
    bound_elsewhere = "bound to a session it didn't start";
    not_confirmed = "not confirmed in time";
    launch_bypasses = "the session bypasses permission prompts (bypassPermissions)";
    launch_never_asks = "the session never asks for approval; choose a permission mode to go on";
    launch_sandbox_unverified = "the session's sandbox can't be verified";
    launch_approval_unknown = "the session's approval policy isn't one Denrei knows; choose a permission mode to go on";
    launch_writes_outside = "the session's sandbox lets it write outside its directory; choose a permission mode to go on";
    launch_profile_outside = "your Codex permission profile lets a session write outside its directory, which Denrei doesn't run";
    launch_permissions_unkept = "the conversation was given permissions at the Mac that Denrei can't keep; choose your usual ones for it there";
    compact_settings_changed = "the thread's settings changed before /compact";
    compact_settings_unverified = "Codex didn't report the thread's settings before /compact";
    codex_thread_never_ran = "the Codex thread had no turn yet, and Codex can't open it again; launch a new session";
    directory_moved = "the directory changed before the agent started";
    bg_start_unnamed = "claude --bg didn't name the session it started";
    exec_ended = "codex exec ended";
    exec_ended_early = "codex exec ended before the launch was confirmed";
    session_closed = "its session was closed";
    bad_pid = "its process id isn't valid";
    exec_replaced = "its codex exec now runs another program";
    exec_unrecognized = "its codex exec couldn't be recognized";
    no_process_list = "processes couldn't be listed";
    exec_orphans = "what its codex exec started still runs without it";
    exec_still_running = "its codex exec didn't end";
    turn_not_run = "its turn didn't run";
    wake_timeout = "it didn't start a turn within 2 minutes";
    wake_withdrawn = "the wake was withdrawn";
    thread_not_uuid = "the thread id isn't a UUID";
    restart_withdrawn = "the restart was withdrawn";
    session_not_uuid = "the session id isn't a UUID";
    claude_turn_running = "a turn is running in it";
    claude_open_at_mac = "it is open in a terminal at the Mac";
    claude_state_unknown = "Denrei couldn't tell whether it is idle";
    claude_may_be_asking = "it may be waiting at the Mac for a permission or an answer";
    pair_gone = "denrei pair is no longer waiting";
    pair_stopped = "denrei pair was stopped";
    pair_replaced = "another pairing started meanwhile";
    revoked_meanwhile = "the device was revoked meanwhile";
    bad_device_name = "a device name has 1 to 64 characters and no control characters";
    attachment_gone = "an image of it is no longer kept";
    upload_mismatch = "the upload doesn't match its sha256; send it again";
    not_an_image = "not a JPEG or PNG image of the declared type, at most 8192 pixels a side and 256 MiB decoded";
    one_video = "at most one video goes with an instruction";
    video_too_large = "a video is at most 50 MiB";
    not_a_video = "not a video that can be read, at most 8192 pixels a side";
    turned_off_at_pc = "turned off at the Mac";
    turned_off_from_device = "turned off from a device";
    turned_off_daemon_off = "turned off with denrei off";
    launch_unconfirmed = "the launch couldn't be confirmed";
    session_ended = "the session ended";
    unsafe_mode = "unsafe permission mode";
    not_launch_session = "not the session the launch started";
    restart_failed = "the restart with new settings failed";
    resume_failed = "the session couldn't be resumed";
    it_failed = "it failed";
    claude_background_running = "a background task it started is still running";
    claude_stopped_elsewhere = "it was stopped outside Denrei";
    command_slow = "it didn't finish in time";
    nothing_said = "it said nothing";
    not_confirmed_at_mac = "not confirmed at the Mac";
    cancelled_on_device = "cancelled on the device";
    pairing_timed_out = "the pairing timed out";
    bad_confirmation = "the device sent something other than its confirmation";
    app_too_old = "Denrei on this device is too old for this Mac; update it";
    mac_too_old = "Denrei for Mac on this Mac is too old for Denrei on this device; update Denrei for Mac";
    unknown_command = "Denrei for Mac on this Mac doesn't know this command; update Denrei for Mac";
    stopped = "Stopped.";
    event_withheld = "An event was withheld because masking changed its structure.";
    claude_settings_changed = "Claude Code restarted with the new settings.";
    claude_settings_taken = "Claude Code runs with the new settings.";
    claude_settings_later = "The new settings apply once the conversation goes on here.";
    schedule_waits = "Denrei on the Mac restarted. What is scheduled in this conversation runs again once you send something.";
    opened_at_mac_waits = "The conversation was opened at the Mac during a turn. To go on there, open it again once the turn has ended.";
    taking_over = "closing the session at the Mac to continue here";
    take_over_when_idle = "it continues here once the Mac is done";
    take_over_too_late = "it is being closed at the Mac already, to continue here";
    taken_over = "nothing at the Mac has this conversation open any more";
    mac_working = "the session at the Mac is working";
    mac_changed = "another session at the Mac has this conversation open now";
    mac_not_closable = "Denrei can't close this session at the Mac; close it there";
    mac_suspended = "the session at the Mac is suspended (Ctrl-Z); bring it back with fg and close it there";
    mac_not_ended = "the session at the Mac didn't close; close it there";
    mac_reopened = "It was opened at the Mac again.";
    claude_app_answers = "The Claude app at the Mac works in this conversation too. What you send waits until it is done.";
    answered_twice = "This conversation was answered here and at the Mac at the same time. Claude goes on from the answer that came last, and doesn't remember the other one.";
    opened_at_mac = "The conversation was opened at the Mac. Denrei lets go of it when this turn ends, and refuses instructions from devices until it is closed there.";
    turn_interrupted = "The turn was interrupted: the Denrei daemon restarted.";
    codex_settings_changed = "The new settings apply from Codex's next turn.";
    compacted_plain = "Compacted the conversation.";
    earlier_turns_left_out = "Earlier turns at the Mac aren't shown here.";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_is_found_in_another_whichever_way_it_is_written() {
        assert!(has("/open ガイド", "カ\u{3099}イ"));
        // Not a letter without its accent.
        assert!(!has("/open カ\u{3099}", "/open カ"));
    }

    #[test]
    fn a_search_finds_titles_with_each_of_its_words() {
        let found = |query: &str, title: &str| {
            let titles = vec![title.to_owned()];
            let query = query.to_owned();
            Search { query, titles }.found() == [true]
        };
        for (query, title) in [
            ("", "Anything"),
            (" \u{3000}\n", "Anything"),
            (" LOGIN ", "Fix the login"),
            ("login fix", "Fix the login"),
            ("ログイン\u{3000}修正", "修正：ログインの画面"),
            ("api", "ＡＰＩの設計"),
            ("ＡＰＩ", "The API"),
            ("ガイド", "ｶﾞｲﾄﾞ"),
            ("カ\u{3099}イ", "ガイド"),
            ("cafe", "Café menu"),
            ("CAFÉ", "cafe\u{301}"),
            ("strasse", "Straße"),
            ("ΟΔΟΣ", "οδος"),
            ("istanbul", "İstanbul"),
            ("1", "①"),
            ("mhz", "㎒"),
            ("葛", "葛\u{e0100}"),
            ("한", "한국"),
        ] {
            assert!(found(query, title), "{query} in {title}");
        }
        for (query, title) in [
            ("login page", "Fix the login"),
            ("カイト", "ガイド"),
            ("ハン", "パン"),
            ("하", "한국"),
            ("शक्ति", "शकति"),
            ("\u{301}", "Café menu"),
            ("logout", ""),
        ] {
            assert!(!found(query, title), "{query} in {title}");
        }
    }
}
