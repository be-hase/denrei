//! Text for the user, by code (docs/spec/05-protocol.md#text-codes).
//!
//! The daemon writes what it tells the user in English: a result's `message`, a reason, a
//! notice's text. Beside the English it sends what the text says as an object, `detail`: a
//! code, and the values the text names, so an app shows it in its own language. A value is a
//! string, a number, or another such object (a reason inside a reason). A text that is not
//! denrei's own words (an agent's, a tool's, an error of the system) has no code: it is shown
//! as it came.

use std::fmt;

use serde_json::{Map, Value};

/// A text for the user: its English, and what it says by code when it is one of denrei's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Text {
    english: String,
    detail: Option<Value>,
}

impl Text {
    /// A text that has no code: an agent's, a tool's, or the system's words.
    pub fn plain(english: impl Into<String>) -> Self {
        Self {
            english: english.into(),
            detail: None,
        }
    }

    /// A text from what was sent: `detail` only beside the English it came with.
    pub fn from_parts(english: impl Into<String>, detail: Option<Value>) -> Self {
        Self {
            english: english.into(),
            detail,
        }
    }

    fn coded(code: &'static str, english: String) -> Self {
        let mut detail = Map::new();
        detail.insert("code".into(), Value::String(code.into()));
        Self {
            english,
            detail: Some(Value::Object(detail)),
        }
    }

    fn with(mut self, key: &str, value: impl Into<Value>) -> Self {
        if let Some(Value::Object(o)) = &mut self.detail {
            o.insert(key.into(), value.into());
        }
        self
    }

    /// `inner` as a value of this text: its detail, or its English when it has none.
    fn with_text(self, key: &str, inner: &Text) -> Self {
        let value = inner.as_value();
        self.with(key, value)
    }

    /// This text as a value inside another's detail.
    fn as_value(&self) -> Value {
        self.detail
            .clone()
            .unwrap_or_else(|| Value::String(self.english.clone()))
    }

    pub fn english(&self) -> &str {
        &self.english
    }

    pub fn detail(&self) -> Option<&Value> {
        self.detail.as_ref()
    }

    /// The code, when the text has one.
    pub fn code(&self) -> Option<&str> {
        self.detail.as_ref()?.get("code")?.as_str()
    }

    pub fn into_parts(self) -> (String, Option<Value>) {
        (self.english, self.detail)
    }
}

impl fmt::Display for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.english)
    }
}

impl std::error::Error for Text {}

/// Texts without values: each code is the name of its function.
macro_rules! fixed {
    ($($(#[$doc:meta])* $name:ident = $english:literal;)*) => {
        impl Text {
            $(
                $(#[$doc])*
                pub fn $name() -> Self {
                    Self::coded(stringify!($name), $english.to_owned())
                }
            )*
        }

        /// Every text without values.
        const FIXED: &[fn() -> Text] = &[$(Text::$name),*];
    };
}

fixed! {
    // What a command did.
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
    queued_not_waiting = "queued, but the agent is not waiting for remote instructions; it will be delivered when its next turn ends";
    queued_restarting = "queued; it will be delivered once the session has restarted";
    queued_resuming_claude = "queued; resuming the Claude session to deliver it if it is idle";
    queued_compacting = "queued; it will be delivered once the conversation is compacted";
    queued_at_mac = "queued; it will be delivered once the conversation is closed at the Mac";
    queued_for_claude_app = "queued; it will be delivered once the Claude app at the Mac is done";
    // Going on with a conversation a terminal at the Mac has open.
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
    restarting = "restarting";
    next_turn = "applies from the next turn";
    command_running = "running; what it says follows in the session";
    side_asking = "asking beside the conversation";
    compacting = "compacting";
    unchanged = "unchanged";
    closed = "closed";
    already_closed = "already closed";
    queued_starting = "queued; starting Claude Code to deliver it";
    queued_opening = "queued; opening the Codex thread to deliver it";

    // Why a command was refused.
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
    codex_no_answer = "Codex didn't answer";
    codex_open_in_app = "the conversation is open in another app at the Mac; quit that app there, or continue in a copy";
    codex_archived = "the conversation is archived in Codex; unarchive it at the Mac first";
    codex_not_unarchived = "Codex couldn't unarchive the conversation; try it at the Mac";
    copy_nothing_yet = "the conversation is still in its first turn, so there is nothing to copy yet; try again once that is done";
    copied_before_turn = "A turn is still running in the original. This copy goes on from before it.";
    codex_connection_lost = "the connection to Codex's app-server was lost";
    codex_still_runs = "Codex still runs what the session started";
    session_ending = "Denrei is ending this session";
    codex_unsure_turn = "A turn runs in this conversation that may have been started at the Mac, so Denrei left it. End again to end it too.";
    codex_left_at_mac = "What was started at the Mac in this conversation goes on there.";
    // Background tasks.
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
    file_changed_denied = "the file changed since this request was shown, so it was denied";
    wait_ended_denied = "the wait for this request ended, so it was denied";
    old_turn = "the turn this stop was meant for has ended";
    end_not_launched = "only sessions launched from a device can be ended";
    close_rc_on = "the session is connected; turn it off first";
    close_launch_active = "it runs as launched from a device; end it instead";
    close_busy = "the session is being stopped; try again once it has stopped";
    settings_not_launched = "only sessions launched from a device have settings to change";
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
    busy_resuming = "the session is being resumed; try again in a moment";
    busy_running = "a turn is running; try again when it is idle";
    busy_background = "a background task is running; try again when it has finished";
    busy_releasing = "Denrei lets go of this conversation when its turn ends; send it again once the conversation is free";
    open_at_mac = "the conversation is open at the Mac; close it there, then send again";
    commands_unavailable = "the agent's commands couldn't be read";
    not_an_agent_command = "the agent can't run this command from a device";
    command_launched_only = "only sessions launched from a device can run this command";
    command_not_offered = "this session doesn't offer this command";
    bad_command_args = "a command's arguments are at most 2,000 characters, without control characters";
    command_needs_args = "say what to ask after the command";
    side_busy = "an earlier side question is still being answered";
    side_length = "a side question has 1 to 8,000 characters";
    side_not_limited = "this Codex can't be kept to reading files in a side chat, so it wasn't asked";
    busy_compacting = "the session is being compacted; try again when it has finished";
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
    upload_mismatch = "the upload doesn't match its sha256; send it again";
    not_an_image = "not a JPEG or PNG image of the declared type, at most 8192 pixels a side and 256 MiB decoded";
    one_video = "at most one video goes with an instruction";
    video_too_large = "a video is at most 50 MiB";
    not_a_video = "not a video that can be read, at most 8192 pixels a side";
    db_unwritable = "the Denrei daemon can't write its database";
    db_unreadable = "the Denrei daemon can't read its database";
    daemon_stopping = "the Denrei daemon is stopping";
    command_unfinished = "the Denrei daemon couldn't finish the command";
    attachments_unwritable = "the Denrei daemon can't store attachments";
    upload_unwritten = "the Denrei daemon couldn't write the upload";
    upload_unread = "the Denrei daemon couldn't read the upload";
    result_too_large = "the result is too large to send";

    // Why an instruction wasn't delivered.
    reconnected = "the session was reconnected";
    turn_stopped = "the turn was stopped";
    daemon_restarted = "the Denrei daemon restarted";
    not_continued = "Codex ended the turn without going on with it (another hook may have stopped it); send it again if needed";
    sender_revoked = "the device that sent it was revoked";
    may_not_have_arrived = "this instruction may not have arrived; resend it if needed";
    attachment_gone = "an image of it is no longer kept";

    // Why a session went off (rc off): how it ended, for one the daemon runs.
    turned_off_at_pc = "turned off at the PC";
    turned_off_from_device = "turned off from a device";
    turned_off_daemon_off = "turned off with denrei off";
    launch_unconfirmed = "the launch couldn't be confirmed";
    session_ended = "the session ended";
    unsafe_mode = "unsafe permission mode";
    not_launch_session = "not the session the launch started";
    restart_failed = "the restart with new settings failed";
    resume_failed = "the session couldn't be resumed";
    conversation_cleared = "the conversation was cleared, and goes on as a new session";
    ran_in_background = "it ran as a background session, which Denrei doesn't drive; resume the conversation to go on";
    ran_with_exec = "it ran with codex exec, which Denrei doesn't drive; resume the conversation to go on";
    started_at_mac = "it was started at the Mac, where Denrei doesn't drive it; close it there if it is still open, then resume the conversation to go on";
    ended_at_mac = "ended at the Mac with denrei end";

    // Why a launch failed, or ended.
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

    // Why a restart with new settings, a stop or a wake failed.
    bg_copied = "claude --bg started a copy of the session instead of resuming it";
    bg_resume_unnamed = "claude --bg didn't name the session it resumed";
    restart_timeout = "the session didn't come back within 2 minutes";
    session_moved = "the session's directory changed";
    old_exec_running = "the exec from before the restart couldn't be ended";
    bg_failed = "claude --bg failed";
    queue_failed = "codex queue failed";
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
    claude_background_running = "a background task it started is still running";
    claude_stopped_elsewhere = "it was stopped outside Denrei";
    it_failed = "it failed";
    command_slow = "it didn't finish in time";
    nothing_said = "it said nothing";

    // Pairing.
    pair_gone = "denrei pair is no longer waiting";
    pair_stopped = "denrei pair was stopped";
    pair_replaced = "another pairing started meanwhile";
    revoked_meanwhile = "the device was revoked meanwhile";
    bad_device_name = "a device name has 1 to 64 characters and no control characters";
    not_confirmed_at_mac = "not confirmed at the Mac";
    cancelled_on_device = "cancelled on the device";
    pairing_timed_out = "the pairing timed out";
    device_left = "the device left";
    device_gone = "the device's connection ended";
    bad_confirmation = "the device sent something other than its confirmation";
    new_pairing = "another pairing started";
    ticket_expired = "the pairing ticket expired";
    no_host_keys = "this Mac has no host keys; run denrei init and restart the daemon";
    local_path_down = "the local path is not running; check [transport] in the config and the daemon log";

    // Versions.
    app_too_old = "Denrei on this device is too old for this Mac; update it";
    mac_too_old = "Denrei for Mac on this Mac is too old for Denrei on this device; update Denrei for Mac";
    unknown_command = "Denrei for Mac on this Mac doesn't know this command; update Denrei for Mac";

    // Notices.
    stopped = "Stopped.";
    event_withheld = "An event was withheld because masking changed its structure.";
    claude_settings_changed = "Claude Code restarted with the new settings.";
    claude_settings_taken = "Claude Code runs with the new settings.";
    claude_settings_later = "The new settings apply once the conversation goes on here.";
    opened_at_mac_waits = "The conversation was opened at the Mac during a turn. To go on there, open it again once the turn has ended.";
    claude_app_answers = "The Claude app at the Mac works in this conversation too. What you send waits until it is done.";
    answered_twice = "This conversation was answered here and at the Mac at the same time. Claude goes on from the answer that came last, and doesn't remember the other one.";
    turn_interrupted = "The turn was interrupted: the Denrei daemon restarted.";
    schedule_waits = "Denrei on the Mac restarted. What is scheduled in this conversation runs again once you send something.";
    codex_settings_changed = "The new settings apply from Codex's next turn.";
    compacted_plain = "Compacted the conversation.";
    earlier_turns_left_out = "Earlier turns at the Mac aren't shown here.";
}

/// Why a session isn't safe to control from a device: what follows "the session" (the
/// `mode` of `session_unsafe` and `unsafe_mode_off`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsafeMode {
    SwitchedToBypass,
    SwitchedToNeverAsk,
    Unverifiable,
    DangerFullAccess,
    ProfileDisabled,
    UnrestrictedFiles,
    WritesAnywhere,
    UnclassifiedRule,
}

impl UnsafeMode {
    pub const ALL: [UnsafeMode; 8] = [
        Self::SwitchedToBypass,
        Self::SwitchedToNeverAsk,
        Self::Unverifiable,
        Self::DangerFullAccess,
        Self::ProfileDisabled,
        Self::UnrestrictedFiles,
        Self::WritesAnywhere,
        Self::UnclassifiedRule,
    ];

    pub fn code(self) -> &'static str {
        match self {
            Self::SwitchedToBypass => "switched_to_bypass",
            Self::SwitchedToNeverAsk => "switched_to_never_ask",
            Self::Unverifiable => "unverifiable",
            Self::DangerFullAccess => "danger_full_access",
            Self::ProfileDisabled => "profile_disabled",
            Self::UnrestrictedFiles => "unrestricted_files",
            Self::WritesAnywhere => "writes_anywhere",
            Self::UnclassifiedRule => "unclassified_rule",
        }
    }

    pub fn english(self) -> &'static str {
        match self {
            Self::SwitchedToBypass => "switched to bypassPermissions",
            Self::SwitchedToNeverAsk => "switched to never asking for approval",
            Self::Unverifiable => "can no longer be verified to run in a sandbox",
            Self::DangerFullAccess => "runs without a sandbox (danger-full-access)",
            Self::ProfileDisabled => "runs with its permission profile disabled",
            Self::UnrestrictedFiles => "has unrestricted file-system access",
            Self::WritesAnywhere => "can write anywhere on the disk",
            Self::UnclassifiedRule => "has a writable file-system rule Denrei can't classify",
        }
    }
}

/// Why an approval must be answered at the PC (`approval_at_pc`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtPc {
    TooManyWaiting,
    TooLarge,
}

impl AtPc {
    pub fn code(self) -> &'static str {
        match self {
            Self::TooManyWaiting => "too_many_waiting",
            Self::TooLarge => "too_large",
        }
    }

    pub fn english(self) -> &'static str {
        match self {
            Self::TooManyWaiting => "too many requests waiting on devices",
            Self::TooLarge => "too large to show on a device",
        }
    }
}

/// A token count as Claude Code writes it: `27.7k`, `840`.
fn kilo(n: u64) -> String {
    if n < 1000 {
        n.to_string()
    } else {
        format!("{:.1}k", n as f64 / 1000.0)
    }
}

/// What a launch started, by its agent: the Claude session, or the Codex turn.
fn started(agent: &str) -> &'static str {
    if agent == "codex" {
        "the Codex turn"
    } else {
        "the Claude session"
    }
}

impl Text {
    /// An accepted instruction waits behind others while a turn runs.
    pub fn queued_behind(position: usize) -> Self {
        Self::coded(
            "queued_behind",
            format!("queued; will be delivered when the current turn ends ({position} in queue)"),
        )
        .with("position", position)
    }

    /// A background task of the agent's finished, and the agent goes on with it. `what` is the
    /// agent's summary of it.
    pub fn background_done(what: &str) -> Self {
        Self::coded(
            "background_done",
            format!("A background task finished: {what}"),
        )
        .with("what", what)
    }

    /// The conversation was opened at the Mac, which ended the daemon's process and what ran in
    /// the background in it. `what`: the titles of it.
    pub fn background_stopped_for_mac(what: &str) -> Self {
        Self::coded(
            "background_stopped_for_mac",
            format!(
                "The conversation was opened at the Mac, which stopped what ran in the background here: {what}"
            ),
        )
        .with("what", what)
    }

    /// The daemon restarted, and what ran in the background ended with it.
    pub fn background_stopped_by_restart(what: &str) -> Self {
        Self::coded(
            "background_stopped_by_restart",
            format!(
                "Denrei on the Mac restarted, which stopped what ran in the background: {what}"
            ),
        )
        .with("what", what)
    }

    /// The queue is full.
    pub fn queue_full(waiting: usize) -> Self {
        Self::coded(
            "queue_full",
            format!("{waiting} instructions are already waiting"),
        )
        .with("waiting", waiting)
    }

    /// The queue is full, and the Codex session is resumed to deliver it.
    pub fn queue_full_waking(waiting: usize) -> Self {
        Self::coded(
            "queue_full_waking",
            format!(
                "{waiting} instructions are already waiting; resuming the Codex session to deliver them"
            ),
        )
        .with("waiting", waiting)
    }

    /// `maxLaunched` launched sessions are open already, whatever they do.
    pub fn launches_full(running: usize) -> Self {
        Self::coded(
            "launches_full",
            format!("Denrei keeps {running} sessions at most; end one first"),
        )
        .with("running", running)
    }

    /// The agent's command isn't on the Mac (`agent`: claude or codex).
    pub fn command_not_found(agent: &str) -> Self {
        Self::coded(
            "command_not_found",
            format!("the {agent} command wasn't found"),
        )
        .with("agent", agent)
    }

    /// A launch refused for its session's mode.
    pub fn session_unsafe(mode: UnsafeMode) -> Self {
        Self::coded("session_unsafe", format!("the session {}", mode.english()))
            .with("mode", mode.code())
    }

    /// The device a launch was ended from.
    pub fn ended_from(device: &str) -> Self {
        Self::coded("ended_from", format!("ended from {device}")).with("device", device)
    }

    /// rc off for a launch ended from a device before it was confirmed.
    pub fn launch_ended_from(device: &str) -> Self {
        Self::coded(
            "launch_ended_from",
            format!("the launch was ended from {device}"),
        )
        .with("device", device)
    }

    /// Queued instructions dropped when rc went off, for `reason`.
    pub fn rc_turned_off(reason: &Text) -> Self {
        Self::coded("rc_turned_off", format!("rc was turned off ({reason})"))
            .with_text("reason", reason)
    }

    /// `claude stop` failed.
    pub fn claude_stop_failed(reason: &Text) -> Self {
        Self::coded("claude_stop_failed", format!("claude stop: {reason}"))
            .with_text("reason", reason)
    }

    /// Codex's app-server didn't start, for `reason`.
    pub fn app_server_failed(reason: &Text) -> Self {
        Self::coded(
            "app_server_failed",
            format!("Codex's local app-server didn't start: {reason}"),
        )
        .with_text("reason", reason)
    }

    /// A pairing that ended with the device paired, by the name it gave.
    pub fn paired(name: &str) -> Self {
        Self::coded("paired", format!("paired {name}")).with("name", name)
    }

    /// A pairing refused because another device has the name.
    pub fn name_taken(name: &str) -> Self {
        Self::coded(
            "name_taken",
            format!("a device named {name:?} is already paired"),
        )
        .with("name", name)
    }

    /// Notice `session.unsafe_mode`.
    pub fn unsafe_mode_off(mode: UnsafeMode) -> Self {
        Self::coded(
            "unsafe_mode_off",
            format!("The session {}, so rc was turned off.", mode.english()),
        )
        .with("mode", mode.code())
    }

    /// Notice `approval.at_pc`: `summary` is the tool's, masked.
    pub fn approval_at_pc(why: AtPc, summary: &str) -> Self {
        Self::coded(
            "approval_at_pc",
            format!("Approval needed at the PC ({}): {summary}", why.english()),
        )
        .with("why", why.code())
        .with("summary", summary)
    }

    /// Notice `approval.denied`: a request devices can't show, in a session no terminal
    /// answers; `summary` is the tool's, masked.
    pub fn approval_unshown(why: AtPc, summary: &str) -> Self {
        Self::coded(
            "approval_unshown",
            format!(
                "Denied a request devices can't show ({}): {summary}",
                why.english()
            ),
        )
        .with("why", why.code())
        .with("summary", summary)
    }

    /// Notice `approval.unshown`: a request devices can't show, in a turn of the Mac's, which is
    /// answered there; `summary` is the tool's, masked.
    pub fn approval_unshown_at_mac(why: AtPc, summary: &str) -> Self {
        Self::coded(
            "approval_unshown_at_mac",
            format!(
                "A request devices can't show waits at the Mac ({}): {summary}",
                why.english()
            ),
        )
        .with("why", why.code())
        .with("summary", summary)
    }

    /// `session.release`: denrei let go of the conversation; `hint` continues it at the Mac.
    pub fn released(hint: &str) -> Self {
        Self::coded(
            "released",
            format!("Denrei let go of the conversation; continue it at the Mac with {hint}"),
        )
        .with("hint", hint)
    }

    /// Claude Code is older than denrei needs to drive it.
    pub fn claude_too_old(version: &str, minimum: &str) -> Self {
        Self::coded(
            "claude_too_old",
            format!(
                "Claude Code {version} is older than {minimum}, the oldest Denrei runs; update Claude Code"
            ),
        )
        .with("version", version)
        .with("minimum", minimum)
    }

    /// The directory a conversation ran in isn't the one it was.
    pub fn dir_changed(path: &str) -> Self {
        Self::coded(
            "dir_changed",
            format!(
                "the conversation's directory isn't the one it ran in any more ({path}); resume it from a new session"
            ),
        )
        .with("path", path)
    }

    /// A process the daemon ran before it was restarted may still run the conversation, and
    /// the daemon couldn't end it.
    pub fn leftover_running(pid: &str) -> Self {
        Self::coded(
            "leftover_running",
            format!(
                "a Claude Code process Denrei ran before it restarted may still run this conversation (pid {pid}), and Denrei couldn't end it; end it at the Mac, then send again"
            ),
        )
        .with("pid", pid)
    }

    /// Claude Code's records of its sessions couldn't be read right before a start: the
    /// conversation may be open at the Mac, so it isn't started.
    pub fn records_unreadable() -> Self {
        Self::coded(
            "records_unreadable",
            "Claude Code's session records couldn't be read, so it isn't known whether the conversation is open at the Mac".into(),
        )
    }

    /// Notice `launch.settings_failed`: Claude Code refused a setting, which goes back.
    pub fn claude_settings_refused(reason: &Text) -> Self {
        Self::coded(
            "claude_settings_refused",
            format!(
                "Claude Code didn't take the new settings ({reason}). It keeps running with its previous settings."
            ),
        )
        .with_text("reason", reason)
    }

    /// Notice `turn.stop_failed`: Claude Code didn't take the interrupt.
    pub fn interrupt_failed(reason: &Text) -> Self {
        Self::coded(
            "interrupt_failed",
            format!("Claude Code didn't stop the turn ({reason}); it goes on"),
        )
        .with_text("reason", reason)
    }

    /// An instruction wasn't delivered: Claude Code didn't start, or ended before it took it.
    pub fn claude_not_started(reason: &Text) -> Self {
        Self::coded(
            "claude_not_started",
            format!(
                "Claude Code didn't start ({reason}); send the instruction again to try once more"
            ),
        )
        .with_text("reason", reason)
    }

    /// Notice `session.exited`: Claude Code ended on its own, mid-turn or idle.
    pub fn claude_exited(reason: &Text) -> Self {
        Self::coded(
            "claude_exited",
            format!("Claude Code ended ({reason}). The next instruction starts it again."),
        )
        .with_text("reason", reason)
    }

    /// Codex is older than denrei needs to drive its app-server.
    pub fn codex_too_old(version: &str, minimum: &str) -> Self {
        Self::coded(
            "codex_too_old",
            format!(
                "Codex {version} is older than {minimum}, the oldest Denrei runs; update Codex"
            ),
        )
        .with("version", version)
        .with("minimum", minimum)
    }

    /// An instruction wasn't delivered: the Codex thread couldn't be opened.
    pub fn codex_not_started(reason: &Text) -> Self {
        Self::coded(
            "codex_not_started",
            format!(
                "Denrei couldn't open the Codex thread ({reason}); send the instruction again to try once more"
            ),
        )
        .with_text("reason", reason)
    }

    /// Notice `session.exited`: denrei lost the Codex thread, mid-turn or idle.
    pub fn codex_exited(reason: &Text) -> Self {
        Self::coded(
            "codex_exited",
            format!(
                "Denrei lost the Codex thread ({reason}). The next instruction opens it again."
            ),
        )
        .with_text("reason", reason)
    }

    /// An instruction Codex didn't start a turn for.
    pub fn codex_turn_refused(reason: &Text) -> Self {
        Self::coded(
            "codex_turn_refused",
            format!("Codex didn't start the turn ({reason})"),
        )
        .with_text("reason", reason)
    }

    /// Notice `turn.stop_failed`: Codex didn't take the interrupt.
    pub fn codex_interrupt_failed(reason: &Text) -> Self {
        Self::coded(
            "codex_interrupt_failed",
            format!("Codex didn't stop the turn ({reason}); it goes on"),
        )
        .with_text("reason", reason)
    }

    /// Notice `turn.stop_failed`: Codex ended the turn, but the command it was waiting for isn't
    /// known to have ended.
    pub fn codex_work_left(reason: &Text) -> Self {
        Self::coded(
            "codex_work_left",
            format!(
                "Codex stopped the turn, but Denrei couldn't end the command it was waiting for ({reason}). Background Tasks shows what still runs."
            ),
        )
        .with_text("reason", reason)
    }

    /// Notice `launch.stop_failed`: End ended what the session started, but for `what`, which
    /// may have been started at the Mac.
    pub fn codex_unsure_work(what: &str) -> Self {
        Self::coded(
            "codex_unsure_work",
            format!("Still running, and maybe started at the Mac, so Denrei left it: {what}. End again to end it too."),
        )
        .with("what", what)
    }

    /// Notice `approval.unshown`: Codex asked something no device can answer.
    pub fn codex_unshown_request(method: &str) -> Self {
        Self::coded(
            "codex_unshown_request",
            format!("Codex asked for something Denrei can't show ({method}); answer it at the Mac"),
        )
        .with("method", method)
    }

    /// Notice `approval.unshown`: Codex asked, in a turn denrei started, for something no
    /// device can be shown in full, so denrei declined it.
    pub fn codex_unshown_declined(method: &str) -> Self {
        Self::coded(
            "codex_unshown_declined",
            format!("Codex asked for something Denrei can't show in full ({method}), so Denrei declined it"),
        )
        .with("method", method)
    }

    /// Notice `approval.unshown`: Codex asked something in a turn that may be one started
    /// at the Mac (denrei's instruction may have been folded into it), so denrei left it to
    /// the Mac.
    pub fn codex_left_to_mac(method: &str) -> Self {
        Self::coded(
            "codex_left_to_mac",
            format!("Codex asked for something ({method}) in a turn that may be the Mac's, so Denrei left it to the Mac; answer it there"),
        )
        .with("method", method)
    }

    /// Notice `launch.stopped` (`agent`: claude or codex).
    pub fn launch_stopped(agent: &str) -> Self {
        Self::coded(
            "launch_stopped",
            format!("Denrei stopped {} this launch started.", started(agent)),
        )
        .with("agent", agent)
    }

    /// Notice `launch.stop_failed`.
    pub fn launch_stop_failed(agent: &str, reason: &Text) -> Self {
        Self::coded(
            "launch_stop_failed",
            format!(
                "Denrei couldn't stop {} this launch started ({reason}). End tries again; it can also be ended at the PC.",
                started(agent)
            ),
        )
        .with("agent", agent)
        .with_text("reason", reason)
    }

    /// Notice `launch.settings_failed` of a daemon that restarted Claude Code for new
    /// settings: kept for apps to read from one.
    pub fn claude_settings_kept(reason: &Text) -> Self {
        Self::coded(
            "claude_settings_kept",
            format!(
                "Claude Code couldn't restart with the new settings ({reason}). It keeps running with its previous settings."
            ),
        )
        .with_text("reason", reason)
    }

    /// Notice `launch.settings_failed`: the session was stopped; `hint` continues it.
    pub fn claude_settings_stopped(reason: &Text, hint: &str) -> Self {
        Self::coded(
            "claude_settings_stopped",
            format!(
                "Claude Code couldn't restart with the new settings ({reason}). The session was stopped and rc is off; continue it at the Mac with {hint}."
            ),
        )
        .with_text("reason", reason)
        .with("hint", hint)
    }

    /// Notice `launch.settings_failed`: Codex runs with the settings it had.
    pub fn codex_settings_kept(reason: &Text) -> Self {
        Self::coded(
            "codex_settings_kept",
            format!(
                "Codex couldn't switch to the new settings ({reason}). It runs with the settings it had."
            ),
        )
        .with_text("reason", reason)
    }

    /// Notice `launch.wake_failed`: a Claude session wasn't resumed, and runs as it did;
    /// `hint` continues it at the Mac.
    pub fn claude_not_resumed(reason: &Text, hint: &str) -> Self {
        Self::coded(
            "claude_not_resumed",
            format!(
                "Denrei didn't resume Claude Code ({reason}). The next instruction tries again; it can also be continued at the Mac with {hint}."
            ),
        )
        .with_text("reason", reason)
        .with("hint", hint)
    }

    /// Notice `launch.wake_failed`: resuming a Claude session failed once it was stopped;
    /// `hint` continues it.
    pub fn claude_resume_stopped(reason: &Text, hint: &str) -> Self {
        Self::coded(
            "claude_resume_stopped",
            format!(
                "Claude Code couldn't be resumed ({reason}). The session was stopped and rc is off; continue it at the Mac with {hint}."
            ),
        )
        .with_text("reason", reason)
        .with("hint", hint)
    }

    /// Notice `launch.wake_failed`.
    pub fn wake_failed(reason: &Text) -> Self {
        Self::coded(
            "wake_failed",
            format!(
                "Codex didn't resume this session ({reason}). Queued instructions stay queued; the next one tries again."
            ),
        )
        .with_text("reason", reason)
    }

    /// Notice `command.compacted`: the conversation was compacted, from `before` tokens to
    /// `after`.
    pub fn compacted(before: u64, after: u64) -> Self {
        Self::coded(
            "compacted",
            format!(
                "Compacted the conversation: {} → {} tokens.",
                kilo(before),
                kilo(after)
            ),
        )
        .with("before", before)
        .with("after", after)
    }

    /// Notice `session.caught_up`: of the turns at the Mac that the session didn't show,
    /// the `count` before the ones it now shows aren't shown.
    pub fn turns_left_out(count: usize) -> Self {
        Self::coded(
            "turns_left_out",
            format!("Earlier turns at the Mac aren't shown here ({count} left out)."),
        )
        .with("count", count)
    }

    /// Notice `session.copied`: the session is a copy of the conversation titled `title`.
    pub fn copied(title: &str) -> Self {
        Self::coded(
            "copied",
            format!("This is a copy of “{title}”. The original stays as it is."),
        )
        .with("title", title)
    }

    /// Why a session ended: a device went on in the copy of it titled `title`.
    pub fn continued_in_copy(title: &str) -> Self {
        Self::coded("continued_in_copy", format!("it goes on in “{title}”")).with("title", title)
    }

    /// Notice `command.failed`: built-in command `name` (without the slash) failed.
    pub fn command_failed(name: &str, reason: &Text) -> Self {
        Self::coded("command_failed", format!("/{name} failed ({reason})."))
            .with("name", name)
            .with_text("reason", reason)
    }

    /// What stands for a diff over the limit: its size.
    pub fn diff_too_large(path: &str, added: usize, removed: usize) -> Self {
        Self::coded(
            "diff_too_large",
            format!("{path}: +{added} -{removed} (diff too large to show)"),
        )
        .with("path", path)
        .with("added", added)
        .with("removed", removed)
    }

    /// What stands for the diff of an edit to a file that wasn't read (too large, or not
    /// text).
    pub fn diff_unread(path: &str) -> Self {
        Self::coded(
            "diff_unread",
            format!("{path}: changes a file (diff too large to show)"),
        )
        .with("path", path)
    }

    /// What stands for the diff of an edit that couldn't be computed, or would show masked
    /// text.
    pub fn diff_unavailable(path: &str) -> Self {
        Self::coded("diff_unavailable", format!("{path}: (diff not available)")).with("path", path)
    }

    /// The text a diff stands for, if it is one of the three above. `path` is taken from
    /// the end of the line, so the line must be exactly one of them.
    pub fn diff_summary(diff: &str) -> Option<Self> {
        if diff.contains('\n') {
            return None;
        }
        let summary =
            if let Some(path) = diff.strip_suffix(": changes a file (diff too large to show)") {
                Self::diff_unread(path)
            } else if let Some(path) = diff.strip_suffix(": (diff not available)") {
                Self::diff_unavailable(path)
            } else {
                let rest = diff.strip_suffix(" (diff too large to show)")?;
                let (path, counts) = rest.rsplit_once(": +")?;
                let (added, removed) = counts.split_once(" -")?;
                Self::diff_too_large(path, added.parse().ok()?, removed.parse().ok()?)
            };
        // Counts with a sign or leading zeros don't come back as written.
        (summary.english() == diff).then_some(summary)
    }

    /// The codes the daemon writes only to the Mac app, on the control socket (how a pairing
    /// ended, and why it couldn't start); the devices never see them.
    pub const MAC_APP_ONLY: &'static [&'static str] = &[
        "paired",
        "device_left",
        "device_gone",
        "new_pairing",
        "ticket_expired",
        "no_host_keys",
        "local_path_down",
    ];

    /// Whether only the Mac app is given this text.
    pub fn is_mac_app_only(&self) -> bool {
        self.code().is_some_and(|c| Self::MAC_APP_ONLY.contains(&c))
    }

    /// One text of each code, with example values, for the test vectors.
    pub fn examples() -> Vec<Text> {
        let mut out: Vec<Text> = FIXED.iter().map(|f| f()).collect();
        let io = Text::plain("No such file or directory (os error 2)");
        out.extend([
            Text::queued_behind(2),
            Text::queue_full(20),
            Text::queue_full_waking(20),
            Text::background_done("Agent \"Look for the config loader\" completed"),
            Text::background_stopped_for_mac("npm run dev"),
            Text::background_stopped_by_restart("npm run dev"),
            Text::launches_full(4),
            Text::command_not_found("codex"),
            Text::ended_from("my iPhone"),
            Text::launch_ended_from("my iPhone"),
            Text::rc_turned_off(&Text::ended_from("my iPhone")),
            Text::claude_stop_failed(&io),
            Text::app_server_failed(&Text::it_failed()),
            Text::name_taken("my \"iPhone\""),
            Text::paired("my iPhone"),
            Text::approval_at_pc(AtPc::TooManyWaiting, "Bash: ls"),
            Text::approval_at_pc(AtPc::TooLarge, "Write: notes.md"),
            Text::approval_unshown(AtPc::TooLarge, "Write: notes.md"),
            Text::approval_unshown_at_mac(AtPc::TooLarge, "Write: notes.md"),
            Text::released("claude --resume b3372839-fda9-47d8-b7f2-3e6aa5b5761c"),
            Text::claude_too_old("2.1.300", "2.1.354"),
            Text::dir_changed("/Users/u/app"),
            Text::claude_not_started(&Text::records_unreadable()),
            Text::leftover_running("4242"),
            Text::claude_settings_refused(&Text::plain("unknown model")),
            Text::claude_settings_refused(&Text::no_answer()),
            Text::interrupt_failed(&Text::plain("no turn to interrupt")),
            Text::claude_not_started(&Text::plain("exit status 1")),
            Text::claude_exited(&Text::plain("exit status 1")),
            Text::codex_too_old("0.170.0", "0.179.0"),
            Text::codex_not_started(&Text::codex_open_in_app()),
            Text::codex_exited(&Text::codex_connection_lost()),
            Text::codex_turn_refused(&Text::plain("turn/start: thread not found")),
            Text::codex_interrupt_failed(&Text::plain("no active turn")),
            Text::codex_unsure_work("`npm run dev`"),
            Text::codex_work_left(&Text::codex_still_runs()),
            Text::codex_unshown_request("mcpServer/elicitation/request"),
            Text::codex_unshown_declined("item/permissions/requestApproval"),
            Text::codex_left_to_mac("item/tool/requestUserInput"),
            Text::launch_stopped("claude"),
            Text::launch_stopped("codex"),
            Text::launch_stop_failed("codex", &Text::codex_no_answer()),
            Text::claude_settings_kept(&Text::restart_timeout()),
            Text::claude_settings_stopped(&Text::bg_failed(), "claude attach b3372839"),
            Text::codex_settings_kept(&Text::plain("thread/resume failed: boom")),
            Text::wake_failed(&Text::wake_timeout()),
            Text::claude_not_resumed(&Text::claude_turn_running(), "claude attach b3372839"),
            Text::claude_resume_stopped(&Text::restart_timeout(), "claude attach b3372839"),
            Text::compacted(27_712, 6_840),
            Text::turns_left_out(12),
            Text::copied("Fix the login bug"),
            Text::continued_in_copy("Copy: Fix the login bug"),
            Text::command_failed("compact", &Text::plain("Not enough messages to compact.")),
            Text::command_failed("context", &Text::command_slow()),
            Text::diff_too_large("/Users/u/app/data.json", 120, 3),
            Text::diff_unread("/Users/u/app/big.bin"),
            Text::diff_unavailable("/Users/u/app/.env"),
        ]);
        for mode in UnsafeMode::ALL {
            out.push(Text::session_unsafe(mode));
            out.push(Text::unsafe_mode_off(mode));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_code_and_its_values_go_beside_the_english() {
        let t = Text::queued_behind(3);
        assert_eq!(
            t.english(),
            "queued; will be delivered when the current turn ends (3 in queue)"
        );
        assert_eq!(
            t.detail(),
            Some(&json!({"code": "queued_behind", "position": 3}))
        );
        assert_eq!(Text::nothing_running().code(), Some("nothing_running"));
        assert_eq!(Text::plain("exit status 1").detail(), None);
    }

    #[test]
    fn a_reason_inside_a_text_is_its_detail_or_its_english() {
        let coded = Text::rc_turned_off(&Text::ended_from("pad"));
        assert_eq!(coded.english(), "rc was turned off (ended from pad)");
        assert_eq!(
            coded.detail(),
            Some(
                &json!({"code": "rc_turned_off", "reason": {"code": "ended_from", "device": "pad"}})
            )
        );
        let plain = Text::claude_stop_failed(&Text::plain("exit status 1"));
        assert_eq!(plain.english(), "claude stop: exit status 1");
        assert_eq!(
            plain.detail(),
            Some(&json!({"code": "claude_stop_failed", "reason": "exit status 1"}))
        );
    }

    #[test]
    fn the_mac_apps_codes_are_codes() {
        let examples = Text::examples();
        for code in Text::MAC_APP_ONLY {
            assert!(examples.iter().any(|t| t.code() == Some(code)), "{code}");
        }
    }

    #[test]
    fn a_diff_summary_is_read_back_only_as_written() {
        for t in [
            Text::diff_too_large("/w/a: b", 3, 1),
            Text::diff_unread("/w/a"),
            Text::diff_unavailable("/w/a"),
        ] {
            assert_eq!(Text::diff_summary(t.english()), Some(t));
        }
        for diff in [
            "/w/a: +x -1 (diff too large to show)",
            "/w/a: +03 -1 (diff too large to show)",
            "/w/a: ++3 -1 (diff too large to show)",
            "--- a//w/a\n+++ b//w/a\n+ (diff not available)",
            "(diff too large to show)",
        ] {
            assert_eq!(Text::diff_summary(diff), None, "{diff}");
        }
    }

    #[test]
    fn each_code_has_one_english() {
        let mut seen = std::collections::BTreeMap::new();
        for t in Text::examples() {
            let code = t.code().expect("coded").to_owned();
            let english = t.english().to_owned();
            let detail = t.detail().cloned();
            // A code with values has one example per value set: those differ.
            if let Some((other, other_detail)) =
                seen.insert(code.clone(), (english.clone(), detail.clone()))
            {
                assert!(other_detail != detail || other == english, "{code}");
            }
        }
        // Names quoted as Rust quotes them.
        assert_eq!(
            Text::name_taken("a \"b\"").english(),
            r#"a device named "a \"b\"" is already paired"#
        );
    }
}
