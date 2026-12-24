//! The engine, Mirror and EventLog: the session, turn, instruction and approval state
//! machines of docs/spec/03-session-lifecycle.md, driven by what the agents the daemon runs
//! report, in the shape of their hooks, and by device commands.
//!
//! All methods are synchronous and run under one lock. What must wait (a `Stop` waiting for
//! an instruction, a `PermissionRequest` waiting for a decision) gets a channel back and
//! waits outside the lock (see `owned.rs` and `owned/codex.rs`).

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use denrei_proto::Text;
use denrei_proto::text::{AtPc, UnsafeMode};
use denrei_proto::{
    Agent, ApprovalResolution, Command, CommandOp, CommandResult, Decision, Event, EventBody,
    Hello, HostInfo, NoticeLevel, Origin, PromptState, SessionStatus, SessionSummary, Surface,
    TurnState, Welcome,
};
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::codex;
use crate::config::Config;
use crate::diff;
use crate::redact::Redactor;
use crate::store::{ApprovalRec, LaunchRec, PromptRec, PromptRowState, SessionRec, Store, StoreOp};
use crate::transcript;
use crate::util::{now_ms, truncate_chars};

pub const STOP_REASON: &str =
    "Stopped from denrei. Do not use more tools; report the current state and finish.";
pub const PREFIX: &str = "[denrei] ";
/// What the list of an instruction's images starts with, after its text.
pub const ATTACHED: &str = "\n\n[denrei] Attached images";
/// Tool calls in a launch's or a wake's check turn are denied with this.
pub const CHECK_REASON: &str = "denrei launch check: no tools. Reply only 'ready'.";
/// In the output of a `UserPromptSubmit` with a marked prompt: the daemon bound the launch
/// or started the wake. The hook client lets a marked prompt run only with it, and takes
/// it out of what it prints.
pub const LAUNCH_CONFIRMED: &str = "denrei_launch_confirmed";
const MAX_EVENT_TEXT: usize = 64 * 1024;
/// The most background tasks and subagents a session summary lists.
const MAX_RUNNING: usize = 16;
/// The longest description of a background task in a summary, in characters.
const MAX_RUNNING_TEXT: usize = 200;
/// How long text a running turn's transcript ends with is held back between hooks, as it
/// may be the final reply that `Stop` brings (`apply_tail`).
pub const TAIL_GRACE: Duration = Duration::from_secs(4);
/// Most instructions a session remembers as delivered and not yet passed by its cursor.
const MAX_ECHOES: usize = 32;
/// Sessions whose transcripts are read between hooks at once (`tails_wanted`).
const MAX_TAILS: usize = 8;
const MAX_CONTEXT_TEXT: usize = 2000;
const BACKLOG_PAGE: usize = 1000;
/// Largest tool input (serialized) that devices may approve; larger ones go to the PC.
const MAX_APPROVAL_INPUT: usize = 128 * 1024;

/// One hook call, as sent by `denrei hook`.
#[derive(Debug, Clone)]
pub struct HookCall {
    pub agent: Agent,
    pub event: String,
    pub input: Value,
    /// Diff of the file edit, computed (and masked) outside the engine lock.
    pub diff: Option<String>,
    /// What `diff_gate` returned before the diff was computed.
    pub diff_token: Option<DiffToken>,
    /// Codex: the sandbox read from the rollout `sandbox_wanted` named, outside the lock.
    pub sandbox: Option<SandboxReading>,
    /// The transcript read `transcript_wanted` asked for, outside the lock.
    pub transcript: Option<transcript::Reading>,
    /// The session's turn generation when the hook arrived, before those reads
    /// (`hook_turn_gen`); `None` when not known.
    pub turn_gen: Option<i64>,
    /// A permission request for a file edit: the files it would change, as read (with the
    /// diff, from the same bytes) outside the lock. `None` when not read (in time).
    pub base: Option<crate::diff::Base>,
    /// When the hook arrived (`next_arrival`), before anything was read for it; `None`:
    /// as it is handled.
    pub arrival: Option<u64>,
    /// Made by the daemon from the stream of a Claude Code process it runs (`owned.rs`),
    /// not sent by a hook.
    pub owned: bool,
}

/// A stamp in the order hooks arrive at the daemon.
pub fn next_arrival() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// A denrei command's place: the turn it was typed in, and when its hook arrived.
type CmdStamp = (Option<String>, u64);

/// Ends what a revoked device has open (its connections, channels and internet attempts).
pub type CutOff = std::sync::Arc<dyn Fn(&str) + Send + Sync>;

/// Whether denrei command `b` was typed after `a`: by Codex turn ids where both are known and
/// differ, else in the order their hooks arrived.
fn typed_after(a: &CmdStamp, b: &CmdStamp) -> bool {
    if let (Some(x), Some(y)) = (&a.0, &b.0)
        && x != y
        && let Some(newer) = turn_newer(x, y)
    {
        return newer;
    }
    b.1 > a.1
}

/// The files an approved edit would change, as they were when the request was shown. An
/// allow is refused if they no longer are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileBase {
    Files(crate::diff::Base),
    /// Not read (in time): no allow can be bound to them.
    Unknown,
}

impl FileBase {
    /// What the digest binds: the files' states keyed with a secret of this daemon run, so
    /// a device can't test guesses about masked file contents against the digest.
    fn digest_value(&self) -> Value {
        use rand_core::RngCore;
        use sha2::Digest;
        static KEY: std::sync::LazyLock<[u8; 32]> = std::sync::LazyLock::new(|| {
            let mut k = [0u8; 32];
            rand_core::OsRng.fill_bytes(&mut k);
            k
        });
        let plain = match self {
            FileBase::Files(b) => json!(b),
            FileBase::Unknown => json!("unknown"),
        };
        let mut h = sha2::Sha256::new();
        h.update(*KEY);
        h.update(plain.to_string().as_bytes());
        json!(denrei_proto::ids::b64(&h.finalize()))
    }

    /// Whether every file is still as it was. Reads them: done outside the engine lock
    /// (`Engine::base_to_check`).
    pub fn holds(&self) -> bool {
        match self {
            // Only files whose content was told can vouch for an allow.
            // An edit that names no file can't be told to be the one shown.
            FileBase::Files(b) => {
                !b.is_empty()
                    && b.iter().all(|(path, state)| {
                        crate::diff::state_binds(state) && crate::diff::file_state(path) == *state
                    })
            }
            FileBase::Unknown => false,
        }
    }
}

/// An allow's check of its approval's files, made outside the lock right before the
/// command runs (`Engine::base_to_check`, `Engine::set_base_check`).
#[derive(Debug, Clone)]
pub struct BaseCheck {
    sid: String,
    n: i64,
    base: FileBase,
    holds: bool,
}

impl BaseCheck {
    /// The request it is for.
    pub fn key(&self) -> String {
        format!("{}:{}", self.sid, self.n)
    }

    /// Reads the files (blocking).
    pub fn run(&mut self) {
        self.holds = self.base.holds();
    }
}

/// A rollout path and the sandbox read from it.
pub type SandboxReading = (String, codex::Sandbox);

/// Why a Codex session may not be controlled remotely.
enum Unsafe {
    /// It runs without a sandbox: why.
    Unsandboxed(UnsafeMode),
    /// Its sandbox can't be verified.
    Unverified,
}

/// Session state a diff was computed for: rc epoch and turn generation.
pub type DiffToken = (i64, i64);

/// What the control socket should do with a hook call.
pub enum HookReply {
    /// Answer at once; `None` means no output.
    Done(Option<Value>),
    /// A `Stop` hook waiting for an instruction.
    StopWait(StopWait),
    /// Hand an instruction to the hook (two-phase: deliver, ack, confirm).
    Deliver(Delivery),
    /// A `PermissionRequest` waiting for a decision.
    PermWait(PermWait),
}

pub struct StopWait {
    pub sid: String,
    pub waiter: u64,
    pub rx: mpsc::UnboundedReceiver<WaitSignal>,
    pub deadline: Instant,
}

#[derive(Debug)]
pub struct Delivery {
    pub sid: String,
    pub waiter: u64,
    pub command_id: String,
    pub text: String,
    /// Codex `/compact`, queued as an instruction: the driver compacts the thread in place
    /// of starting a turn with `text`.
    pub compact: bool,
}

pub struct PermWait {
    pub sid: String,
    pub key: u64,
    pub rx: oneshot::Receiver<PermOutcome>,
    pub deadline: Instant,
    pub event: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitSignal {
    /// An instruction was queued: poll again.
    Wake,
    /// The wait ends with no output.
    Release,
}

/// Result of polling a waiting `Stop` hook.
pub enum StopPoll {
    Deliver(Delivery),
    Wait,
    Release,
}

#[derive(Debug)]
pub enum PermOutcome {
    Allow { updated_permissions: Option<Value> },
    Deny { message: String },
}

/// Why a device-side approval wait ended without a decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseReason {
    Timeout,
    /// The user used the Mac while an approval of a turn started there waited.
    AtTheMac,
    HookLost,
}

struct Waiter {
    id: u64,
    tx: mpsc::UnboundedSender<WaitSignal>,
    deadline: Instant,
    /// The instruction handed to this waiter and not yet acknowledged.
    delivering: Option<String>,
    /// The turn whose `Stop` hook waits (Codex names it).
    turn: Option<String>,
}

struct Approval {
    key: u64,
    /// Assigned when the request is shown on devices. Held requests have none.
    n: Option<i64>,
    turn_gen: i64,
    tool: String,
    input: Value,
    suggestions: Option<Value>,
    tool_use_id: Option<String>,
    summary: String,
    diff: Option<String>,
    command: Option<String>,
    /// The directory the tool would run in (Codex sends it with each request).
    cwd: Option<String>,
    displayable: bool,
    wait_until: i64,
    device_open: bool,
    tx: Option<oneshot::Sender<PermOutcome>>,
    /// The digest of the masked input devices were shown (`approval.requested`).
    digest: Option<String>,
    /// A file edit: its files when the request was shown.
    base: Option<FileBase>,
    /// Codex: a subagent's request, the subagent's rollout, whose sandbox an allow is checked
    /// against. A request of the session's own agent is checked against the session's.
    rollout: Option<String>,
    /// A background subagent's: the turn's end leaves it open (`Engine::aside_turn`).
    aside: bool,
}

/// Codex: what becomes of a device's allow after its final check (`finish_allow`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AllowCheck {
    /// It goes to the hook.
    Allow,
    /// The turn is stopping: the hook gets this denial instead.
    Deny(String),
    /// The hook gets no decision, so the agent asks at the PC.
    HandBack,
}

/// Codex: a device's allow on its way to the waiting hook. It counts (is recorded and
/// shown as decided) only once the sandbox, read right before the hand-over, still holds.
struct Allowing {
    key: u64,
    n: i64,
    rc_epoch: i64,
    turn_gen: i64,
    /// The request's rollout (`Approval::rollout`).
    rollout: Option<String>,
    rec: ApprovalRec,
    resolution: ApprovalResolution,
    by: String,
}

struct InflightTool {
    tool_use_id: Option<String>,
    name: String,
    input: Value,
    agent_id: Option<String>,
}

/// `HookCall::turn_gen` of a `SessionEnd` that arrived before its session was known.
pub const NO_SESSION_GEN: i64 = i64::MIN;

/// Requests left to the PC kept per session (`Session::make_room`).
const MAX_HANDED_BACK: usize = 32;

/// Requests waiting on devices per session; more are left to the PC.
const MAX_WAITING: usize = 32;

pub struct Session {
    pub rec: SessionRec,
    queue: VecDeque<PromptRec>,
    waiter: Option<Waiter>,
    approvals: Vec<Approval>,
    inflight: Vec<InflightTool>,
    /// The one-line turn that answers `on`: not mirrored.
    on_turn: bool,
    last_final: Option<String>,
    sent_summary: Option<SessionSummary>,
    /// Codex: an instruction handed to the `Stop` hook and the turn it continues, until a
    /// later hook shows whether Codex continued with it.
    sent: Option<(PromptRec, Option<String>)>,
    /// Codex: the rollout the latest hook named (`None` when it named none).
    rollout: Option<String>,
    /// Codex: the sandbox last read from a rollout, off the engine lock.
    sandbox: Option<SandboxReading>,
    /// Codex: allows from devices awaiting the final sandbox check (`finish_allow`).
    allowing: Vec<Allowing>,
    /// The seq of the event that started the latest turn at the PC: a reply to an earlier
    /// event is refused. After a restart, read from the log (`Store::pc_turn_start`).
    pc_turn_seq: i64,
    /// Queued replies bound to an event (`after_seq`): dropped when a turn starts at the
    /// PC before they are delivered. In memory only: a restart discards the queue.
    bound: HashSet<String>,
    /// The seq of the latest `session.connected` or `session.disconnected` (in memory).
    conn_seq: i64,
    /// Codex: the turn an `Interrupt` ended (in memory), whose late `Stop` ends nothing.
    interrupted: Option<String>,
    /// Launched sessions: the launch (`launches.rs`).
    launch: Option<denrei_proto::LaunchRef>,
    /// The stops each sender sent, by its own clock, and when each was taken (the
    /// daemon's clock; a restart's time after one): an instruction it sent before one that
    /// arrives after it (a sealed command can overtake another) is refused, for as long as
    /// such an instruction could still be accepted (`stop_window`). Only the stops that no
    /// later-taken stop with a later send time covers are kept.
    stops: HashMap<String, Vec<(i64, i64)>>,
    /// The text the transcript of the running turn ended with when last read between hooks,
    /// held back while it may be the final reply (`apply_tail`). In memory only.
    tail_hold: Option<TailHold>,
    /// The transcript wasn't there when last read between hooks: it isn't read that way
    /// again until a hook reads it or a new turn starts.
    tail_gone: bool,
    /// Claude Code: the background tasks the latest `Stop` reported as running (in memory).
    background: Vec<denrei_proto::BackgroundTask>,
    /// The subagents running now, from `SubagentStart` and `SubagentStop` (in memory).
    subagents: Vec<denrei_proto::Subagent>,
    /// No turn runs: the one shown as awaiting approval only stands for what background
    /// subagents ask for (`Engine::aside_turn`).
    aside: bool,
    /// The generation a turn of the agent's own background work followed
    /// (`Engine::background_turn`).
    background_from: Option<i64>,
    /// When (`Engine::hook_arrival`) the `Stop` that ended the latest turn arrived.
    idle_since: u64,
    /// Claude Code: prompt ids that are the current turn's too (with the turn's generation):
    /// those before a task notification became the turn's latest prompt, the latest last.
    /// Hooks that came in before it still name one of them.
    prompts_before: Option<(i64, Vec<String>)>,
    /// A Codex thread the daemon runs: the device whose stop waits for its driver to send
    /// the interrupt, and the generation it stops (in memory). The approvals the stop
    /// denies are denied only once the interrupt is sent (`codex_interrupt_sent`), so a stop
    /// that isn't sent leaves them open.
    stop_denies: Option<(String, i64)>,
    /// An owned conversation open at the Mac, followed there (`Engine::apply_mac_tail`):
    /// the exchange read is one whose prompt was a device's, shown already, so its replies
    /// are too (in memory).
    mac_echo: bool,
}

/// Text held back at the end of a transcript (`Session::tail_hold`).
#[derive(Debug, Clone)]
struct TailHold {
    /// Where it starts: the session's offset while it is held.
    at: u64,
    /// The length of the transcript when it was read.
    end: u64,
    /// The file and its length as read, when the read ended at its end.
    file: Option<transcript::Known>,
    /// The mark of `end`.
    end_mark: Option<String>,
    texts: Vec<String>,
    /// When it was first seen there.
    since: Instant,
}

impl Session {
    fn new(rec: SessionRec) -> Self {
        let rollout = rec.transcript_path.clone();
        let pc_turn_seq = rec.last_seq;
        // A launch's check turn stays one across a restart: not mirrored, no tools.
        let on_turn = rec.check_turn;
        Self {
            rec,
            queue: VecDeque::new(),
            waiter: None,
            approvals: Vec::new(),
            inflight: Vec::new(),
            on_turn,
            last_final: None,
            sent_summary: None,
            sent: None,
            rollout,
            sandbox: None,
            allowing: Vec::new(),
            pc_turn_seq,
            bound: HashSet::new(),
            conn_seq: 0,
            interrupted: None,
            launch: None,
            stops: HashMap::new(),
            tail_hold: None,
            tail_gone: false,
            background: Vec::new(),
            subagents: Vec::new(),
            aside: false,
            background_from: None,
            idle_since: 0,
            prompts_before: None,
            stop_denies: None,
            mac_echo: false,
        }
    }

    /// The title of its own it has: the stored one, unless that is only its directory's name
    /// (`history::is_dir_name`).
    fn own_title(&self) -> Option<&str> {
        self.rec
            .title
            .as_deref()
            .filter(|t| !crate::launch::history::is_dir_name(t, &self.rec.cwd))
    }

    pub fn summary(&self) -> SessionSummary {
        SessionSummary {
            id: self.rec.id.clone(),
            agent: self.rec.agent,
            cwd: self.rec.cwd.clone(),
            label: self.rec.label.clone(),
            title: self.rec.title.clone(),
            surface: self.rec.surface,
            rc: self.rec.rc,
            status: self.rec.status,
            turn: self.rec.turn,
            synced: self.rec.synced,
            queue: self.queue.len(),
            last_seq: self.rec.last_seq,
            launch: self.launch.clone(),
            background: self.background.clone(),
            turn_gen: self.rec.turn_gen,
            aside: self.aside,
            subagents: self.subagents.clone(),
        }
    }

    fn turn_active(&self) -> bool {
        matches!(
            self.rec.turn,
            TurnState::Running | TurnState::AwaitingApproval
        )
    }

    /// Its transcript is read between hooks: rc on, a turn that runs (or is stopping) and
    /// is mirrored, known since the daemon started (`synced`: a turn from before a restart
    /// may have ended meanwhile), and a transcript that was there when last read.
    fn tail_followed(&self) -> bool {
        self.rec.rc
            && self.rec.synced
            && self.rec.status == SessionStatus::Active
            && (self.turn_active() || self.rec.turn == TurnState::Stopping)
            && !self.on_turn
            && !self.rec.check_turn
            && !self.tail_gone
            && self.rec.transcript_path.is_some()
    }

    /// Approvals still pending: open on devices, handed back to the PC, or shown only at the
    /// PC. A deferred stop waits for them.
    /// Requests the PC decides are kept until their tool runs, which one denied there
    /// never does: past a bound, the oldest is forgotten.
    /// Returns the record that closes it in the store, if it was stored.
    fn make_room(&mut self) -> Option<ApprovalRec> {
        if self.approvals.iter().filter(|a| !a.device_open).count() < MAX_HANDED_BACK {
            return None;
        }
        let i = self.approvals.iter().position(|a| !a.device_open)?;
        let a = self.approvals.remove(i);
        a.n?;
        Some(Engine::approval_rec(&self.rec.id, &a, "expired"))
    }

    fn open_or_handed_back(&self) -> usize {
        self.approvals
            .iter()
            .filter(|a| a.n.is_some() || !a.device_open)
            .count()
    }

    fn open_approval(&self) -> Option<&Approval> {
        self.approvals
            .iter()
            .find(|a| a.n.is_some() && a.device_open)
    }
}

pub struct Engine {
    cfg: Config,
    store: Store,
    /// Devices revoked while the daemon runs: their open channels get nothing more.
    revoked_devices: HashSet<String>,
    /// Bumped whenever a device is added, taken back or revoked, so a channel rechecks its
    /// device only then.
    device_epoch: u64,
    /// Paired devices last refused for a revision this daemon doesn't speak, by id, until
    /// one of their channels is served: the Mac app's menu and `denrei status` name them.
    /// Kept in the database too (`outdated_devices`), and read from it at start.
    outdated: BTreeMap<String, devices::Outdated>,
    /// Devices whose note in the database may differ from `outdated`: a write of it failed,
    /// and is tried again at the device's next refusal or channel.
    outdated_unsaved: HashSet<String>,
    /// The last pairing whose answer was written (device id, `added_at`).
    answered_enrollment: Option<(String, i64)>,
    /// Ends what a revoked device still has open (connections, channels, internet
    /// attempts), with the engine locked: set by the daemon (`set_cut_off`).
    cut_off: Option<CutOff>,
    redactor: Redactor,
    sessions: HashMap<String, Session>,
    host_seq: i64,
    events: broadcast::Sender<Event>,
    /// Bumped when host details that open channels carry change (the discovery key).
    host_changes: tokio::sync::watch::Sender<u64>,
    pending_events: Vec<Event>,
    /// Approval answers, released to the waiting hooks only once the decision is stored.
    outbox: Vec<(oneshot::Sender<PermOutcome>, PermOutcome)>,
    ops: Vec<StoreOp>,
    dirty: HashSet<String>,
    next_id: u64,
    /// `prompt_id` of the last denrei command handled per session, so its second copy is ignored.
    handled_commands: HashMap<String, String>,
    /// Codex: the sandbox read for the hook being handled.
    hook_sandbox: Option<SandboxReading>,
    /// The last prompt of the transcript of the session whose Stop is being handled, read
    /// off the lock when it may end a launch's check turn (`last_prompt_wanted`).
    hook_last_prompt: Option<String>,
    /// The transcript read for the current hook (`HookCall::transcript`).
    hook_transcript: Option<transcript::Reading>,
    /// The turn generation when the current hook arrived (`HookCall::turn_gen`).
    hook_turn_gen: Option<i64>,
    /// When the current hook arrived (`HookCall::arrival`).
    hook_arrival: u64,
    /// Codex: the current `Stop` ended the turn without the instruction handed to it.
    hook_discarded: bool,
    /// The base of the approval being shown, for its digest (`emit`).
    approval_base: Option<Value>,
    /// The current command's check of an approval's files (`set_base_check`).
    base_checked: Option<BaseCheck>,
    /// The latest rc off typed at the PC in each session, known or not yet (in memory):
    /// an rc on typed before it, handled late, doesn't undo it.
    rc_off_typed: HashMap<String, CmdStamp>,
    /// Device decisions on their way to their hooks, by approval key: what was recorded,
    /// until the hook took it (`decision_delivered`, `decision_undelivered`).
    handed_over: VecDeque<(u64, i64, ApprovalRec)>,
    /// Events made while recovering from a restart, before anything could follow them.
    recovered: Vec<Event>,
    /// Open channels, of paired devices and local clients: counted in the agents' `on` and
    /// `status` lines.
    channels: std::collections::HashSet<u64>,
    /// The id of the last channel opened.
    channel_next: u64,
    /// The last write to the database failed. Device commands are refused until a write
    /// succeeds again, so nothing is acknowledged that a restart would forget.
    store_failed: bool,
    /// Set at shutdown: nothing is written after it.
    stopped: bool,
    /// The host keys, while the relay runs: they sign the paired devices' grants.
    relay_keys: Option<std::sync::Arc<crate::keys::HostKeys>>,
    /// The Mac is a hub, with its internet path running: its `welcome` says so.
    hub: bool,
    /// The local path's port, while it listens: `welcome` lists the Mac's addresses with it.
    local_port: Option<u16>,
    /// Bumped when a turn whose transcript is read between hooks starts while none was
    /// (`tails_wanted`).
    tail_changes: tokio::sync::watch::Sender<u64>,
    /// The last `tails_wanted` found transcripts to read.
    tails_followed: bool,
    /// Where the next `tails_wanted` starts among the sessions to read, so that each gets its
    /// turn when there are more than `MAX_TAILS`.
    tails_next: usize,
    /// Launches from devices, by id (`launches.rs`).
    launches: HashMap<String, launches::Launch>,
    /// What the launch runner is to do once the state behind it is stored.
    launch_actions: Vec<crate::launch::Action>,
    launch_tx: Option<mpsc::UnboundedSender<crate::launch::Action>>,
    /// What the driver of owned processes is to do once the state behind it is stored
    /// (`owned.rs`).
    owned_actions: Vec<crate::owned::OwnedAction>,
    owned_tx: Option<mpsc::UnboundedSender<crate::owned::OwnedAction>>,
    /// The sessions' side chats (`side.rs`).
    side: side::SideChats,
    /// The last process number given (`crate::owned::Spawn::run`): unique among all the
    /// daemon's processes while it runs, which is as long as any of them is driven.
    owned_last_run: u64,
    /// Claude Code conversations being handed to a terminal at the Mac (`denrei resume`),
    /// by session: no process starts for one meanwhile (`mac.rs`).
    mac_handoffs: HashMap<String, mac::Handoff>,
    /// Claude Code's session records as a request of the Mac's read them off the lock
    /// (`mac::MacSeen`), while it is handled: looked at in place of reading them under the
    /// lock (`owned_check_free`). `Some(None)`: they couldn't be read.
    /// The conversations a device went on with that a terminal at the Mac had open, lately: denrei
    /// for Mac says so there (`continued`).
    continued: std::collections::VecDeque<mac::Continued>,
    records_seen: Option<Option<Vec<crate::owned::mac::Live>>>,
    /// The agents' commands (Claude Code, Codex) as that request found them.
    mac_programs: (Option<String>, Option<String>),
    /// What the current launch command read off the lock (`set_launch_reads`).
    launch_reads: Option<crate::launch::Reads>,
    /// The agents' commands, for what launch commands read off the lock (`set_launch_bins`).
    launch_bins: Option<crate::launch::Bins>,
    /// The command being run: when its channel received it, and the channel's clock offset
    /// (`set_command_clock`).
    command_clock: Option<(i64, i64)>,
    /// Where the agents keep their history.
    locations: crate::launch::Locations,
    /// Codex's model catalog: settings are checked against what it last read
    /// (`set_codex_models`).
    codex_models: std::sync::Arc<crate::launch::models::Catalog>,
    /// Claude Code's model catalog, from its answer to `initialize` (`set_claude_models`).
    claude_catalog: std::sync::Arc<crate::launch::models::Catalog>,
    /// The agents' slash commands by directory (`set_command_lists`).
    command_lists: std::sync::Arc<crate::launch::slash::Lists>,
    /// What runs besides the turn in the sessions the daemon runs, by session.
    tasks: HashMap<String, tasks::Live>,
    /// What each of the latest `task.stop`s of all ended, by its `command_id`: a retry ends no
    /// more than that.
    task_stops: VecDeque<(String, Vec<String>)>,
    /// Uploads and the agents' images, by id (`attachments.rs`), and where their files are.
    attachments: attachments::Attachments,
    attachments_dir: Option<std::path::PathBuf>,
    /// Which directory that is.
    attachments_dir_id: Option<crate::attach::FileId>,
    /// The file the `PreToolUse` being handled reads, checked off the lock.
    hook_read: Option<crate::attach::ReadCheck>,
    /// The image of the `PostToolUse` being handled, read off the lock.
    hook_image: Option<attachments::ImageRead>,
    /// The files tools were about to read, by session and tool use: an image a tool shows is
    /// taken from the file only if it is still the one checked then (`image_wanted`).
    pre_reads: std::collections::VecDeque<(String, String, crate::attach::FileStat)>,
    /// The last token of an attachment operation run off the lock.
    attach_token: u64,
}

fn s_str<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

fn block(reason: impl Into<String>) -> Option<Value> {
    Some(json!({"decision": "block", "reason": reason.into()}))
}

/// `t` masked: its English and every value of its detail. When masking changed the English,
/// the detail goes: a pattern may match across the wording and a value, which masking the
/// value alone wouldn't hide.
fn mask_text(redactor: &crate::redact::Redactor, t: &Text) -> Text {
    let english = redactor.text(t.english());
    let detail = t.detail().filter(|_| english == t.english()).map(|d| {
        let mut d = d.clone();
        redactor.value(&mut d);
        d
    });
    Text::from_parts(english, detail)
}

/// The detail of a diff that is one of the daemon's own markers for one not shown; never of
/// Codex's patch, which is the agent's text. A marker on more than one line (a path with a
/// newline) has none, and is shown as it is.
fn diff_detail(tool: &str, diff: Option<&str>) -> Option<Value> {
    if tool == "apply_patch" {
        return None;
    }
    Text::diff_summary(diff?)?.into_parts().1
}

/// Drops from `masked` each detail whose text masking changed, as `mask_text` does.
fn drop_masked_details(before: &EventBody, masked: &mut EventBody) {
    use EventBody as E;
    let detail = match (before, masked) {
        (
            E::PromptState { reason: a, .. },
            E::PromptState {
                reason: b, detail, ..
            },
        )
        | (
            E::LaunchUpdated(denrei_proto::LaunchInfo { reason: a, .. }),
            E::LaunchUpdated(denrei_proto::LaunchInfo {
                reason: b, detail, ..
            }),
        ) if a != b => detail,
        (
            E::SessionDisconnected { reason: a, .. },
            E::SessionDisconnected {
                reason: b, detail, ..
            },
        )
        | (
            E::Notice { text: a, .. },
            E::Notice {
                text: b, detail, ..
            },
        ) if a != b => detail,
        (
            E::ApprovalRequested { diff: a, .. },
            E::ApprovalRequested {
                diff: b,
                diff_detail,
                ..
            },
        )
        | (
            E::ToolStarted { diff: a, .. },
            E::ToolStarted {
                diff: b,
                diff_detail,
                ..
            },
        ) if a != b => diff_detail,
        _ => return,
    };
    *detail = None;
}

/// The result for a `command_id` another device or client already used.
fn in_use(command_id: &str) -> CommandResult {
    CommandResult::err(
        command_id,
        "bad_request",
        Text::plain("this command_id was already used by another device"),
    )
}

/// How large an instruction and its previews may be together in a `message.user`, below
/// the 256 KiB of an application message.
const MESSAGE_WITH_PREVIEWS: usize = 192 * 1024;

/// A `Read` of an attachment of the session, and of any other file in the attachments
/// directory.
const READ_ALLOWED: &str = "denrei: an image attached to this session";
pub(super) const READ_DENIED: &str = "denrei: this file isn't an attachment of this session";
/// A file a session the daemon runs is to read couldn't be looked up in time.
pub(super) const READ_UNCHECKED: &str =
    "denrei: this file couldn't be checked in time; try reading it again";

/// Allows a `Read` of `file` (resolved), the input otherwise as it was: the tool reads the
/// file that was checked even if a link on the way changes.
fn allow_read(reason: &str, input: &Value, file: &std::path::Path) -> Option<Value> {
    let mut tool_input = input
        .get("tool_input")
        .cloned()
        .unwrap_or_else(|| json!({}));
    if let Some(m) = tool_input.as_object_mut() {
        m.insert("file_path".into(), json!(file.display().to_string()));
    }
    Some(json!({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "allow",
        "permissionDecisionReason": reason,
        "updatedInput": tool_input,
    }}))
}

fn deny_tool(reason: &str) -> Option<Value> {
    Some(json!({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": reason,
    }}))
}

/// The hook output for a permission decision.
pub fn permission_output(outcome: &PermOutcome) -> Value {
    let decision = match outcome {
        PermOutcome::Allow {
            updated_permissions: Some(p),
        } => json!({"behavior": "allow", "updatedPermissions": p}),
        PermOutcome::Allow {
            updated_permissions: None,
        } => json!({"behavior": "allow"}),
        PermOutcome::Deny { message } => json!({"behavior": "deny", "message": message}),
    };
    json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest", "decision": decision}})
}

/// The input field that names the denrei command a Codex desktop-app skill link stands for.
pub const DENREI_SKILL: &str = "denrei_skill";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DenreiCommand {
    On,
    Off,
    Status,
}

fn parse_denrei_command(agent: Agent, event: &str, input: &Value) -> Option<DenreiCommand> {
    let name = if event == "UserPromptExpansion" {
        s_str(input, "command_name")?.to_owned()
    } else {
        let prompt = s_str(input, "prompt")?.trim();
        // The Codex desktop app sends a skill as a link to its SKILL.md, which `denrei_skill`
        // names the command of.
        let link = (agent == Agent::Codex)
            .then(|| s_str(input, DENREI_SKILL))
            .flatten()
            .filter(|_| codex::skill_link(prompt).is_some());
        match link {
            Some(name) => name.to_owned(),
            None => {
                let word = prompt.split_whitespace().next()?;
                let word = word.strip_prefix('/').or_else(|| word.strip_prefix('$'))?;
                word.to_owned()
            }
        }
    };
    match name.as_str() {
        "denrei:on" => Some(DenreiCommand::On),
        "denrei:off" => Some(DenreiCommand::Off),
        "denrei:status" => Some(DenreiCommand::Status),
        _ => None,
    }
}

/// Whether a hook input names one of denrei's commands. Nothing outside the engine asks.
pub fn is_denrei_command(agent: Agent, event: &str, input: &Value) -> bool {
    matches!(event, "UserPromptExpansion" | "UserPromptSubmit")
        && parse_denrei_command(agent, event, input).is_some()
}

/// How denrei's command `name` is typed in `agent`: `/denrei:on` or `$denrei:on`.
fn spelled(agent: Agent, name: &str) -> String {
    match agent {
        Agent::Claude => format!("/denrei:{name}"),
        Agent::Codex => format!("$denrei:{name}"),
    }
}

/// Whether a Codex `PermissionRequest` input is the input of an earlier `PreToolUse`: Codex
/// adds fields such as `description` (why it asks), so the request may carry more keys.
fn same_tool_input(agent: Agent, requested: &Value, started: &Value) -> bool {
    match (agent, requested, started) {
        (Agent::Codex, Value::Object(r), Value::Object(s)) => {
            !s.is_empty() && s.iter().all(|(k, v)| r.get(k) == Some(v))
        }
        _ => requested == started,
    }
}

/// Top-level event fields that are never rewritten by masking: ids that route and correlate
/// messages, and protocol enums (a custom pattern matching one would only get the event
/// withheld).
const ROUTING_KEYS: &[&str] = &[
    "kind",
    "s",
    "command_id",
    "tool_use_id",
    "id",
    "origin",
    "by",
    "state",
    "level",
    "code",
    "decision",
    "options",
    "agent",
    "surface",
    "status",
    "turn",
    "digest",
    "launch",
    "session",
    "side",
];

fn session_key(agent: Agent, input: &Value) -> Option<String> {
    let id = s_str(input, "session_id").filter(|s| !s.is_empty())?;
    Some(format!("{}:{id}", agent.as_str()))
}

/// What **Allow for this session** grants: Claude's permission suggestions, kept for the
/// session (`destination: session`). Codex offers none.
fn session_rules(agent: Agent, suggestions: Option<&Value>) -> Option<Value> {
    match (agent, suggestions) {
        (Agent::Claude, Some(Value::Array(list))) if !list.is_empty() => Some(Value::Array(
            list.iter()
                .map(|sug| {
                    let mut sug = sug.clone();
                    if let Some(o) = sug.as_object_mut() {
                        o.insert("destination".into(), json!("session"));
                    }
                    sug
                })
                .collect(),
        )),
        _ => None,
    }
}

/// Whether Codex turn id `b` is newer than `a`, when both are UUIDv7 (ordered by time).
fn turn_newer(a: &str, b: &str) -> Option<bool> {
    let v7 = |s: &str| {
        s.len() == 36
            && s.as_bytes()[14] == b'7'
            && s.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-')
    };
    (v7(a) && v7(b)).then(|| b.to_ascii_lowercase() > a.to_ascii_lowercase())
}

fn prompt_id(input: &Value) -> Option<String> {
    s_str(input, "prompt_id")
        .or_else(|| s_str(input, "turn_id"))
        .map(str::to_owned)
}

/// Codex: the rollout a subagent's hook names (its own), or `None` for a hook of the
/// session's own agent. A subagent's hook with no rollout names `""`, which no reading
/// matches.
fn subagent_rollout(agent: Agent, input: &Value) -> Option<&str> {
    (agent == Agent::Codex && s_str(input, "agent_id").is_some_and(|a| !a.is_empty()))
        .then(|| s_str(input, "transcript_path").unwrap_or(""))
}

/// JSON pointers the hook client left out because they were too large.
fn omitted(input: &Value) -> Vec<String> {
    input
        .get("denrei_omitted")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Shortens long strings inside a tool input for display.
fn display_input(v: &Value) -> Value {
    match v {
        Value::String(s) if s.len() > 16 * 1024 => {
            Value::String(format!("{}… ({} bytes)", truncate_chars(s, 4000), s.len()))
        }
        Value::Array(a) => Value::Array(a.iter().map(display_input).collect()),
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, v)| (k.clone(), display_input(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

impl Engine {
    pub fn new(cfg: Config, store: Store) -> anyhow::Result<Self> {
        let redactor = Redactor::new(&cfg.redact_extra_patterns)?;
        let (events, _) = broadcast::channel(4096);
        let host_seq = store.max_host_seq()?;
        let mut engine = Self {
            cfg,
            store,
            redactor,
            sessions: HashMap::new(),
            host_seq,
            events,
            host_changes: tokio::sync::watch::Sender::new(0),
            pending_events: Vec::new(),
            outbox: Vec::new(),
            revoked_devices: HashSet::new(),
            device_epoch: 0,
            outdated: BTreeMap::new(),
            outdated_unsaved: HashSet::new(),
            answered_enrollment: None,
            cut_off: None,
            ops: Vec::new(),
            dirty: HashSet::new(),
            next_id: 1,
            handled_commands: HashMap::new(),
            hook_sandbox: None,
            hook_last_prompt: None,
            attachments: attachments::Attachments::default(),
            attachments_dir: None,
            attachments_dir_id: None,
            hook_read: None,
            hook_image: None,
            pre_reads: std::collections::VecDeque::new(),
            attach_token: 0,
            hook_transcript: None,
            hook_turn_gen: None,
            hook_arrival: 0,
            hook_discarded: false,
            approval_base: None,
            base_checked: None,
            handed_over: VecDeque::new(),
            rc_off_typed: HashMap::new(),
            recovered: Vec::new(),
            channels: std::collections::HashSet::new(),
            channel_next: 0,
            relay_keys: None,
            hub: false,
            local_port: None,
            store_failed: false,
            stopped: false,
            tail_changes: tokio::sync::watch::Sender::new(0),
            tails_followed: false,
            tails_next: 0,
            launches: HashMap::new(),
            launch_actions: Vec::new(),
            launch_tx: None,
            owned_actions: Vec::new(),
            owned_tx: None,
            side: side::SideChats::default(),
            owned_last_run: 0,
            mac_handoffs: HashMap::new(),
            continued: Default::default(),
            records_seen: None,
            mac_programs: (None, None),
            launch_reads: None,
            launch_bins: None,
            command_clock: None,
            locations: crate::launch::Locations::from_env(),
            codex_models: std::sync::Arc::new(crate::launch::models::Catalog::none()),
            claude_catalog: std::sync::Arc::new(crate::launch::models::Catalog::none()),
            command_lists: std::sync::Arc::new(crate::launch::slash::Lists::none()),
            tasks: HashMap::new(),
            task_stops: VecDeque::new(),
        };
        engine.recover()?;
        engine.recover_enrollment()?;
        engine.load_outdated();
        Ok(engine)
    }

    /// As with `attach.allow_unsafe_modes`.
    #[cfg(test)]
    pub fn allow_unsafe_modes(&mut self) {
        self.cfg.allow_unsafe_modes = true;
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    /// Changes when host details that open channels carry change.
    pub fn watch_host(&self) -> tokio::sync::watch::Receiver<u64> {
        self.host_changes.subscribe()
    }

    pub fn host_name(&self) -> &str {
        &self.cfg.host_name
    }

    pub fn session(&self, sid: &str) -> Option<SessionSummary> {
        self.sessions.get(sid).map(Session::summary)
    }

    pub fn summaries(&self) -> Vec<SessionSummary> {
        let mut v: Vec<_> = self
            .sessions
            .values()
            .filter(|s| s.rec.status == SessionStatus::Active)
            .map(Session::summary)
            .collect();
        v.sort_by_key(|s| std::cmp::Reverse(self.sessions[&s.id].rec.last_active_at));
        v
    }

    fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    // ---------------------------------------------------------------- restart recovery

    /// docs/spec/03-session-lifecycle.md#daemon-restart
    fn recover(&mut self) -> anyhow::Result<()> {
        for rec in self.store.load_sessions()? {
            let mut s = Session::new(rec);
            // Where the latest PC turn started, from the log; its last event if the log no
            // longer says.
            if let Some(seq) = self.store.pc_turn_start(&s.rec.id)? {
                s.pc_turn_seq = seq;
            }
            self.sessions.insert(s.rec.id.clone(), s);
        }
        let now = now_ms();
        for (sid, owner, sent_at) in self.store.stops()? {
            if let Some(s) = self.sessions.get_mut(&sid) {
                s.stops.insert(owner, vec![(sent_at, now)]);
            }
        }
        let ids: Vec<String> = self.sessions.keys().cloned().collect();
        for sid in &ids {
            let s = self.sessions.get_mut(sid).expect("listed");
            if s.rec.status != SessionStatus::Active {
                continue;
            }
            s.rec.synced = false;
            if s.rec.stop_requested {
                s.rec.stop_requested = false;
                s.rec.turn = TurnState::Stopping;
            }
            self.dirty.insert(sid.clone());
            self.report_unknown_delivery(sid);
        }
        for sid in &ids {
            self.recover_side(sid)?;
        }
        for a in self.store.pending_approvals()? {
            self.ops.push(StoreOp::Approval(ApprovalRec {
                status: "expired",
                device_open: false,
                ..a.clone()
            }));
            if self.sessions.contains_key(&a.session_id) {
                self.emit(
                    &a.session_id,
                    EventBody::ApprovalResolved {
                        n: a.seq,
                        decision: ApprovalResolution::Expired,
                        by: None,
                    },
                );
            }
        }
        // Decided on a device, but the daemon stopped before the hook took it: the agent
        // never had it.
        for a in self.store.undelivered_approvals()? {
            self.ops.push(StoreOp::Approval(a.clone()));
            self.ops.push(StoreOp::Handoff {
                session_id: a.session_id.clone(),
                seq: a.seq,
                open: false,
            });
            if self.sessions.contains_key(&a.session_id) {
                self.emit(
                    &a.session_id,
                    EventBody::ApprovalResolved {
                        n: a.seq,
                        decision: ApprovalResolution::Expired,
                        by: None,
                    },
                );
            }
        }
        for p in self.store.queued_prompts()? {
            self.ops.push(StoreOp::Prompt(PromptRec {
                state: PromptRowState::Discarded,
                ..p.clone()
            }));
            if self.sessions.contains_key(&p.session_id) {
                self.emit(
                    &p.session_id,
                    EventBody::prompt_state(
                        p.command_id.clone(),
                        PromptState::Discarded,
                        Some(Text::daemon_restarted()),
                        None,
                    ),
                );
            }
        }
        for sid in &ids {
            if let Some(s) = self.sessions.get_mut(sid)
                && s.rec.status == SessionStatus::Active
                && s.rec.turn == TurnState::AwaitingApproval
            {
                s.rec.turn = TurnState::Running;
            }
        }
        self.recover_launches()?;
        self.recover_attachments()?;
        self.recover_tasks()?;
        self.recovered = self.pending_events.clone();
        self.commit();
        if self.store_failed {
            anyhow::bail!("cannot write the recovered state to the database");
        }
        Ok(())
    }

    /// Ends the sessions of terminals and the desktop app that the database holds from a
    /// daemon that followed them by the agents' hooks (docs/spec/03-session-lifecycle.md#daemon-restart).
    /// Nothing reports of them any more: a session that was connected is shown as ended, with
    /// why, and its conversation can be resumed from a device once it is closed at the Mac.
    /// Called once, as the daemon starts.
    pub fn end_attached_sessions(&mut self) {
        let mut attached: Vec<(i64, String)> = self
            .sessions
            .iter()
            .filter(|(sid, s)| {
                // One the daemon ran, ended before the restart, isn't touched: what is left of
                // its process is dealt with by its launch.
                let ran_here = s
                    .launch
                    .as_ref()
                    .and_then(|l| self.launches.get(&l.id))
                    .is_some_and(|l| l.rec.owned);
                s.rec.status == SessionStatus::Active
                    && !self.is_owned(sid)
                    && (s.rec.rc || !ran_here)
            })
            .map(|(sid, s)| (s.rec.last_active_at, sid.clone()))
            .collect();
        // They all end now, and stay listed in the order they were last used in.
        attached.sort();
        let (now, mut newer) = (now_ms(), attached.len() as i64);
        for (_, sid) in attached {
            newer -= 1;
            let Some(s) = self.sessions.get_mut(&sid) else {
                continue;
            };
            let connected = s.rec.rc;
            // A turn of Claude Code's under way was mirrored up to here, its prompt first: what
            // it says from here on is the rest of its reply, which a catch-up shows as the
            // conversation is resumed. (One that is over was mirrored to its end.)
            if connected
                && s.rec.agent == Agent::Claude
                && s.rec.turn != TurnState::Idle
                && s.rec.transcript_offset != transcript::FROM_THE_END
            {
                s.rec.transcript_reply_at = Some(s.rec.transcript_offset);
            }
            // No hook brings what these wait for.
            s.rec.synced = true;
            s.rec.stop_requested = false;
            s.rec.check_turn = false;
            self.dirty.insert(sid.clone());
            if connected {
                tracing::info!(sid, "ended a session of a terminal at the Mac");
                self.rc_off(&sid, Origin::Pc, Text::started_at_mac());
                if let Some(s) = self.sessions.get_mut(&sid) {
                    s.rec.last_active_at = now - newer;
                }
            }
            self.set_turn(&sid, TurnState::Idle, None);
        }
        self.commit();
    }

    // ---------------------------------------------------------------- events and persistence

    fn emit(&mut self, sid: &str, body: EventBody) {
        let seq = if sid.is_empty() {
            self.host_seq += 1;
            self.host_seq
        } else {
            let Some(s) = self.sessions.get_mut(sid) else {
                return;
            };
            s.rec.last_seq += 1;
            if matches!(
                body,
                EventBody::SessionConnected { .. } | EventBody::SessionDisconnected { .. }
            ) {
                s.conn_seq = s.rec.last_seq;
            }
            self.dirty.insert(sid.to_owned());
            s.rec.last_seq
        };
        self.side.logged(sid, seq, &body);
        let mut ev = Event {
            s: sid.to_owned(),
            seq,
            at: now_ms(),
            body,
        };
        // `by` is an enum in session events but a device name in approval events.
        let keep: Vec<&str> = ROUTING_KEYS
            .iter()
            .copied()
            .filter(|k| !(*k == "by" && matches!(ev.body, EventBody::ApprovalResolved { .. })))
            .collect();
        let raw_rules = match &ev.body {
            EventBody::ApprovalRequested { session_rules, .. } => session_rules.clone(),
            _ => None,
        };
        // Images aren't masked: a pattern could match inside a preview's base64.
        let images = match &mut ev.body {
            EventBody::MessageUser { attachments, .. } => (std::mem::take(attachments), None),
            EventBody::ToolFinished { image, .. } => (Vec::new(), image.take()),
            _ => (Vec::new(), None),
        };
        let masked = serde_json::to_value(&ev.body).ok().and_then(|mut v| {
            self.redactor.value_keeping(&mut v, &keep);
            serde_json::from_value::<EventBody>(v).ok()
        });
        match masked {
            Some(mut m) => {
                drop_masked_details(&ev.body, &mut m);
                if let EventBody::ApprovalRequested {
                    input,
                    session_rules,
                    session_rules_partial,
                    digest,
                    ..
                } = &mut m
                {
                    // Masking hid part of what Allow for this session adds.
                    *session_rules_partial = *session_rules != raw_rules;
                    *digest = Some(approval_digest(
                        input,
                        session_rules.as_ref(),
                        self.approval_base.take().as_ref(),
                    ));
                }
                match &mut m {
                    EventBody::MessageUser { attachments, .. } => *attachments = images.0,
                    EventBody::ToolFinished { image, .. } => *image = images.1,
                    _ => {}
                }
                ev.body = m
            }
            None => {
                // A custom pattern changed the event's structure: withhold it.
                ev.body = EventBody::notice(
                    NoticeLevel::Warn,
                    "event.withheld",
                    Text::event_withheld(),
                    None,
                );
            }
        }
        self.ops.push(StoreOp::Event(Box::new(ev.clone())));
        self.pending_events.push(ev);
    }

    /// A text masked: its English and every value of its detail.
    fn masked_text(&self, t: &Text) -> Text {
        mask_text(&self.redactor, t)
    }

    /// Masks, then shortens: a cut must never hide the start of a secret from the masker.
    fn clip(&self, text: &str, max: usize) -> String {
        truncate_chars(&self.redactor.text(text), max)
    }

    fn masked(&self, v: &Value) -> Value {
        let mut v = v.clone();
        self.redactor.value(&mut v);
        v
    }

    /// One-line summary of a tool call, from the masked input.
    fn masked_summary(&self, tool: &str, input: &Value) -> String {
        diff::tool_summary(tool, &self.masked(input))
    }

    pub fn redactor(&self) -> &Redactor {
        &self.redactor
    }

    fn touch(&mut self, sid: &str) {
        if let Some(s) = self.sessions.get_mut(sid) {
            s.rec.last_active_at = now_ms();
            self.dirty.insert(sid.to_owned());
        }
    }

    /// Writes everything the current operation changed in one transaction, then publishes
    /// its events.
    fn commit(&mut self) {
        if self.stopped || self.store_failed {
            // Shutting down (another daemon may own the database now), or the database
            // failed: nothing more is written, announced or answered.
            self.dirty.clear();
            self.ops.clear();
            self.pending_events.clear();
            self.outbox.clear();
            self.launch_actions.clear();
            self.owned_actions.clear();
            self.side.drop_actions();
            return;
        }
        // However a session ended: its side chats end with it.
        let over: Vec<String> = self
            .dirty
            .iter()
            .filter(|sid| {
                let open = |s: &Session| s.rec.rc && s.rec.status == SessionStatus::Active;
                self.side.is_open(sid) && !self.sessions.get(*sid).is_some_and(open)
            })
            .cloned()
            .collect();
        for sid in over {
            self.side_session_over(&sid, Text::session_rc_off());
        }
        let dirty: Vec<String> = self.dirty.drain().collect();
        for sid in &dirty {
            let Some(s) = self.sessions.get(sid) else {
                continue;
            };
            // last_seq in the summary changes with every event; compare without it.
            let mut now = s.summary();
            now.last_seq = 0;
            let changed = s.sent_summary.as_ref() != Some(&now);
            if changed {
                let summary = s.summary();
                self.emit(sid, EventBody::SessionUpdated(summary));
                if let Some(s) = self.sessions.get_mut(sid) {
                    s.sent_summary = Some(now);
                }
            }
            if let Some(s) = self.sessions.get(sid) {
                self.ops.push(StoreOp::Session(Box::new(s.rec.clone())));
            }
        }
        self.dirty.clear();
        let ops = std::mem::take(&mut self.ops);
        if let Err(e) = self.store.apply(&ops) {
            // Sticky: memory and the database now disagree until the daemon restarts.
            // Unstored events and decisions are dropped: waiting hooks fall back to the PC.
            tracing::error!(error = %e, "store write failed");
            self.store_failed = true;
            self.pending_events.clear();
            self.outbox.clear();
            self.launch_actions.clear();
            self.owned_actions.clear();
            self.side.drop_actions();
            return;
        }
        for ev in self.pending_events.drain(..) {
            let _ = self.events.send(ev);
        }
        if !self.tails_followed && self.any_tail_followed() {
            // The reader of transcripts sleeps while none is followed: wake it.
            self.tails_followed = true;
            self.tail_changes.send_modify(|v| *v = v.wrapping_add(1));
        }
        self.send_launch_actions();
        self.send_owned_actions();
        self.send_side_actions();
        for (tx, outcome) in self.outbox.drain(..) {
            let _ = tx.send(outcome);
        }
    }

    fn set_turn(&mut self, sid: &str, state: TurnState, new_turn: Option<Origin>) {
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        let changed = s.rec.turn != state || new_turn.is_some();
        if let Some(origin) = new_turn {
            s.rec.turn_gen += 1;
            s.rec.turn_origin = Some(origin);
            // A new turn: its transcript is read between hooks again.
            s.tail_gone = false;
            s.tail_hold = None;
        }
        s.rec.turn = state;
        s.aside &= new_turn.is_none() && state != TurnState::Idle;
        self.dirty.insert(sid.to_owned());
        if changed {
            let (gen_, origin) = (s.rec.turn_gen, s.rec.turn_origin.unwrap_or(Origin::Pc));
            self.emit(
                sid,
                EventBody::TurnUpdated {
                    state,
                    generation: gen_,
                    origin,
                },
            );
            if new_turn == Some(Origin::Pc)
                && let Some(s) = self.sessions.get_mut(sid)
            {
                s.pc_turn_seq = s.rec.last_seq;
                self.drop_bound_replies(sid);
            }
        }
    }

    /// A turn started at the PC: queued replies bound to an earlier event no longer answer
    /// what they were sent for (docs/spec/05-protocol.md#sealed-one-shot-messages).
    fn drop_bound_replies(&mut self, sid: &str) {
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        if s.bound.is_empty() {
            return;
        }
        let delivering = s.waiter.as_ref().and_then(|w| w.delivering.clone());
        let bound = std::mem::take(&mut s.bound);
        let (dropped, kept): (Vec<PromptRec>, Vec<PromptRec>) = s.queue.drain(..).partition(|p| {
            bound.contains(&p.command_id) && delivering.as_deref() != Some(&p.command_id)
        });
        s.queue = kept.into();
        s.bound = bound
            .into_iter()
            .filter(|id| s.queue.iter().any(|p| &p.command_id == id))
            .collect();
        if dropped.is_empty() {
            return;
        }
        self.dirty.insert(sid.to_owned());
        for p in dropped {
            self.ops.push(StoreOp::Prompt(PromptRec {
                state: PromptRowState::Discarded,
                ..p.clone()
            }));
            self.emit(
                sid,
                EventBody::prompt_state(
                    p.command_id,
                    PromptState::Discarded,
                    Some(Text::newer_turn()),
                    None,
                ),
            );
        }
    }

    /// Running ⇄ AwaitingApproval from the approvals that are still pending.
    fn refresh_turn(&mut self, sid: &str) {
        let Some(s) = self.sessions.get(sid) else {
            return;
        };
        if !s.turn_active() {
            return;
        }
        let want = if s.approvals.iter().any(|a| a.n.is_some()) {
            TurnState::AwaitingApproval
        } else if s.aside {
            return self.aside_over(sid);
        } else {
            TurnState::Running
        };
        if want != s.rec.turn {
            self.set_turn(sid, want, None);
        }
    }

    fn approval_rec(sid: &str, a: &Approval, status: &'static str) -> ApprovalRec {
        ApprovalRec {
            session_id: sid.to_owned(),
            seq: a.n.unwrap_or(0),
            turn_gen: a.turn_gen,
            tool_use_id: a.tool_use_id.clone(),
            tool_name: a.tool.clone(),
            input_json: a.input.to_string(),
            suggestions: a.suggestions.as_ref().map(Value::to_string),
            status,
            device_open: a.device_open,
            decided_by: None,
            decision: None,
            reason: None,
            expires_at: a.wait_until,
        }
    }

    // ---------------------------------------------------------------- shared transitions

    /// An instruction acknowledged by a hook process is confirmed by any later hook (Claude
    /// Code; Codex's are settled by `settle_sent`).
    fn hook_seen(&mut self, sid: &str) {
        // A hook from before the instruction's turn began confirms nothing.
        if self.stop_from_before(sid) {
            return;
        }
        if let Some(s) = self.sessions.get_mut(sid)
            && s.rec.agent == Agent::Claude
            && s.rec.delivery_command_id.take().is_some()
        {
            self.dirty.insert(sid.to_owned());
        }
    }

    fn report_unknown_delivery(&mut self, sid: &str) {
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        s.sent = None;
        let Some(cmd) = s.rec.delivery_command_id.take() else {
            return;
        };
        self.dirty.insert(sid.to_owned());
        self.emit(
            sid,
            EventBody::prompt_state(
                cmd,
                PromptState::Unknown,
                Some(Text::may_not_have_arrived()),
                None,
            ),
        );
    }

    fn release_waiter(&mut self, sid: &str) {
        if let Some(s) = self.sessions.get_mut(sid)
            && let Some(w) = s.waiter.take()
        {
            let _ = w.tx.send(WaitSignal::Release);
        }
    }

    fn discard_queue(&mut self, sid: &str, reason: Text) {
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        let dropped: Vec<PromptRec> = s.queue.drain(..).collect();
        s.bound.clear();
        if let Some(w) = s.waiter.as_mut() {
            w.delivering = None;
        }
        if dropped.is_empty() {
            return;
        }
        self.dirty.insert(sid.to_owned());
        for p in dropped {
            self.ops.push(StoreOp::Prompt(PromptRec {
                state: PromptRowState::Discarded,
                ..p.clone()
            }));
            self.emit(
                sid,
                EventBody::prompt_state(
                    p.command_id,
                    PromptState::Discarded,
                    Some(reason.clone()),
                    None,
                ),
            );
        }
    }

    /// Approvals can no longer be answered from devices; the PC decides now. Held requests
    /// go back to the terminal without ever being shown.
    /// A conversation the daemon runs has no terminal to hand them to: they close, and its
    /// driver denies them (`owned.rs`).
    fn hand_back_approvals(&mut self, sid: &str) {
        if self.is_owned(sid) {
            self.close_approvals(sid, ApprovalResolution::Expired);
            self.refresh_turn(sid);
            return;
        }
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        let mut resolved = Vec::new();
        s.approvals.retain_mut(|a| {
            if !a.device_open {
                return true;
            }
            a.device_open = false;
            a.tx = None;
            match a.n {
                Some(n) => {
                    resolved.push((n, Self::approval_rec(sid, a, "pending")));
                    true
                }
                // Never shown, but the PC asks it now: a stop waits for that answer.
                None => true,
            }
        });
        for (n, rec) in resolved {
            self.ops.push(StoreOp::Approval(rec));
            self.emit(
                sid,
                EventBody::ApprovalResolved {
                    n,
                    decision: ApprovalResolution::HandedBack,
                    by: None,
                },
            );
        }
    }

    /// Closes every approval of the session with `decision` (expired, or decided at the PC).
    fn close_approvals(&mut self, sid: &str, decision: ApprovalResolution) {
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        let closed: Vec<Approval> = std::mem::take(&mut s.approvals);
        for a in closed {
            if let Some(n) = a.n {
                // Only a request already handed back can have been answered at the PC.
                let decision = if decision == ApprovalResolution::Pc && a.device_open {
                    ApprovalResolution::Expired
                } else {
                    decision
                };
                let (status, by) = match decision {
                    ApprovalResolution::Pc => ("denied", Some("pc".to_owned())),
                    _ => ("expired", None),
                };
                let mut rec = Self::approval_rec(sid, &a, status);
                rec.device_open = false;
                rec.decided_by = by.clone();
                self.ops.push(StoreOp::Approval(rec));
                self.emit(sid, EventBody::ApprovalResolved { n, decision, by });
            }
        }
    }

    /// Shows the oldest held approval when none is open on devices.
    fn show_next_approval(&mut self, sid: &str) {
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        if s.open_approval().is_some() {
            return;
        }
        let gen_ = s.rec.turn_gen;
        let Some(idx) = s
            .approvals
            .iter()
            .position(|a| a.n.is_none() && a.device_open && a.turn_gen == gen_)
        else {
            self.refresh_turn(sid);
            return;
        };
        s.rec.approval_seq += 1;
        let n = s.rec.approval_seq;
        let options = match s.rec.agent {
            Agent::Claude => vec![Decision::Allow, Decision::AllowSession, Decision::Deny],
            Agent::Codex => vec![Decision::Allow, Decision::Deny],
        };
        let a = &mut s.approvals[idx];
        a.n = Some(n);
        let body = EventBody::ApprovalRequested {
            n,
            tool: a.tool.clone(),
            summary: a.summary.clone(),
            input: a.input.clone(),
            diff: a.diff.clone(),
            // Told before masking, which could alter the marker; and a diff masking changes
            // (Codex's patch, not masked yet) hides part of what it does.
            diff_partial: a
                .diff
                .as_deref()
                .is_some_and(|d| crate::diff::is_summary(d) || self.redactor.text(d) != d),
            diff_detail: diff_detail(&a.tool, a.diff.as_deref()),
            command: a.command.clone(),
            cwd: a.cwd.clone(),
            options,
            wait_until: a.wait_until,
            displayable: a.displayable,
            session_rules: session_rules(s.rec.agent, a.suggestions.as_ref()),
            // Told as the event is masked (`emit`).
            session_rules_partial: false,
            digest: None,
        };
        let rec = Self::approval_rec(sid, a, "pending");
        self.approval_base = a.base.as_ref().map(FileBase::digest_value);
        self.dirty.insert(sid.to_owned());
        self.ops.push(StoreOp::Approval(rec));
        self.emit(sid, body);
        self.approval_base = None;
        // The digest of the input as devices see it, masked (computed in `emit`).
        let digest = match self.pending_events.last().map(|e| &e.body) {
            Some(EventBody::ApprovalRequested { digest, .. }) => digest.clone(),
            _ => None,
        };
        if let Some(a) = self
            .sessions
            .get_mut(sid)
            .and_then(|s| s.approvals.iter_mut().find(|a| a.n == Some(n)))
        {
            a.digest = digest;
        }
        self.refresh_turn(sid);
    }

    fn rc_off(&mut self, sid: &str, by: Origin, reason: Text) {
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        if !s.rec.rc {
            return;
        }
        s.rec.rc = false;
        // How long it stays listed counts from its end (`maintenance`), however long it was
        // idle before.
        s.rec.last_active_at = now_ms();
        // Not followed without rc: what an rc on finds running is learnt from its hooks.
        s.background.clear();
        s.subagents.clear();
        self.dirty.insert(sid.to_owned());
        // A conversation the daemon runs: its process goes, and so does its launch. Its
        // approvals have no terminal to go to: they close, denied.
        let owned = self.is_owned(sid);
        self.owned_rc_off(sid, &reason);
        self.discard_queue(sid, Text::rc_turned_off(&reason));
        self.release_waiter(sid);
        if owned {
            self.close_approvals(sid, ApprovalResolution::Expired);
        } else {
            self.hand_back_approvals(sid);
        }
        self.emit(sid, EventBody::disconnected(by, reason));
        // A stop that is still to be confirmed, or deferred behind a PC approval, stays.
        if let Some(s) = self.sessions.get(sid)
            && s.rec.turn != TurnState::Stopping
            && !s.rec.stop_requested
        {
            self.set_turn(sid, TurnState::Idle, None);
        }
    }

    /// Mirrors assistant text written to the transcript since the last read.
    fn pull_transcript(&mut self, sid: &str, final_text: Option<&str>) {
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        // Read outside the lock before the hook. Another read may have moved the offset
        // meanwhile (another hook's, or one between hooks): only the lines after it are
        // mirrored, when it falls between two lines of this read; otherwise the read is left
        // for the next hook.
        let read = match self.hook_transcript.take() {
            Some(transcript::Reading::New {
                path,
                offset,
                lines,
                end,
                mark,
            }) if s.rec.transcript_path.as_ref() == Some(&path) => {
                let now = s.rec.transcript_offset;
                if now == offset {
                    Some((
                        lines.into_iter().flat_map(|(_, t)| t).collect::<Vec<_>>(),
                        end,
                        mark,
                    ))
                } else if offset < now && now <= end && lines.iter().any(|(at, _)| *at == now) {
                    let after = lines
                        .into_iter()
                        .filter(|(at, _)| *at > now)
                        .flat_map(|(_, t)| t)
                        .collect();
                    Some((after, end, mark))
                } else {
                    None
                }
            }
            _ => None,
        };
        let Some((mut texts, offset, mark)) = read else {
            return;
        };
        // Where reading stopped, by its mark: not known after a rewrite.
        if offset != s.rec.transcript_offset {
            s.rec.transcript_file = mark;
        }
        s.rec.transcript_offset = offset;
        // The instructions given before this turn's end were written before it: the cursor
        // has passed them.
        if final_text.is_some() {
            s.rec.transcript_echoes.clear();
        }
        // Text held back between hooks was read again here.
        s.tail_hold = None;
        s.tail_gone = false;
        self.dirty.insert(sid.to_owned());
        if s.on_turn {
            return;
        }
        if let (Some(f), Some(last)) = (final_text, texts.last())
            && last.trim() == f.trim()
        {
            texts.pop();
        }
        self.mirror_texts(sid, texts);
    }

    /// Intermediate assistant text, as read from the transcript. Text that repeats the last
    /// final reply isn't shown again.
    fn mirror_texts(&mut self, sid: &str, texts: Vec<String>) {
        let Some(s) = self.sessions.get(sid) else {
            return;
        };
        let last_final = s.last_final.clone();
        for t in texts {
            if last_final.as_deref().map(str::trim) == Some(t.trim()) {
                continue;
            }
            self.emit(
                sid,
                EventBody::MessageAssistant {
                    is_final: false,
                    markdown: self.clip(&t, MAX_EVENT_TEXT),
                },
            );
        }
    }

    /// Whether owned session `sid`'s conversation is open at the Mac, in a Claude Code
    /// process that isn't the daemon's, with no turn shown: its transcript is followed
    /// between hooks, and what is said there mirrored as turns of the PC
    /// (docs/spec/02-agent-adapters.md#mirroring).
    fn mac_followed(&self, sid: &str) -> bool {
        let Some(s) = self.sessions.get(sid) else {
            return false;
        };
        s.rec.rc
            && s.rec.synced
            && s.rec.status == SessionStatus::Active
            && s.rec.agent == Agent::Claude
            && !s.turn_active()
            && s.rec.turn != TurnState::Stopping
            && s.rec.transcript_path.is_some()
            // (one never read is caught up whole once the daemon opens it)
            && self
                .owned_launch(sid)
                .is_some_and(|l| l.held == owned::Held::Mac && !l.catch_up_start)
    }

    /// Mirrors `prompt`, typed at the Mac in owned session `sid`'s conversation, as a turn
    /// of the PC: the turn the session shows doesn't change (the daemon doesn't run that
    /// process), but replies bound to what came before no longer answer the latest turn.
    pub(super) fn mirror_pc_prompt(&mut self, sid: &str, prompt: &str) {
        self.title_from_prompt(sid, prompt);
        let text = self.clip(prompt, MAX_EVENT_TEXT);
        self.emit(
            sid,
            EventBody::MessageUser {
                origin: Origin::Pc,
                device: None,
                command_id: None,
                text,
                attachments: Vec::new(),
                command: None,
            },
        );
        if let Some(s) = self.sessions.get_mut(sid) {
            s.pc_turn_seq = s.rec.last_seq;
            self.drop_bound_replies(sid);
        }
    }

    /// Whether a transcript is to be read between hooks: of a turn that runs, or of a
    /// conversation open at the Mac.
    fn any_tail_followed(&self) -> bool {
        self.sessions
            .iter()
            .any(|(sid, s)| s.tail_followed() || self.mac_followed(sid))
    }

    /// Applies a read of a conversation open at the Mac made off the lock, if it still fits
    /// (it is still open there, and nothing moved the offset): each prompt typed there is
    /// mirrored as the PC's, and the replies after it, the one that ends the turn as final.
    /// A prompt that is an instruction the daemon delivered (`transcript_echoes`) was shown
    /// as the device's: neither it nor its replies are shown again. The turn the session
    /// shows doesn't change: the daemon doesn't run that process.
    fn apply_mac_tail(&mut self, sid: &str, tail: transcript::Tail) {
        if !self.mac_followed(sid) {
            return;
        }
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        if tail.turn != (s.rec.turn_gen, s.rec.rc_epoch)
            || s.rec.transcript_path.as_deref() != Some(tail.path.as_str())
            || s.rec.transcript_offset != tail.offset
        {
            return;
        }
        // Whether a reply whose prompt was mirrored goes on from where the read started.
        let mut open_reply = s.rec.transcript_reply_at == Some(tail.offset) && !s.mac_echo;
        let (items, end, mark, whole) = match tail.found {
            transcript::TailFound::Mac {
                items,
                end,
                mark,
                whole,
            } => (items, end, mark, whole),
            // Rewritten: read on from its last complete line (checked to be the
            // conversation's, as a read with no place known is), with nothing open there.
            transcript::TailFound::Rewritten(len) => {
                tracing::warn!(
                    sid,
                    "the transcript open at the Mac was rewritten; going on from its end"
                );
                s.mac_echo = false;
                open_reply = false;
                (Vec::new(), len, None, false)
            }
            _ => return,
        };
        if end != s.rec.transcript_offset {
            s.rec.transcript_offset = end;
            s.rec.transcript_file = mark;
            self.dirty.insert(sid.to_owned());
        }
        let open_reply = self.mirror_mac_items(sid, items, open_reply);
        if let Some(s) = self.sessions.get_mut(sid) {
            let reply_at = open_reply.then_some(end);
            if s.rec.transcript_reply_at != reply_at {
                s.rec.transcript_reply_at = reply_at;
                self.dirty.insert(sid.to_owned());
            }
        }
        // Read to the end: an instruction not met was passed before (it was written before
        // the conversation was opened at the Mac).
        if whole
            && let Some(s) = self.sessions.get_mut(sid)
            && !s.rec.transcript_echoes.is_empty()
        {
            s.rec.transcript_echoes.clear();
            self.dirty.insert(sid.to_owned());
        }
        self.commit();
    }

    /// Mirrors what was said in owned session `sid`'s conversation at the Mac, in order.
    /// `open_reply`: a reply whose prompt was mirrored goes on with it; returns whether one
    /// still does after it.
    pub(super) fn mirror_mac_items(
        &mut self,
        sid: &str,
        items: Vec<transcript::MacItem>,
        mut open_reply: bool,
    ) -> bool {
        for item in items {
            match item {
                transcript::MacItem::Prompt(p) => {
                    let Some(s) = self.sessions.get_mut(sid) else {
                        return false;
                    };
                    let key = transcript::prompt_key(&p);
                    if let Some(i) = s.rec.transcript_echoes.iter().position(|k| *k == key) {
                        s.rec.transcript_echoes.remove(i);
                        s.mac_echo = true;
                        self.dirty.insert(sid.to_owned());
                        continue;
                    }
                    s.mac_echo = crate::launch::is_marked(p.trim_start());
                    if s.mac_echo {
                        open_reply = false;
                        continue;
                    }
                    open_reply = true;
                    self.mirror_pc_prompt(sid, &p);
                }
                transcript::MacItem::Text { text, last } => {
                    if self.sessions.get(sid).is_none_or(|s| s.mac_echo) {
                        continue;
                    }
                    let markdown = self.clip(&text, MAX_EVENT_TEXT);
                    self.emit(
                        sid,
                        EventBody::MessageAssistant {
                            is_final: last,
                            markdown,
                        },
                    );
                    if last && let Some(s) = self.sessions.get_mut(sid) {
                        s.last_final = Some(text);
                    }
                    open_reply &= !last;
                }
            }
        }
        open_reply
    }

    /// Changes when a turn whose transcript is read between hooks starts while none was.
    pub fn watch_tails(&self) -> tokio::sync::watch::Receiver<u64> {
        self.tail_changes.subscribe()
    }

    /// The transcripts to read between hooks, of the turns that run (rc on): at most
    /// `MAX_TAILS`, taking turns when there are more. Empty while no turn runs.
    pub fn tails_wanted(&mut self) -> Vec<(String, transcript::TailWant)> {
        let mut followed: Vec<(&String, &Session)> = self
            .sessions
            .iter()
            .filter(|(sid, s)| s.tail_followed() || self.mac_followed(sid))
            .collect();
        self.tails_followed = !followed.is_empty();
        followed.sort_by(|a, b| a.0.cmp(b.0));
        let n = followed.len();
        let start = if n == 0 { 0 } else { self.tails_next % n };
        let wanted: Vec<_> = (0..n.min(MAX_TAILS))
            .filter_map(|i| {
                let (sid, s) = followed[(start + i) % n];
                Some((sid.clone(), tail_want(s)?))
            })
            .collect();
        self.tails_next = start + n.min(MAX_TAILS);
        wanted
    }

    /// The read of conversation `sid`'s transcript, open at the Mac, that catches up what was
    /// written there before the watcher saw it closed (`owned::watch_mac`): `None` when it
    /// isn't followed there.
    pub fn mac_tail_wanted(&self, sid: &str) -> Option<transcript::TailWant> {
        if !self.mac_followed(sid) {
            return None;
        }
        tail_want(self.sessions.get(sid)?)
    }

    /// Applies a read of `tails_wanted` made off the lock, if it still fits: the session's
    /// turn still runs, and nothing else read its transcript meanwhile (the offset is still
    /// the one read from). Text followed by more of the turn is mirrored; text the
    /// transcript ends with is held back for `TAIL_GRACE`, since `Stop` may bring it as the
    /// final reply, and mirrored after that if the turn goes on.
    pub fn apply_tail(&mut self, sid: &str, tail: transcript::Tail, now: Instant) {
        if self.stopped {
            return;
        }
        // Read as a conversation open at the Mac: its rewrite too goes on there.
        if tail.mac {
            self.apply_mac_tail(sid, tail);
            return;
        }
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        if !s.tail_followed()
            || tail.turn != (s.rec.turn_gen, s.rec.rc_epoch)
            || s.rec.transcript_path.as_deref() != Some(tail.path.as_str())
            || s.rec.transcript_offset != tail.offset
        {
            return;
        }
        let held_long = |since: Instant| now.saturating_duration_since(since) >= TAIL_GRACE;
        // The texts to mirror, where reading goes on, and its mark (`None`: as it was).
        let (texts, offset, mark) = match tail.found {
            transcript::TailFound::Gone => {
                s.tail_gone = true;
                s.tail_hold = None;
                return;
            }
            transcript::TailFound::Rewritten(len) => {
                s.tail_hold = None;
                (Vec::new(), len, Some(None))
            }
            transcript::TailFound::Mac { .. } => return,
            transcript::TailFound::Unchanged => match s.tail_hold.take() {
                Some(h) if h.at == tail.offset && held_long(h.since) => {
                    (h.texts, h.end, Some(h.end_mark))
                }
                h => {
                    s.tail_hold = h;
                    return;
                }
            },
            transcript::TailFound::New {
                mut texts,
                settled,
                settled_mark,
                held,
                end,
                end_mark,
                file,
            } => {
                let since = s
                    .tail_hold
                    .take()
                    .filter(|h| h.at == settled)
                    .map_or(now, |h| h.since);
                if held.is_empty() {
                    (texts, end, Some(end_mark))
                } else if held_long(since) {
                    texts.extend(held);
                    (texts, end, Some(end_mark))
                } else {
                    s.tail_hold = Some(TailHold {
                        at: settled,
                        end,
                        file,
                        end_mark,
                        texts: held,
                        since,
                    });
                    let mark = (settled != tail.offset).then_some(settled_mark);
                    (texts, settled, mark)
                }
            }
        };
        if offset != s.rec.transcript_offset {
            s.rec.transcript_offset = offset;
            if let Some(mark) = mark {
                s.rec.transcript_file = mark;
            }
            self.dirty.insert(sid.to_owned());
        }
        self.mirror_texts(sid, texts);
        self.commit();
    }

    // ---------------------------------------------------------------- hooks

    pub fn hook(&mut self, call: HookCall) -> HookReply {
        if self.stopped {
            return HookReply::Done(None);
        }
        // Claude Code names the session in its hooks' input: one set with `/rename` or
        // `--name`, or one it made.
        let titled = session_key(call.agent, &call.input)
            .zip(s_str(&call.input, "session_title").map(str::to_owned));
        let reply = self.hook_inner(call);
        if let Some((sid, title)) = titled {
            self.note_title(&sid, &title);
        }
        self.commit();
        // A launch confirmed but not stored isn't confirmed.
        if self.store_failed
            && let HookReply::Done(Some(v)) = &reply
            && v.get(LAUNCH_CONFIRMED).is_some()
        {
            return HookReply::Done(block(
                "denrei: the launch couldn't be recorded, so it was not run.",
            ));
        }
        reply
    }

    /// Keeps the title the agent reports for session `sid` (masked, then cleaned up), and
    /// devices get it when it changes. Masked before it is cut: the agent may have made it
    /// of a prompt. The directory's name, which an earlier version of denrei launched
    /// conversations with, doesn't replace a launched session's title.
    fn note_title(&mut self, sid: &str, title: &str) {
        let Some(title) = crate::launch::history::clean_title(&self.redactor.text(title)) else {
            return;
        };
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        if s.launch.is_some() && crate::launch::history::is_dir_name(&title, &s.rec.cwd) {
            return;
        }
        if s.rec.title.as_deref() != Some(title.as_str()) {
            s.rec.title = Some(title);
            self.dirty.insert(sid.to_owned());
        }
    }

    /// Titles owned session `sid` after `prompt`, the first instruction it gets, when it has
    /// no title: it was launched without one.
    fn title_from_prompt(&mut self, sid: &str, prompt: &str) {
        if !self.is_owned(sid) || self.sessions[sid].rec.title.is_some() {
            return;
        }
        let title = crate::launch::history::launch_title(&self.redactor.text(prompt));
        if title.is_some() {
            self.sessions.get_mut(sid).expect("owned").rec.title = title;
            self.dirty.insert(sid.to_owned());
        }
    }

    fn hook_inner(&mut self, call: HookCall) -> HookReply {
        let HookCall {
            agent,
            event,
            input,
            mut diff,
            diff_token,
            sandbox,
            transcript,
            turn_gen,
            base,
            arrival,
            owned,
        } = call;
        self.hook_arrival = arrival.unwrap_or_else(next_arrival);
        self.hook_transcript = transcript;
        self.hook_turn_gen = turn_gen;
        self.hook_discarded = false;
        let Some(sid) = session_key(agent, &input) else {
            return HookReply::Done(None);
        };
        // A conversation the daemon runs: the plugin's hooks, of its own process or of a
        // process at the Mac with it open, aren't followed (the daemon follows its own
        // process from the stream). What keeps sessions apart still applies to them: a read
        // of another session's attachment is denied, whichever process makes it.
        if !owned && self.is_owned(&sid) {
            if is_denrei_command(agent, &event, &input) {
                return HookReply::Done(block(
                    "denrei: this conversation runs from a device; turn nothing on or off here.",
                ));
            }
            if event == "PreToolUse" {
                return HookReply::Done(match self.attachment_read(agent, &sid, &input, false) {
                    Some(Err(why)) => deny_tool(why),
                    Some(Ok(file)) => allow_read(READ_ALLOWED, &input, &file),
                    None => None,
                });
            }
            return HookReply::Done(None);
        }
        // The hook itself is current (the agent waits on it), but a diff computed while the
        // session moved on may describe a file another turn has changed: drop it.
        if diff.is_some() && diff_token != self.diff_token(&sid) {
            diff = None;
        }
        // A subagent starting or stopping only changes what the session shows as running.
        if matches!(event.as_str(), "SubagentStart" | "SubagentStop") {
            // A start handled after a newer turn or rc on began (its hook waited meanwhile)
            // is of what came before.
            if event == "SubagentStop" || !self.stop_from_before(&sid) {
                self.on_subagent(&sid, &event, &input);
            }
            return HookReply::Done(None);
        }
        // An end handled after the session moved on (resumed meanwhile) is of the earlier run.
        if event == "SessionEnd" && self.stop_from_before(&sid) {
            return HookReply::Done(None);
        }
        if self.sessions.contains_key(&sid) {
            self.touch(&sid);
            // A late hook from an earlier turn reports an old mode and rollout, and an
            // interrupt of an earlier turn is ignored before it changes anything.
            // Input (a new turn's included) is always current.
            let prompt = matches!(event.as_str(), "UserPromptSubmit" | "UserPromptExpansion");
            // Codex input of an older turn, handled late, reports an old mode too.
            let stale = (!prompt && self.is_stale_hook(&sid, &input))
                || (prompt && self.is_older_codex_turn(&sid, &input))
                || (event == "Interrupt" && self.is_stale_interrupt(&sid, &input))
                || (event == "Stop"
                    && self.stop_from_before(&sid)
                    && !self.codex_newer_turn(&sid, &input))
                || (!prompt && event != "SessionEnd" && self.stale_gen(&sid, &input));
            if !stale {
                self.check_turn_disproved(&sid, &event, &input);
            }
            if !stale && !prompt && event != "SessionEnd" {
                if self.is_unseen_turn(&sid, &input) {
                    self.unseen_turn(&sid, &input);
                } else {
                    self.unseen_turn_rc_off(&sid, &input);
                }
            }
            if stale {
                if event == "Interrupt" {
                    return HookReply::Done(None);
                }
            } else {
                // Codex: the sandbox is read from the rollout the latest hook of the session's
                // own agent named. A subagent's hook names the subagent's rollout, and its
                // sandbox is checked on its own.
                let subagent = subagent_rollout(agent, &input);
                if agent == Agent::Codex
                    && subagent.is_none()
                    && let Some(s) = self.sessions.get_mut(&sid)
                {
                    s.rollout = s_str(&input, "transcript_path").map(str::to_owned);
                    if sandbox.is_some() {
                        s.sandbox = sandbox.clone();
                    }
                }
                // Any current hook can be the first to report a switch to an unsafe mode, or
                // (Codex) a sandbox that is off or can't be verified.
                // A subagent's hook vouches for its own sandbox, not the session's (checked
                // from the session's own hooks, and before each delivery).
                if !self.check_unsafe(&sid, &input) && event != "SessionEnd" {
                    match subagent {
                        Some(rollout) => {
                            self.drop_unsafe_subagent(&sid, Some(rollout), sandbox.as_ref());
                        }
                        None => {
                            self.drop_unsafe_codex(&sid);
                        }
                    }
                }
            }
        }
        self.hook_sandbox = sandbox;
        if agent == Agent::Codex
            && !(matches!(event.as_str(), "UserPromptSubmit")
                && self.is_older_codex_turn(&sid, &input))
        {
            self.settle_sent(&sid, &event, &input);
        }
        match event.as_str() {
            "UserPromptExpansion" | "UserPromptSubmit" => {
                HookReply::Done(self.on_prompt(agent, &sid, &event, &input))
            }
            "PreToolUse" => {
                // Reads of denrei's attachment files: only a session's own. A call of the
                // daemon's own process fails closed, whatever its launch is now (ended by rc
                // off while the check ran, say).
                match self.attachment_read(agent, &sid, &input, owned) {
                    Some(Err(why)) => HookReply::Done(deny_tool(why)),
                    allowed => {
                        let out = self.on_pre_tool(&sid, &input, diff);
                        HookReply::Done(out.or_else(|| match allowed {
                            Some(Ok(file)) => allow_read(READ_ALLOWED, &input, &file),
                            _ => None,
                        }))
                    }
                }
            }
            "PostToolUse" => HookReply::Done(self.on_post_tool(&sid, &input)),
            "PermissionRequest" => self.on_permission_request(&sid, &input, diff, base),
            "Stop" => self.on_stop(&sid, &input),
            "Interrupt" => {
                self.on_interrupt(&sid, &input);
                HookReply::Done(None)
            }
            "Notification" => {
                self.on_notification(&sid, &input);
                HookReply::Done(None)
            }
            "SessionEnd" => {
                self.on_session_end(&sid);
                HookReply::Done(None)
            }
            _ => HookReply::Done(None),
        }
    }

    fn diff_token(&self, sid: &str) -> Option<DiffToken> {
        let s = self.sessions.get(sid)?;
        Some((s.rec.rc_epoch, s.rec.turn_gen))
    }

    /// Whether a hook wants an edit diff: only for connected sessions that aren't stopping,
    /// so the work never delays a stop.
    pub fn diff_gate(&self, agent: Agent, event: &str, input: &Value) -> Option<DiffToken> {
        if !matches!(event, "PreToolUse" | "PermissionRequest") {
            return None;
        }
        if !matches!(
            s_str(input, "tool_name"),
            Some("Write" | "Edit" | "MultiEdit")
        ) {
            return None;
        }
        let sid = session_key(agent, input)?;
        let s = self.sessions.get(&sid)?;
        if !self.rc_is_on(&sid) || s.rec.turn == TurnState::Stopping || s.rec.stop_requested {
            return None;
        }
        self.diff_token(&sid)
    }

    /// Whether a hook is a permission request for a file edit of a session under remote
    /// control, so the state of its files is read for it (`HookCall::base`).
    pub fn base_wanted(&self, agent: Agent, event: &str, input: &Value) -> bool {
        event == "PermissionRequest"
            && crate::diff::edits_files(s_str(input, "tool_name").unwrap_or_default())
            && session_key(agent, input).is_some_and(|sid| self.rc_is_on(&sid))
    }

    fn rc_is_on(&self, sid: &str) -> bool {
        self.sessions
            .get(sid)
            .is_some_and(|s| s.rec.rc && s.rec.status == SessionStatus::Active)
    }

    fn is_unsafe(&self, input: &Value) -> bool {
        !self.cfg.allow_unsafe_modes && s_str(input, "permission_mode") == Some("bypassPermissions")
    }

    /// After rc on, an unsafe permission mode turns rc off. Returns true when it did.
    fn check_unsafe(&mut self, sid: &str, input: &Value) -> bool {
        if self.rc_is_on(sid) && self.is_unsafe(input) {
            let what = match self.sessions[sid].rec.agent {
                Agent::Claude => UnsafeMode::SwitchedToBypass,
                Agent::Codex => UnsafeMode::SwitchedToNeverAsk,
            };
            self.turn_off_unsafe(sid, what);
            return true;
        }
        false
    }

    fn turn_off_unsafe(&mut self, sid: &str, what: UnsafeMode) {
        self.emit(
            sid,
            EventBody::notice(
                NoticeLevel::Warn,
                "session.unsafe_mode",
                Text::unsafe_mode_off(what),
                None,
            ),
        );
        self.rc_off(sid, Origin::Pc, Text::unsafe_mode());
    }

    /// Codex: the rollout to read the sandbox from before acting for a session that is rc
    /// on, for the caller to read off the lock and hand to `hook` (as `HookCall::sandbox`).
    /// For other hooks, only `UserPromptSubmit` (it may be `$denrei:on`) needs one.
    pub fn sandbox_wanted(&self, agent: Agent, event: &str, input: &Value) -> Option<String> {
        if agent != Agent::Codex || self.cfg.allow_unsafe_modes {
            return None;
        }
        let sid = session_key(agent, input)?;
        // A thread the daemon runs: each turn it starts names its sandbox (`crate::owned::codex`).
        if self.is_owned(&sid) {
            return None;
        }
        if !self.rc_is_on(&sid) && event != "UserPromptSubmit" {
            return None;
        }
        s_str(input, "transcript_path").map(str::to_owned)
    }

    /// The transcript read a hook needs, for the caller to do off the lock and hand to
    /// `hook` (as `HookCall::transcript`): what `denrei on` shows, or the text a connected
    /// session appended since the last read.
    /// The session's turn generation as a hook arrives (`HookCall::turn_gen`).
    /// The generation a hook arrived in. For a `SessionEnd` of a session not known then,
    /// `NO_SESSION_GEN`: a session attached meanwhile is not the one it ends.
    pub fn hook_turn_gen_for(&self, agent: Agent, event: &str, input: &Value) -> Option<i64> {
        self.hook_turn_gen(agent, input)
            .or_else(|| (event == "SessionEnd").then_some(NO_SESSION_GEN))
    }

    /// Codex: a subagent's hooks come in its parent's session, naming the subagent
    /// (`agent_id`) and its own turn. As one arrives, it is made a hook of the session's turn
    /// then, which waits for the subagent: a hook handled after that turn ended is a late
    /// hook of it like any other. (Its `transcript_path` stays the subagent's rollout, whose
    /// sandbox is the one its tools run in.) Called before anything else reads the input.
    pub fn of_parent_turn(&self, agent: Agent, input: &mut Value) {
        if agent != Agent::Codex || s_str(input, "agent_id").is_none_or(str::is_empty) {
            return;
        }
        if let Some(turn) = session_key(agent, input)
            .and_then(|sid| self.sessions.get(&sid))
            .and_then(|s| s.rec.turn_prompt_id.clone())
        {
            input["turn_id"] = Value::String(turn);
        }
    }

    pub fn hook_turn_gen(&self, agent: Agent, input: &Value) -> Option<i64> {
        let sid = session_key(agent, input)?;
        self.sessions.get(&sid).map(|s| s.rec.turn_gen)
    }

    /// Claude, after a restart: a Stop of a session whose launch check turn may still run
    /// names no turn. The transcript to read its last prompt from, to tell whether it is
    /// that turn's.
    pub fn last_prompt_wanted(&self, agent: Agent, event: &str, input: &Value) -> Option<String> {
        if agent != Agent::Claude || event != "Stop" {
            return None;
        }
        let s = self.sessions.get(&session_key(agent, input)?)?;
        (s.rec.check_turn && !s.rec.synced)
            .then(|| s_str(input, "transcript_path").map(str::to_owned))
            .flatten()
    }

    /// Hands over what `last_prompt_wanted` asked to read, for the next hook.
    pub fn set_hook_last_prompt(&mut self, prompt: Option<String>) {
        self.hook_last_prompt = prompt;
    }

    /// A current hook of session `sid` that shows a turn other than its launch's check
    /// turn ends that: an unmarked prompt, or (Codex) another turn's id. Its turn is then
    /// mirrored as usual.
    fn check_turn_disproved(&mut self, sid: &str, event: &str, input: &Value) {
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        if !s.rec.check_turn {
            return;
        }
        let unmarked = event == "UserPromptSubmit"
            && crate::launch::marker(s_str(input, "prompt").unwrap_or("")).is_none();
        let other = s.rec.agent == Agent::Codex
            && prompt_id(input).is_some_and(|id| Some(&id) != s.rec.turn_prompt_id.as_ref());
        if unmarked || other {
            tracing::debug!(sid, "a launch's check turn is over");
            s.rec.check_turn = false;
            s.on_turn = false;
            self.dirty.insert(sid.to_owned());
        }
    }

    pub fn transcript_wanted(
        &self,
        agent: Agent,
        event: &str,
        input: &Value,
    ) -> Option<transcript::Want> {
        if parse_denrei_command(agent, event, input) == Some(DenreiCommand::On) {
            let path = s_str(input, "transcript_path")?.to_owned();
            return Some(transcript::Want::Start { path });
        }
        let sid = session_key(agent, input)?;
        let s = self.sessions.get(&sid)?;
        if !self.rc_is_on(&sid) {
            return None;
        }
        Some(transcript::Want::New {
            path: s.rec.transcript_path.clone()?,
            offset: s.rec.transcript_offset,
            mark: s.rec.transcript_file.clone(),
        })
    }

    /// Codex: the rollout to read again right before an instruction or an allow is handed
    /// over (see `note_sandbox`).
    pub fn sandbox_recheck(&self, sid: &str) -> Option<String> {
        let s = self.sessions.get(sid)?;
        if s.rec.agent != Agent::Codex
            || self.cfg.allow_unsafe_modes
            || !self.rc_is_on(sid)
            || self.is_owned(sid)
        {
            return None;
        }
        s.rollout.clone()
    }

    /// Whether the `Stop` hook waiting as `waiter` still waits (a reading taken for it is of
    /// the current turn).
    pub fn waiter_current(&self, sid: &str, waiter: u64) -> bool {
        self.sessions
            .get(sid)
            .and_then(|s| s.waiter.as_ref())
            .is_some_and(|w| w.id == waiter)
    }

    /// Codex: records a sandbox read off the lock from the session's current rollout.
    pub fn note_sandbox(&mut self, sid: &str, reading: SandboxReading) {
        if let Some(s) = self.sessions.get_mut(sid)
            && s.rollout.as_deref() == Some(reading.0.as_str())
        {
            s.sandbox = Some(reading);
        }
    }

    /// Codex: whether the session at `rollout`, with the sandbox last read, may be controlled
    /// remotely. Fails closed: no rollout (an `--ephemeral` session), one that can't be read,
    /// or one with no sandbox settings counts like no sandbox.
    fn codex_verdict(
        &self,
        agent: Agent,
        sid: &str,
        rollout: Option<&str>,
        reading: Option<&SandboxReading>,
    ) -> Result<(), Unsafe> {
        // A thread the daemon runs: each turn it starts names its sandbox, never full access
        // (`crate::owned::codex`), so the rollout's isn't read.
        if agent != Agent::Codex || self.cfg.allow_unsafe_modes || self.is_owned(sid) {
            return Ok(());
        }
        let unverified = |why: &str| {
            tracing::warn!(
                sid,
                code = "codex.sandbox_unknown",
                why,
                "the sandbox can't be verified"
            );
            Err(Unsafe::Unverified)
        };
        let Some(path) = rollout else {
            return unverified("the session has no rollout");
        };
        match reading.filter(|(p, _)| p == path).map(|(_, sb)| sb) {
            None => unverified("the rollout wasn't read"),
            Some(codex::Sandbox::Unknown(why)) => unverified(why),
            Some(codex::Sandbox::Unsafe(why)) => Err(Unsafe::Unsandboxed(*why)),
            Some(codex::Sandbox::Safe) => Ok(()),
        }
    }

    /// Codex: turns rc off for a connected session whose sandbox is off or can't be
    /// verified, from the sandbox last read. Returns true when it did.
    fn drop_unsafe_codex(&mut self, sid: &str) -> bool {
        let Some(s) = self.sessions.get(sid) else {
            return false;
        };
        if !self.rc_is_on(sid) {
            return false;
        }
        let verdict =
            self.codex_verdict(s.rec.agent, sid, s.rollout.as_deref(), s.sandbox.as_ref());
        match verdict {
            Ok(()) => false,
            Err(Unsafe::Unsandboxed(why)) => {
                self.turn_off_unsafe(sid, why);
                true
            }
            Err(Unsafe::Unverified) => {
                self.turn_off_unsafe(sid, UnsafeMode::Unverifiable);
                true
            }
        }
    }

    /// Codex: turns rc off when a subagent's sandbox, read from its own rollout, is off or
    /// can't be verified. Returns true when it did.
    fn drop_unsafe_subagent(
        &mut self,
        sid: &str,
        rollout: Option<&str>,
        reading: Option<&SandboxReading>,
    ) -> bool {
        let Some(s) = self.sessions.get(sid) else {
            return false;
        };
        if !self.rc_is_on(sid) {
            return false;
        }
        match self.codex_verdict(s.rec.agent, sid, rollout, reading) {
            Ok(()) => false,
            Err(Unsafe::Unsandboxed(why)) => {
                self.turn_off_unsafe(sid, why);
                true
            }
            Err(Unsafe::Unverified) => {
                self.turn_off_unsafe(sid, UnsafeMode::Unverifiable);
                true
            }
        }
    }

    /// Codex: the rollout to read right before a device's allow reaches the hook waiting
    /// with `key` (the session's, or a subagent's own), or `None` when no allow awaits that
    /// check (`finish_allow`).
    pub fn allow_gate(&self, sid: &str, key: u64) -> Option<Option<String>> {
        let s = self.sessions.get(sid)?;
        s.allowing
            .iter()
            .find(|a| a.key == key)
            .map(|a| a.rollout.clone().or_else(|| s.rollout.clone()))
    }

    /// Codex: the final check of a device's allow, with the sandbox just read from the
    /// rollout `allow_gate` named. The allow goes to the hook only while rc is still on from
    /// the same `rc on`, its turn is current and not stopping, the reading is of the
    /// session's current rollout and shows a sandbox, and it is recorded; then it is shown
    /// as decided. A stopping turn gets a denial. Otherwise the request is handed back to
    /// the PC (and rc turned off if the sandbox is off or can't be verified).
    pub fn finish_allow(
        &mut self,
        sid: &str,
        key: u64,
        reading: Option<SandboxReading>,
        deadline: Instant,
    ) -> AllowCheck {
        let Some(s) = self.sessions.get_mut(sid) else {
            return AllowCheck::HandBack;
        };
        let Some(pos) = s.allowing.iter().position(|a| a.key == key) else {
            return AllowCheck::HandBack;
        };
        let a = s.allowing.remove(pos);
        let stopping = s.rec.turn == TurnState::Stopping || s.rec.stop_requested;
        // An interrupt ends the turn without a new generation.
        let same_turn = s.rec.turn_gen == a.turn_gen && s.rec.turn != TurnState::Idle;
        let fresh = reading
            .as_ref()
            .is_some_and(|(p, _)| a.rollout.as_ref().or(s.rollout.as_ref()) == Some(p));
        let current = self.rc_is_on(sid) && self.sessions[sid].rec.rc_epoch == a.rc_epoch;
        // A stop is of the current turn: a request of an earlier one goes back to the PC.
        let check = if !current || !same_turn {
            AllowCheck::HandBack
        } else if stopping {
            AllowCheck::Deny(STOP_REASON.into())
        } else if Instant::now() >= deadline || !fresh {
            // The hook's wait ended during the read (a stop above still denies), or the
            // session moved on during it: what was read can't vouch for it.
            AllowCheck::HandBack
        } else {
            let reading = reading.expect("fresh");
            let unsafe_ = match &a.rollout {
                // A subagent's request: its own sandbox.
                Some(rollout) => self.drop_unsafe_subagent(sid, Some(rollout), Some(&reading)),
                None => {
                    self.note_sandbox(sid, reading);
                    self.drop_unsafe_codex(sid)
                }
            };
            if unsafe_ {
                AllowCheck::HandBack
            } else {
                AllowCheck::Allow
            }
        };
        self.settle_allow(sid, key, a, check)
    }

    /// Owned Codex: the final check of a device's allow of the request waiting with `key`,
    /// right before the driver answers Codex. As `finish_allow`, without a reading: each
    /// turn the daemon starts names its own sandbox. The allow goes to Codex only while rc
    /// is still on from the same `rc on` and its turn is current and not stopping, and once
    /// it is recorded; a stopping turn gets a denial; otherwise the request isn't the
    /// device's to answer any more (`HandBack`).
    pub fn owned_finish_allow(&mut self, sid: &str, key: u64) -> AllowCheck {
        let Some(s) = self.sessions.get_mut(sid) else {
            return AllowCheck::HandBack;
        };
        let Some(pos) = s.allowing.iter().position(|a| a.key == key) else {
            return AllowCheck::HandBack;
        };
        let a = s.allowing.remove(pos);
        let stopping = s.rec.turn == TurnState::Stopping || s.rec.stop_requested;
        let same_turn = s.rec.turn_gen == a.turn_gen && s.rec.turn != TurnState::Idle;
        let current = self.rc_is_on(sid) && self.sessions[sid].rec.rc_epoch == a.rc_epoch;
        let check = if !current || !same_turn {
            AllowCheck::HandBack
        } else if stopping {
            AllowCheck::Deny(STOP_REASON.into())
        } else {
            AllowCheck::Allow
        };
        self.settle_allow(sid, key, a, check)
    }

    /// What a final check of allow `a` decided (`check`) is recorded and shown; `check`, or
    /// `HandBack` when it couldn't be recorded.
    fn settle_allow(&mut self, sid: &str, key: u64, a: Allowing, check: AllowCheck) -> AllowCheck {
        match &check {
            AllowCheck::Allow => {
                self.ops.push(StoreOp::Approval(a.rec.clone()));
                self.handing_over(key, a.n, a.rec);
                self.emit(
                    sid,
                    EventBody::ApprovalResolved {
                        n: a.n,
                        decision: a.resolution,
                        by: Some(a.by),
                    },
                );
            }
            AllowCheck::Deny(_) => {
                // Denied by the stop, not by the device that allowed it.
                let rec = ApprovalRec {
                    status: "denied",
                    decided_by: None,
                    decision: Some("deny".into()),
                    reason: None,
                    ..a.rec
                };
                self.ops.push(StoreOp::Approval(rec.clone()));
                self.handing_over(key, a.n, rec);
                self.emit(
                    sid,
                    EventBody::ApprovalResolved {
                        n: a.n,
                        decision: ApprovalResolution::Deny,
                        by: None,
                    },
                );
            }
            AllowCheck::HandBack => self.hand_back_allow(sid, a),
        }
        // Written to SQLite under the engine lock, by design: the daemon is the database's
        // only writer (WAL), so CLI reads don't block it, and the allow must be on disk
        // before it reaches the agent.
        self.commit();
        if self.store_failed || self.stopped {
            // Not recorded: it must not reach the agent.
            return AllowCheck::HandBack;
        }
        check
    }

    /// An allow that didn't reach the hook: the PC decides.
    fn hand_back_allow(&mut self, sid: &str, a: Allowing) {
        // Kept in the store as over for devices: nothing in memory follows it any more,
        // so a pending row would only pile up for a restart to expire.
        let rec = ApprovalRec {
            status: "expired",
            decided_by: None,
            decision: None,
            reason: None,
            ..a.rec
        };
        self.ops.push(StoreOp::Approval(rec));
        self.emit(
            sid,
            EventBody::ApprovalResolved {
                n: a.n,
                decision: ApprovalResolution::HandedBack,
                by: None,
            },
        );
    }

    /// The first hook after an unsynced period tells the daemon what the agent is doing.
    fn resync_running(&mut self, sid: &str, input: &Value) {
        // A hook of an earlier turn tells nothing about the current one.
        if self.is_stale_hook(sid, input) || self.stale_gen(sid, input) {
            return;
        }
        // Nor does what goes on beside it.
        if self.of_background_agent(sid, input) {
            return;
        }
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        // Codex names the turn in every hook; Claude Code only when a prompt is submitted.
        let seen = match s.rec.agent {
            Agent::Codex => prompt_id(input),
            Agent::Claude => None,
        };
        if s.rec.synced {
            // Claude Code: a background subagent's hook between turns is the agent's own work.
            if s.rec.agent == Agent::Claude
                && s.rec.turn == TurnState::Idle
                && s.waiter.is_none()
                && s_str(input, "agent_id").is_some_and(|a| {
                    s.background
                        .iter()
                        .any(|t| t.kind == "subagent" && t.id == a)
                })
            {
                self.background_turn(sid, prompt_id(input));
                return;
            }
            // A late hook of the Codex turn that already ended starts nothing.
            if s.rec.turn == TurnState::Idle && (seen.is_none() || seen != s.rec.turn_prompt_id) {
                // A turn we didn't see start (for example input queued at the PC during a wait).
                // The wait is over: an instruction offered to it and not yet acknowledged
                // stays queued, unless it answered an earlier event (`drop_bound_replies`).
                s.rec.turn_prompt_id = seen;
                self.release_waiter(sid);
                self.set_turn(sid, TurnState::Running, Some(Origin::Pc));
            }
            return;
        }
        s.rec.synced = true;
        self.dirty.insert(sid.to_owned());
        // Codex naming the turn last seen: the same turn goes on (its generation, state
        // and start stay); a turn that already ended sends no more hooks.
        if seen.is_some() && seen == s.rec.turn_prompt_id {
            if s.rec.turn == TurnState::Idle {
                return;
            }
            let state = s.rec.turn;
            self.set_turn(sid, state, None);
            return;
        }
        let other_turn = seen.is_some();
        s.rec.turn_prompt_id = seen;
        // A stop asked for an earlier turn is not this one's.
        let state = if s.rec.turn == TurnState::Stopping && !other_turn {
            TurnState::Stopping
        } else {
            if other_turn {
                s.rec.stop_requested = false;
            }
            TurnState::Running
        };
        self.set_turn(sid, state, Some(Origin::Pc));
    }

    /// A `Stop` or `PermissionRequest` from a PC turn other than the current one: the user
    /// already started a newer turn, so it must not end or block that one.
    fn is_stale_hook(&self, sid: &str, input: &Value) -> bool {
        let (Some(s), Some(pid)) = (self.sessions.get(sid), prompt_id(input)) else {
            return false;
        };
        let before = s
            .prompts_before
            .as_ref()
            .is_some_and(|(g, list)| *g == s.rec.turn_gen && list.contains(&pid));
        // A hook of a turn an interrupt already ended (handled late) ends or opens nothing.
        let stale = s.interrupted.as_ref() == Some(&pid)
            || s.rec.turn_prompt_id.as_ref().is_some_and(|cur| {
                *cur != pid
                    && !before
                    && match turn_newer(cur, &pid) {
                        // Codex turn ids tell which turn is older, after a restart too.
                        Some(newer) => !newer,
                        None => {
                            s.rec.synced
                                && s.rec.turn_origin == Some(Origin::Pc)
                                && s.rec.turn != TurnState::Idle
                        }
                    }
            });
        if stale {
            tracing::debug!(sid, "ignored a hook from an earlier turn");
        }
        stale
    }

    /// A hook that arrived in an earlier turn generation than the current one: of an
    /// earlier turn, unless it names the current Codex turn (which a device continued).
    fn stale_gen(&self, sid: &str, input: &Value) -> bool {
        self.before_the_stop(sid)
            || self.stop_from_before(sid)
                && !self.codex_newer_turn(sid, input)
                && !self.sessions.get(sid).is_some_and(|s| {
                    s.rec.agent == Agent::Codex
                        && prompt_id(input).is_some()
                        && prompt_id(input) == s.rec.turn_prompt_id
                })
                && !self.of_background_turn(sid, input)
    }

    /// Claude Code: a hook that arrived before the `Stop` that ended the latest turn, handled
    /// after it (its reads took a while), is of the turn that ended. (Claude's `Stop` starts
    /// no generation, and its hooks name no turn of their own.)
    fn before_the_stop(&self, sid: &str) -> bool {
        self.sessions.get(sid).is_some_and(|s| {
            s.rec.agent == Agent::Claude
                && s.rec.turn == TurnState::Idle
                && self.hook_arrival < s.idle_since
        })
    }

    /// Claude Code: a background subagent's hook that arrived between turns, while another
    /// hook started the turn of the agent's own background work, is of that turn.
    fn of_background_turn(&self, sid: &str, input: &Value) -> bool {
        let Some(s) = self.sessions.get(sid) else {
            return false;
        };
        s.rec.agent == Agent::Claude
            && s.background_from
                .is_some_and(|g| self.hook_turn_gen == Some(g) && s.rec.turn_gen == g + 1)
            && self.hook_arrival > s.idle_since
            && s_str(input, "agent_id").is_some_and(|a| {
                s.background
                    .iter()
                    .any(|t| t.kind == "subagent" && t.id == a)
            })
    }

    /// A Codex hook naming a turn newer than the current one (UUIDv7 order): current,
    /// whatever generation it arrived in.
    fn codex_newer_turn(&self, sid: &str, input: &Value) -> bool {
        let (Some(s), Some(pid)) = (self.sessions.get(sid), prompt_id(input)) else {
            return false;
        };
        s.rec.agent == Agent::Codex
            && s.rec
                .turn_prompt_id
                .as_ref()
                .is_some_and(|cur| turn_newer(cur, &pid) == Some(true))
    }

    /// Codex input of a turn older than the current one (its hook was handled late): it
    /// starts nothing and settles nothing.
    fn is_older_codex_turn(&self, sid: &str, input: &Value) -> bool {
        let (Some(s), Some(pid)) = (self.sessions.get(sid), prompt_id(input)) else {
            return false;
        };
        s.rec.agent == Agent::Codex
            && (s.interrupted.as_ref() == Some(&pid)
                || s.rec
                    .turn_prompt_id
                    .as_ref()
                    .is_some_and(|cur| *cur != pid && turn_newer(cur, &pid) == Some(false)))
    }

    /// A `Stop` handled after a newer turn began (it waited on the transcript read): it ends
    /// an earlier turn, and must not end or wait in the newer one.
    fn stop_from_before(&self, sid: &str) -> bool {
        self.hook_turn_gen
            .is_some_and(|g| self.sessions.get(sid).is_some_and(|s| s.rec.turn_gen != g))
    }

    /// Codex names the turn in every hook. A current hook (not stale) naming another turn
    /// than the one last seen belongs to a turn that started at the PC unseen (its input's
    /// hook was missed, or came while the daemon was down): what the earlier turn left,
    /// a stop asked for it included, is over before the hook is handled.
    fn is_unseen_turn(&self, sid: &str, input: &Value) -> bool {
        let Some(s) = self.sessions.get(sid) else {
            return false;
        };
        s.rec.agent == Agent::Codex
            && self.rc_is_on(sid)
            && matches!(
                (prompt_id(input), s.rec.turn_prompt_id.as_ref()),
                (Some(pid), Some(cur)) if pid != *cur
            )
    }

    /// A turn started at the PC that no input hook showed: as `on_prompt` does for a new
    /// turn, the previous one is over.
    fn unseen_turn(&mut self, sid: &str, input: &Value) {
        tracing::debug!(sid, "a turn started at the PC unseen");
        self.release_waiter(sid);
        self.report_unknown_delivery(sid);
        self.close_approvals(sid, ApprovalResolution::Pc);
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        s.inflight.clear();
        s.on_turn = false;
        s.rec.check_turn = false;
        s.rec.stop_requested = false;
        s.rec.turn_prompt_id = prompt_id(input);
        self.set_turn(sid, TurnState::Running, Some(Origin::Pc));
        // The hook being handled belongs to the turn it just started.
        if let Some(s) = self.sessions.get(sid) {
            self.hook_turn_gen = Some(s.rec.turn_gen);
        }
    }

    /// As `unseen_turn`, for a session with rc off: only what the earlier turn left, a
    /// stop asked for it above all, is over. Its turns aren't followed otherwise.
    fn unseen_turn_rc_off(&mut self, sid: &str, input: &Value) {
        let Some(s) = self.sessions.get(sid) else {
            return;
        };
        let pid = prompt_id(input);
        if s.rec.agent != Agent::Codex
            || self.rc_is_on(sid)
            || pid.is_none()
            || pid == s.rec.turn_prompt_id
        {
            return;
        }
        let leftover = s.rec.stop_requested || s.rec.turn == TurnState::Stopping;
        let s = self.sessions.get_mut(sid).expect("checked");
        s.rec.turn_prompt_id = pid;
        s.rec.stop_requested = false;
        self.dirty.insert(sid.to_owned());
        if leftover {
            tracing::debug!(sid, "a turn started at the PC unseen ended a stop");
            self.close_approvals(sid, ApprovalResolution::Pc);
            self.set_turn(sid, TurnState::Idle, None);
        }
    }

    fn on_prompt(&mut self, agent: Agent, sid: &str, event: &str, input: &Value) -> Option<Value> {
        // denrei's own prompts: a launch's first prompt, or a Codex wake.
        if event == "UserPromptSubmit"
            && crate::launch::marker(s_str(input, "prompt").unwrap_or("")).is_some()
        {
            return self.on_marked(sid);
        }
        let pid = prompt_id(input);
        // Claude sends a command twice (`UserPromptExpansion`, then `UserPromptSubmit`) with
        // one `prompt_id`. Codex has one hook per input, and more input for a running turn
        // keeps its `turn_id`.
        let dedup = if agent == Agent::Claude {
            pid.clone()
        } else {
            None
        };
        // Input of an older Codex turn handled late, a denrei command included: what came
        // after it stands.
        if self.is_older_codex_turn(sid, input) {
            tracing::debug!(sid, "ignored input of an earlier turn");
            return None;
        }
        // The daemon's own report of a prompt typed at the Mac in a thread it runs: the plugin's
        // hook there blocks a denrei command before it is a prompt.
        let reported = input.get("denrei_run").is_some();
        if !reported && let Some(cmd) = parse_denrei_command(agent, event, input) {
            if dedup.is_some() && self.handled_commands.get(sid) == dedup.as_ref() {
                return None;
            }
            if let Some(p) = &dedup {
                self.handled_commands.insert(sid.to_owned(), p.clone());
            }
            // Hooks of commands typed one after the other can be handled out of order (an
            // rc on reads the sandbox first): an rc on typed before the latest rc off, or
            // that can't be told to be after it, leaves rc off.
            // An rc off of a session not known yet counts too: its first rc on may still be
            // under way.
            let stamp = (pid.clone(), self.hook_arrival);
            match cmd {
                DenreiCommand::Off => {
                    if self.rc_off_typed.len() >= 1024 {
                        let known = &self.sessions;
                        self.rc_off_typed.retain(|k, _| known.contains_key(k));
                    }
                    let newer = self
                        .rc_off_typed
                        .get(sid)
                        .is_none_or(|o| typed_after(o, &stamp));
                    if newer {
                        self.rc_off_typed.insert(sid.to_owned(), stamp);
                    }
                }
                DenreiCommand::On => {
                    if self
                        .rc_off_typed
                        .get(sid)
                        .is_some_and(|o| !typed_after(o, &stamp))
                    {
                        tracing::info!(sid, "ignored an rc on typed before an rc off");
                        return block(format!(
                            "denrei: still off: {} was typed after this.",
                            spelled(agent, "off")
                        ));
                    }
                }
                DenreiCommand::Status => {}
            }
            return match cmd {
                DenreiCommand::On => self.cmd_on(agent, sid, event, input),
                DenreiCommand::Off => self.cmd_off(sid),
                DenreiCommand::Status => block(self.status_line(agent, sid)),
            };
        }
        if event == "UserPromptExpansion" {
            return None;
        }
        if dedup.is_some() && self.handled_commands.get(sid) == dedup.as_ref() {
            return None;
        }
        let turn = self.sessions.get(sid)?.rec.turn;
        let prompt = s_str(input, "prompt").unwrap_or("").to_owned();
        let is_user = s_str(input, "source").is_none_or(|src| src == "user")
            && !prompt.trim_start().starts_with("<task-notification>");
        if !self.rc_is_on(sid) {
            // New input at the PC confirms a stop that was still pending.
            if turn == TurnState::Stopping {
                self.set_turn(sid, TurnState::Idle, None);
            }
            let s = self.sessions.get_mut(sid)?;
            let new_turn = pid.is_none() || pid != s.rec.turn_prompt_id;
            if is_user && new_turn {
                s.rec.check_turn = false;
            }
            let leftover = s.rec.stop_requested || !s.approvals.is_empty();
            if is_user && leftover && new_turn {
                // A new turn: what the previous one left (a deferred stop, requests answered
                // at the PC) no longer applies to it.
                s.rec.stop_requested = false;
                s.inflight.clear();
                self.dirty.insert(sid.to_owned());
                self.close_approvals(sid, ApprovalResolution::Pc);
            }
            return None;
        }
        if self.check_unsafe(sid, input) {
            return None;
        }
        if !is_user {
            // Background notifications are not the user taking over. A task notification
            // wakes the session to go on with what finished.
            if prompt.trim_start().starts_with("<task-notification>") {
                self.on_task_notification(sid, pid, &prompt);
            }
            return None;
        }
        let s = &self.sessions[sid];
        // Codex names the turn, so more input for it is known after a restart too.
        let same_turn = (s.rec.synced || s.rec.agent == Agent::Codex)
            && s.turn_active()
            && pid.is_some()
            && pid == s.rec.turn_prompt_id;
        if same_turn && !self.sessions[sid].rec.synced {
            let s = self.sessions.get_mut(sid).expect("checked");
            s.rec.synced = true;
            self.dirty.insert(sid.to_owned());
        }
        if !same_turn && self.drop_unsafe_codex(sid) {
            return None;
        }
        if !same_turn {
            // A new turn at the PC ends the previous one.
            self.release_waiter(sid);
            self.report_unknown_delivery(sid);
            self.close_approvals(sid, ApprovalResolution::Pc);
            let s = self.sessions.get_mut(sid).expect("checked");
            s.inflight.clear();
            s.on_turn = false;
            s.rec.check_turn = false;
            s.rec.stop_requested = false;
            s.rec.synced = true;
            s.rec.turn_prompt_id = pid;
            self.set_turn(sid, TurnState::Running, Some(Origin::Pc));
        }
        self.pull_transcript(sid, None);
        if !prompt.trim().is_empty() {
            let text = self.clip(&prompt, MAX_EVENT_TEXT);
            self.emit(
                sid,
                EventBody::MessageUser {
                    origin: Origin::Pc,
                    device: None,
                    command_id: None,
                    text,
                    attachments: Vec::new(),
                    command: None,
                },
            );
        }
        None
    }

    fn cmd_on(&mut self, agent: Agent, sid: &str, event: &str, input: &Value) -> Option<Value> {
        if self.is_unsafe(input) {
            let what = match agent {
                Agent::Claude => "bypasses permission prompts (bypassPermissions)",
                Agent::Codex => "never asks for approval (approval_policy = \"never\")",
            };
            return block(format!(
                "denrei: not turned on. This session {what}, so it can't be controlled remotely. \
                 Set attach.allow_unsafe_modes = true to allow it."
            ));
        }
        let reading = self.hook_sandbox.clone();
        match self.codex_verdict(
            agent,
            sid,
            s_str(input, "transcript_path"),
            reading.as_ref(),
        ) {
            Ok(()) => {}
            Err(Unsafe::Unsandboxed(why)) => {
                return block(format!(
                    "denrei: not turned on. This session {}, so it can't be controlled remotely. \
                     Set attach.allow_unsafe_modes = true to allow it.",
                    why.english()
                ));
            }
            Err(Unsafe::Unverified) => {
                return block(
                    "denrei: denrei can't verify this Codex session's sandbox (for example an \
                     --ephemeral session), so remote control stays off.",
                );
            }
        }
        let was_on = self.connect(agent, sid, input, reading, Origin::Pc, Surface::Terminal);
        let devices = match self.channel_count() {
            0 => "No device is connected right now; instructions sent later will still reach this session.".to_owned(),
            1 => "1 device is connected.".to_owned(),
            n => format!("{n} devices are connected."),
        };
        let again = if was_on {
            " (it was already on; reconnected)"
        } else {
            ""
        };
        let off = spelled(agent, "off");
        let context = format!(
            "denrei: remote control is now ON for this session{again}. {devices} \
             For this reply only: answer with exactly one short line confirming that remote control is on, \
             followed by \"To disconnect, press Esc to leave the wait, then {off}.\" Do not use any tools. \
             Do not mention remote control in later replies."
        );
        Some(json!({"hookSpecificOutput": {"hookEventName": event, "additionalContext": context}}))
    }

    /// Connects session `sid` from its current hook, as `on` at the PC (`by: Pc`) or a
    /// launch's binding (`by: Device`): a new epoch, synced, a turn running from `by` that
    /// isn't mirrored. Creates the session if it is new. Returns whether rc was already on.
    fn connect(
        &mut self,
        agent: Agent,
        sid: &str,
        input: &Value,
        reading: Option<SandboxReading>,
        by: Origin,
        surface: Surface,
    ) -> bool {
        self.connect_turn(agent, sid, input, reading, by, surface, true)
    }

    /// `connect`; `turn`: the hook that connects it is of a turn that runs (`on` typed in
    /// one, a launch's first prompt). A conversation the daemon starts has none yet.
    #[allow(clippy::too_many_arguments)]
    fn connect_turn(
        &mut self,
        agent: Agent,
        sid: &str,
        input: &Value,
        reading: Option<SandboxReading>,
        by: Origin,
        surface: Surface,
        turn: bool,
    ) -> bool {
        let now = now_ms();
        if let Some(s) = self.sessions.get_mut(sid) {
            // Learnt again from the next hooks of this epoch.
            s.background.clear();
            s.subagents.clear();
        }
        let cwd = s_str(input, "cwd").unwrap_or("").to_owned();
        let transcript_path = s_str(input, "transcript_path").map(str::to_owned);
        let first = !self.sessions.contains_key(sid);
        if first {
            // Above every epoch, generation and approval number a purged session had, so
            // nothing a device kept for one of them matches this session.
            let floor = self.store.session_floor().unwrap_or_else(|e| {
                tracing::warn!(error = %e, "reading the session floor failed");
                0
            });
            let agent_session_id = sid
                .split_once(':')
                .map(|(_, id)| id.to_owned())
                .unwrap_or_default();
            let rec = SessionRec {
                id: sid.to_owned(),
                agent,
                agent_session_id,
                cwd: cwd.clone(),
                label: None,
                surface,
                status: SessionStatus::Active,
                rc: false,
                rc_epoch: floor,
                rc_epoch_at: now,
                synced: true,
                turn: TurnState::Idle,
                turn_gen: floor,
                turn_origin: None,
                turn_prompt_id: None,
                delivery_command_id: None,
                stop_requested: false,
                approval_seq: floor,
                created_by: by,
                created_at: now,
                last_active_at: now,
                closed_at: None,
                last_seq: 0,
                transcript_path: None,
                transcript_offset: 0,
                transcript_file: None,
                transcript_echoes: Vec::new(),
                transcript_reply_at: None,
                check_turn: false,
                title: None,
            };
            self.sessions.insert(sid.to_owned(), Session::new(rec));
        }
        // rc on again: the previous turn is over, and so is the previous epoch's queue.
        self.report_unknown_delivery(sid);
        self.release_waiter(sid);
        self.discard_queue(sid, Text::reconnected());
        self.close_approvals(sid, ApprovalResolution::Expired);
        let s = self.sessions.get_mut(sid).expect("inserted");
        let was_on = s.rec.rc;
        s.rec.status = SessionStatus::Active;
        s.rec.closed_at = None;
        if !cwd.is_empty() {
            s.rec.cwd = cwd;
        }
        s.rec.rc = true;
        s.rec.rc_epoch += 1;
        s.rec.rc_epoch_at = now;
        s.rec.synced = true;
        s.rec.stop_requested = false;
        s.rec.turn_prompt_id = prompt_id(input);
        s.rec.last_active_at = now;
        s.inflight.clear();
        s.on_turn = turn;
        s.rec.check_turn = false;
        // Read outside the lock before the hook. Without that read, mirroring starts from
        // the end of the transcript as the next hook finds it.
        let (last_prompt, last_reply, offset) = match self.hook_transcript.take() {
            Some(transcript::Reading::Start {
                path,
                prompt,
                reply,
                len,
            }) if transcript_path.as_ref() == Some(&path) => (prompt, reply, len),
            _ => (None, None, transcript::FROM_THE_END),
        };
        // A launch's check isn't context to show.
        let (last_prompt, last_reply) = match last_prompt {
            Some(p) if crate::launch::is_marked(p.trim_start()) => (None, None),
            p => (p, last_reply),
        };
        let s = self.sessions.get_mut(sid).expect("checked");
        s.rec.transcript_offset = offset;
        s.rec.transcript_file = None;
        s.rollout = transcript_path.clone();
        s.sandbox = reading;
        s.rec.transcript_path = transcript_path;
        s.tail_hold = None;
        s.tail_gone = false;
        self.dirty.insert(sid.to_owned());
        self.emit(
            sid,
            EventBody::SessionConnected {
                by,
                last_prompt: last_prompt.map(|t| self.clip(&t, MAX_CONTEXT_TEXT)),
                last_reply: last_reply.map(|t| self.clip(&t, MAX_CONTEXT_TEXT)),
            },
        );
        if turn {
            self.set_turn(sid, TurnState::Running, Some(by));
        } else {
            self.set_turn(sid, TurnState::Idle, None);
        }
        was_on
    }

    fn cmd_off(&mut self, sid: &str) -> Option<Value> {
        if !self.rc_is_on(sid) {
            return block("denrei: this session is not connected.");
        }
        self.rc_off(sid, Origin::Pc, Text::turned_off_at_pc());
        block("denrei: off. This session is no longer connected to your devices.")
    }

    fn status_line(&self, agent: Agent, sid: &str) -> String {
        match self.sessions.get(sid) {
            Some(s) if s.rec.rc && s.rec.status == SessionStatus::Active => format!(
                "denrei: on. Devices connected: {}. Queued instructions: {}.",
                self.channel_count(),
                s.queue.len()
            ),
            Some(s) => format!(
                "denrei: off. Use {} to connect this session.",
                spelled(s.rec.agent, "on")
            ),
            None => format!(
                "denrei: off. Use {} to connect this session.",
                spelled(agent, "on")
            ),
        }
    }

    fn on_pre_tool(&mut self, sid: &str, input: &Value, diff: Option<String>) -> Option<Value> {
        // A late hook of an earlier turn must not change the current one; while a stop is
        // underway it is denied all the same, since which turn it is may be unclear (a
        // resync after a restart starts a generation within the same turn).
        let stale = self.is_stale_hook(sid, input) || self.stale_gen(sid, input);
        let s = self.sessions.get_mut(sid)?;
        if !stale && s.rec.stop_requested && s.open_or_handed_back() == 0 {
            // A stop deferred behind a PC approval takes effect now, even if rc is off.
            s.rec.stop_requested = false;
            self.set_turn(sid, TurnState::Stopping, None);
        }
        // A stop ends the turn, not what a background subagent does.
        let aside = self.of_background_agent(sid, input);
        let s = self.sessions.get(sid)?;
        if s.rec.turn == TurnState::Stopping && !aside {
            if !stale {
                self.hook_seen(sid);
            }
            return deny_tool(STOP_REASON);
        }
        if stale {
            return None;
        }
        // A launch's check turn never uses tools, rc on or not.
        if s.rec.check_turn {
            self.hook_seen(sid);
            return deny_tool(CHECK_REASON);
        }
        if !self.rc_is_on(sid) {
            return None;
        }
        self.hook_seen(sid);
        self.resync_running(sid, input);
        self.pull_transcript(sid, None);
        let name = s_str(input, "tool_name").unwrap_or("").to_owned();
        let tool_input = input.get("tool_input").cloned().unwrap_or(Value::Null);
        let tool_use_id = s_str(input, "tool_use_id").map(str::to_owned);
        let agent_id = s_str(input, "agent_id").map(str::to_owned);
        let diff = diff.or_else(|| {
            (name == "apply_patch")
                .then(|| s_str(&tool_input, "command").map(str::to_owned))
                .flatten()
        });
        let s = self.sessions.get_mut(sid).expect("checked");
        s.inflight.push(InflightTool {
            tool_use_id: tool_use_id.clone(),
            name: name.clone(),
            input: tool_input.clone(),
            agent_id: agent_id.clone(),
        });
        if s.inflight.len() > 256 {
            s.inflight.remove(0);
        }
        let summary = self.masked_summary(&name, &tool_input);
        let shown = display_input(&self.masked(&tool_input));
        self.emit(
            sid,
            EventBody::ToolStarted {
                tool_use_id,
                summary,
                input: shown,
                diff_detail: diff_detail(&name, diff.as_deref()),
                name,
                diff,
                subagent: agent_id.is_some(),
            },
        );
        None
    }

    fn on_post_tool(&mut self, sid: &str, input: &Value) -> Option<Value> {
        let rc = self.rc_is_on(sid);
        if rc {
            self.hook_seen(sid);
            self.resync_running(sid, input);
        }
        let tool_use_id = s_str(input, "tool_use_id").map(str::to_owned);
        let name = s_str(input, "tool_name").unwrap_or("").to_owned();
        let response = input.get("tool_response").cloned().unwrap_or(Value::Null);
        let s = self.sessions.get_mut(sid)?;
        if let Some(id) = &tool_use_id {
            s.inflight.retain(|t| t.tool_use_id.as_ref() != Some(id));
            // A request handed back to the terminal and allowed there.
            if let Some(pos) = s
                .approvals
                .iter()
                .position(|a| !a.device_open && a.tool_use_id.as_ref() == Some(id))
            {
                let a = s.approvals.remove(pos);
                if let Some(n) = a.n {
                    let mut rec = Self::approval_rec(sid, &a, "allowed");
                    rec.decided_by = Some("pc".into());
                    rec.decision = Some("allow".into());
                    self.ops.push(StoreOp::Approval(rec));
                    self.emit(
                        sid,
                        EventBody::ApprovalResolved {
                            n,
                            decision: ApprovalResolution::Pc,
                            by: Some("pc".into()),
                        },
                    );
                }
                self.refresh_turn(sid);
            }
        }
        if !rc {
            return None;
        }
        self.pull_transcript(sid, None);
        let image = self.hook_image_ref(sid);
        self.emit(
            sid,
            EventBody::ToolFinished {
                tool_use_id,
                ok: diff::tool_ok(&name, &response),
                excerpt: diff::tool_excerpt(&name, &response),
                image,
            },
        );
        None
    }

    fn on_permission_request(
        &mut self,
        sid: &str,
        input: &Value,
        diff: Option<String>,
        base: Option<crate::diff::Base>,
    ) -> HookReply {
        let aside = self.of_background_agent(sid, input);
        let Some(s) = self.sessions.get(sid) else {
            return HookReply::Done(None);
        };
        if !aside && (s.rec.turn == TurnState::Stopping || s.rec.stop_requested) {
            // A stop is underway (or waiting for the PC's answer to another request): nothing
            // new is approved, from devices or by waiting; a request that may be of an
            // earlier turn included, denying being the safe side.
            return HookReply::Done(Some(permission_output(&PermOutcome::Deny {
                message: STOP_REASON.into(),
            })));
        }
        // Of an earlier turn (or read while a newer one began): left to the PC.
        if self.is_stale_hook(sid, input) || self.stale_gen(sid, input) {
            return HookReply::Done(None);
        }
        if !self.rc_is_on(sid) {
            return HookReply::Done(None);
        }
        // A subagent's request runs in its own sandbox.
        let unsafe_ = match subagent_rollout(self.sessions[sid].rec.agent, input) {
            Some(rollout) => {
                let reading = self.hook_sandbox.clone();
                self.drop_unsafe_subagent(sid, Some(rollout), reading.as_ref())
            }
            None => self.drop_unsafe_codex(sid),
        };
        if unsafe_ {
            // Codex asks at the PC.
            return HookReply::Done(None);
        }
        self.hook_seen(sid);
        self.resync_running(sid, input);
        if aside && self.sessions[sid].rec.turn == TurnState::Idle {
            self.aside_turn(sid);
        }
        let agent = self.sessions[sid].rec.agent;
        let tool = s_str(input, "tool_name").unwrap_or("").to_owned();
        let tool_input = input.get("tool_input").cloned().unwrap_or(Value::Null);
        let agent_id = s_str(input, "agent_id").map(str::to_owned);
        let cwd = s_str(input, "cwd").map(str::to_owned);
        // Codex's patch is its own diff.
        let diff = diff.or_else(|| {
            (tool == "apply_patch")
                .then(|| s_str(&tool_input, "command").map(str::to_owned))
                .flatten()
        });
        // A file edit whose diff couldn't be computed (in time, or at all) can't show what
        // it changes.
        let diff = diff.or_else(|| {
            matches!(
                tool.as_str(),
                "Write" | "Edit" | "MultiEdit" | "NotebookEdit"
            )
            .then(|| {
                s_str(&tool_input, "file_path")
                    .or_else(|| s_str(&tool_input, "notebook_path"))
                    .map(crate::diff::unavailable)
            })
            .flatten()
        });
        let suggestions = input
            .get("permission_suggestions")
            .filter(|v| v.as_array().is_some_and(|a| !a.is_empty()))
            .cloned();
        let key = self.next_id();
        let summary = self.masked_summary(&tool, &tool_input);
        // What the approval event carries, as sent: masked, JSON-escaped, plus room for the
        // envelope and its other fields.
        let json_len = |t: &str| serde_json::to_string(t).map_or(t.len(), |j| j.len());
        let size = self.masked(&tool_input).to_string().len()
            + diff.as_deref().map_or(0, json_len)
            + if tool == "Bash" {
                s_str(&tool_input, "command").map_or(0, json_len)
            } else {
                0
            }
            + suggestions.as_ref().map_or(0, |v| v.to_string().len())
            + cwd.as_deref().map_or(0, json_len)
            + json_len(&summary)
            + 4096;
        let s = self.sessions.get_mut(sid).expect("rc on");
        let matches: Vec<&InflightTool> = s
            .inflight
            .iter()
            .filter(|t| {
                t.name == tool
                    && same_tool_input(agent, &tool_input, &t.input)
                    && t.agent_id == agent_id
            })
            .collect();
        // The daemon's own stream names the tool use; a hook's request doesn't.
        let tool_use_id = match s_str(input, "tool_use_id") {
            Some(id) => Some(id.to_owned()),
            None if matches.len() == 1 => matches[0].tool_use_id.clone(),
            None => None,
        };
        // Devices answer only what they can show in full, within one message.
        let omitted_input = omitted(input).iter().any(|p| p.starts_with("/tool_input"));
        // Requests waiting on devices are bounded too: past that, the PC asks.
        let crowded = s.approvals.iter().filter(|a| a.device_open).count() >= MAX_WAITING;
        let why = if crowded {
            AtPc::TooManyWaiting
        } else {
            AtPc::TooLarge
        };
        // A conversation the daemon runs has no terminal to answer it: it is denied.
        if (omitted_input || size > MAX_APPROVAL_INPUT || crowded) && self.is_owned(sid) {
            let summary = self.clip(&summary, 400);
            self.emit(
                sid,
                EventBody::notice(
                    NoticeLevel::Warn,
                    "approval.denied",
                    Text::approval_unshown(why, &summary),
                    None,
                ),
            );
            // A turn shown for this alone is over with it.
            self.refresh_turn(sid);
            return HookReply::Done(Some(permission_output(&PermOutcome::Deny {
                message: "denrei: this request can't be shown on a device".into(),
            })));
        }
        let s = self.sessions.get_mut(sid).expect("rc on");
        if omitted_input || size > MAX_APPROVAL_INPUT || crowded {
            // Kept, never shown: a stop requested meanwhile waits for the PC's answer.
            if let Some(rec) = s.make_room() {
                self.ops.push(StoreOp::Approval(rec));
            }
            s.approvals.push(Approval {
                key,
                n: None,
                turn_gen: s.rec.turn_gen,
                tool,
                input: Value::Null,
                suggestions: None,
                tool_use_id,
                summary: summary.clone(),
                diff: None,
                command: None,
                cwd: None,
                displayable: false,
                wait_until: 0,
                device_open: false,
                tx: None,
                digest: None,
                base: None,
                rollout: None,
                aside,
            });
            let summary = self.clip(&summary, 400);
            self.emit(
                sid,
                EventBody::notice(
                    NoticeLevel::Warn,
                    "approval.at_pc",
                    Text::approval_at_pc(why, &summary),
                    None,
                ),
            );
            return HookReply::Done(None);
        }
        let from_pc = s.rec.turn_origin != Some(Origin::Device);
        let wait = if from_pc {
            self.cfg.approval_wait
        } else {
            self.cfg.stop_wait
        };
        let deadline = Instant::now() + wait;
        let wait_until = now_ms() + wait.as_millis() as i64;
        let (tx, rx) = oneshot::channel();
        let command = (tool == "Bash")
            .then(|| s_str(&tool_input, "command").map(str::to_owned))
            .flatten();
        if let Some(rec) = s.make_room() {
            self.ops.push(StoreOp::Approval(rec));
        }
        // An allow is bound to the files as they were read, or fails if they weren't.
        let base = crate::diff::edits_files(&tool)
            .then(|| base.map_or(FileBase::Unknown, FileBase::Files));
        s.approvals.push(Approval {
            key,
            n: None,
            turn_gen: s.rec.turn_gen,
            summary,
            diff,
            command,
            cwd,
            tool,
            input: tool_input,
            suggestions,
            tool_use_id,
            displayable: true,
            wait_until,
            device_open: true,
            tx: Some(tx),
            digest: None,
            base,
            rollout: subagent_rollout(agent, input).map(str::to_owned),
            aside,
        });
        self.show_next_approval(sid);
        HookReply::PermWait(PermWait {
            sid: sid.to_owned(),
            key,
            rx,
            deadline,
            event: "PermissionRequest".into(),
        })
    }

    /// The device-side wait of an approval ended without a decision.
    /// A device's decision of approval `n` (its hook waiting with `key`) is on its way.
    /// Kept in the database too, with the decision, so a restart before the hook takes it
    /// reports it as no longer waiting.
    fn handing_over(&mut self, key: u64, n: i64, rec: ApprovalRec) {
        // Hooks are handed theirs within moments; few can be under way at once.
        if self.handed_over.len() >= 64
            && let Some((_, _, old)) = self.handed_over.pop_front()
        {
            self.ops.push(StoreOp::Handoff {
                session_id: old.session_id,
                seq: old.seq,
                open: false,
            });
        }
        self.ops.push(StoreOp::Handoff {
            session_id: rec.session_id.clone(),
            seq: rec.seq,
            open: true,
        });
        self.handed_over.push_back((key, n, rec));
    }

    /// The hook waiting with `key` took the device's decision.
    pub fn decision_delivered(&mut self, key: u64) {
        let Some(pos) = self.handed_over.iter().position(|(k, _, _)| *k == key) else {
            return;
        };
        let (_, _, rec) = self.handed_over.remove(pos).expect("found");
        self.ops.push(StoreOp::Handoff {
            session_id: rec.session_id,
            seq: rec.seq,
            open: false,
        });
        self.commit();
    }

    /// The hook waiting with `key` went away as the device's decision was handed to it:
    /// the agent asks at the PC, or has its answer from there. What was recorded and
    /// shown as the device's decision is corrected.
    pub fn decision_undelivered(&mut self, sid: &str, key: u64) {
        let Some(pos) = self.handed_over.iter().position(|(k, _, _)| *k == key) else {
            return;
        };
        let (_, n, rec) = self.handed_over.remove(pos).expect("found");
        self.ops.push(StoreOp::Handoff {
            session_id: rec.session_id.clone(),
            seq: rec.seq,
            open: false,
        });
        if rec.session_id != sid {
            self.commit();
            return;
        }
        tracing::info!(sid, n, "a device's decision didn't reach its hook");
        let rec = ApprovalRec {
            status: "expired",
            device_open: false,
            decided_by: None,
            decision: None,
            reason: None,
            ..rec
        };
        self.ops.push(StoreOp::Approval(rec));
        self.emit(
            sid,
            EventBody::ApprovalResolved {
                n,
                decision: ApprovalResolution::Expired,
                by: None,
            },
        );
        self.commit();
    }

    pub fn approval_wait_ended(&mut self, sid: &str, key: u64, reason: CloseReason) {
        if reason == CloseReason::HookLost {
            // A device's decision may have come just before.
            self.decision_undelivered(sid, key);
        }
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        if reason == CloseReason::HookLost
            && let Some(pos) = s.allowing.iter().position(|a| a.key == key)
        {
            // A device's allow never reached the hook.
            let a = s.allowing.remove(pos);
            self.hand_back_allow(sid, a);
            self.commit();
            return;
        }
        let Some(pos) = s.approvals.iter().position(|a| a.key == key) else {
            return;
        };
        if !s.approvals[pos].device_open {
            return;
        }
        let shown = s.approvals[pos].n.is_some();
        tracing::debug!(sid, key, ?reason, shown, "approval wait ended");
        if shown || reason == CloseReason::AtTheMac {
            // The open one goes to the terminal, and so does everything held behind it. So
            // does all of it when the user is at the Mac, whichever wait saw it first.
            self.hand_back_approvals(sid);
        } else {
            s.approvals.remove(pos);
        }
        self.commit();
    }

    fn on_stop(&mut self, sid: &str, input: &Value) -> HookReply {
        let Some(s) = self.sessions.get(sid) else {
            return HookReply::Done(None);
        };
        let was_stopping = s.rec.turn == TurnState::Stopping;
        let resync = !s.rec.synced;
        // A Stop of an earlier turn (or of one an interrupt ended) ends nothing, whether rc
        // is on or not.
        if self.is_stale_hook(sid, input) {
            return HookReply::Done(None);
        }
        if self.stop_from_before(sid) {
            tracing::debug!(sid, "ignored a Stop from before a newer turn");
            return HookReply::Done(None);
        }
        if !self.rc_is_on(sid) {
            // The turn ended: a pending or deferred stop is over, and so are its approvals.
            let deferred = s.rec.stop_requested;
            if was_stopping || deferred {
                self.close_approvals(sid, ApprovalResolution::Expired);
                if let Some(s) = self.sessions.get_mut(sid) {
                    s.rec.stop_requested = false;
                }
                self.set_turn(sid, TurnState::Idle, None);
            }
            return HookReply::Done(None);
        }
        let s = &self.sessions[sid];
        let named = (s.rec.agent == Agent::Codex)
            .then(|| prompt_id(input))
            .flatten();
        let same_turn = named.is_some() && named == s.rec.turn_prompt_id;
        // The turn this Stop ends ran unseen, a new generation its final reply belongs to:
        // after a gap, unless Codex names the same turn as before; or (Claude, whose Stop
        // names no turn) when no turn was running, since input at the PC during a wait
        // starts one without a prompt hook. (Codex turns named otherwise were handled as
        // the hook came in.)
        // After a restart, a Claude Stop (which names no turn) is the check turn's, and isn't
        // mirrored, only when its transcript's last prompt is the check's marked one. When
        // that can't be told, the turn is mirrored: a check reply shown beats a reply hidden.
        let last_prompt = self.hook_last_prompt.take();
        let check = s.rec.agent == Agent::Claude
            && s.rec.check_turn
            && last_prompt.is_some_and(|p| crate::launch::marker(&p).is_some());
        let unseen = if resync {
            !same_turn && !check
        } else {
            s.rec.agent == Agent::Claude && s.rec.turn == TurnState::Idle
        };
        if unseen {
            self.unseen_turn(sid, input);
        }
        self.hook_seen(sid);
        let final_text = s_str(input, "last_assistant_message").map(str::to_owned);
        self.pull_transcript(sid, final_text.as_deref());
        let s = self.sessions.get_mut(sid).expect("rc on");
        // A turn that ended without the instruction handed to it has no reply to it: the text
        // is the one before.
        if !s.on_turn
            && !self.hook_discarded
            && let Some(text) = final_text.filter(|t| !t.trim().is_empty())
        {
            s.last_final = Some(text.clone());
            self.emit(
                sid,
                EventBody::MessageAssistant {
                    is_final: true,
                    markdown: self.clip(&text, MAX_EVENT_TEXT),
                },
            );
        }
        let asked_aside = self.close_turns_approvals(sid);
        let background = self.running_background(input);
        let s = self.sessions.get_mut(sid).expect("rc on");
        s.idle_since = self.hook_arrival;
        s.inflight.clear();
        s.on_turn = false;
        s.rec.check_turn = false;
        s.rec.stop_requested = false;
        s.rec.synced = true;
        // What still runs after the turn: Claude Code's background tasks; a subagent that
        // isn't one of them has ended with the turn (Codex waits for its subagents in it).
        s.subagents.retain(|a| {
            background
                .iter()
                .any(|t| t.kind == "subagent" && t.id == a.id)
        });
        if s.background != background {
            s.background = background;
            self.dirty.insert(sid.to_owned());
        }
        let s = self.sessions.get_mut(sid).expect("rc on");
        if s.rec.agent == Agent::Codex {
            // The turn whose Stop hook waits, also when it is the first hook seen after a
            // gap: an interrupt of it ends the wait.
            s.rec.turn_prompt_id = prompt_id(input).or(s.rec.turn_prompt_id.take());
        }
        if was_stopping {
            self.emit(
                sid,
                EventBody::notice(NoticeLevel::Info, "turn.stopped", Text::stopped(), None),
            );
        }
        self.set_turn(sid, TurnState::Idle, None);

        if self.drop_unsafe_codex(sid) {
            return HookReply::Done(None);
        }

        // An owned process that goes now (a release asked for, or the conversation opened at
        // the Mac meanwhile) waits for nothing.
        let owned = self.is_owned(sid);
        let run = input.get("denrei_run").and_then(Value::as_u64);
        if owned && self.owned_turn_over(sid, run) {
            return HookReply::Done(None);
        }

        // Wait for the next instruction.
        self.release_waiter(sid);
        let id = self.next_id();
        let (tx, rx) = mpsc::unbounded_channel();
        let deadline = Instant::now()
            + if owned {
                owned::OWNED_WAIT
            } else {
                self.cfg.stop_wait
            };
        let s = self.sessions.get_mut(sid).expect("rc on");
        s.waiter = Some(Waiter {
            id,
            tx,
            deadline,
            delivering: None,
            turn: prompt_id(input),
        });
        if asked_aside {
            self.aside_turn(sid);
        }
        match self.take_for_delivery(sid) {
            Some(d) => HookReply::Deliver(d),
            // A background subagent still runs: the hook returns, so that Claude Code takes up
            // its result when it finishes (it can't while the hook waits). What a device sends
            // meanwhile is delivered at the next Stop. Background shells don't count: one may
            // run for good, like a server, and the hook would never wait again.
            // An owned process takes input any time: it waits on.
            None if !owned
                && self.sessions[sid]
                    .background
                    .iter()
                    .any(|t| t.kind == "subagent") =>
            {
                self.release_waiter(sid);
                HookReply::Done(None)
            }
            None => HookReply::StopWait(StopWait {
                sid: sid.to_owned(),
                waiter: id,
                rx,
                deadline,
            }),
        }
    }

    fn take_for_delivery(&mut self, sid: &str) -> Option<Delivery> {
        // An owned conversation being let go takes nothing more; one open at the Mac takes
        // what was queued once it is closed there.
        if self.owned_refusal("", sid).is_some() || self.owned_queued_for_mac(sid) {
            return None;
        }
        // What a background subagent asks for is answered first.
        if self.sessions.get(sid).is_some_and(|s| s.aside) {
            return None;
        }
        let queued = self.sessions.get(sid).is_some_and(|s| !s.queue.is_empty());
        if queued && self.drop_unsafe_codex(sid) {
            return None;
        }
        // Its images are kept no more (past their time, or their session's gone): it isn't
        // sent without them.
        let gone = self
            .sessions
            .get(sid)?
            .queue
            .front()
            .is_some_and(|p| !self.attachments_kept(&p.attachments));
        let owned = self.is_owned(sid);
        let s = self.sessions.get_mut(sid)?;
        if !s.rec.rc || !s.rec.synced {
            return None;
        }
        let w = s.waiter.as_mut()?;
        if w.delivering.is_some() || Instant::now() >= w.deadline {
            return None;
        }
        let p = s.queue.front()?;
        if gone {
            let p = s.queue.pop_front().expect("checked");
            s.bound.remove(&p.command_id);
            self.dirty.insert(sid.to_owned());
            self.ops.push(StoreOp::Prompt(PromptRec {
                state: PromptRowState::Discarded,
                ..p.clone()
            }));
            self.emit(
                sid,
                EventBody::prompt_state(
                    p.command_id,
                    PromptState::Rejected,
                    Some(Text::attachment_gone()),
                    None,
                ),
            );
            self.positions_changed(sid);
            return self.take_for_delivery(sid);
        }
        w.delivering = Some(p.command_id.clone());
        // In a conversation the daemon runs, every instruction is a device's: unmarked.
        let prefix = if owned { "" } else { PREFIX };
        let (waiter, command_id, mut text) =
            (w.id, p.command_id.clone(), format!("{prefix}{}", p.text));
        let compact =
            s.rec.agent == Agent::Codex && p.command.as_ref().is_some_and(|c| c.name == "compact");
        let ids = p.attachments.clone();
        text.push_str(&self.attachment_block(&ids));
        Some(Delivery {
            sid: sid.to_owned(),
            waiter,
            command_id,
            text,
            compact,
        })
    }

    /// A waiting `Stop` hook was woken.
    pub fn stop_poll(&mut self, sid: &str, waiter: u64) -> StopPoll {
        let current = self
            .sessions
            .get(sid)
            .and_then(|s| s.waiter.as_ref())
            .map(|w| w.id);
        if current != Some(waiter) {
            return StopPoll::Release;
        }
        let r = match self.take_for_delivery(sid) {
            Some(d) => StopPoll::Deliver(d),
            None => StopPoll::Wait,
        };
        self.commit();
        r
    }

    /// The `Stop` hook's wait ended: its time ran out, or the hook process went away (it
    /// doesn't wait, or was ended: by the user at the Mac, or with its session).
    pub fn stop_wait_ended(&mut self, sid: &str, waiter: u64) {
        if let Some(s) = self.sessions.get_mut(sid) {
            s.waiter.take_if(|w| w.id == waiter);
        }
    }

    /// The hook acknowledged an instruction. Returns the hook output, or `None` if the
    /// instruction was withdrawn in the meantime (stop, rc off).
    pub fn confirm_delivery(&mut self, d: &Delivery) -> Option<Value> {
        if self.stopped || self.store_failed {
            return None;
        }
        let out = self.confirm_delivery_inner(d);
        self.commit();
        if self.store_failed {
            // Not recorded as delivered: it stays queued on disk, so it must not run now and
            // again after a restart.
            return None;
        }
        out
    }

    fn confirm_delivery_inner(&mut self, d: &Delivery) -> Option<Value> {
        let sid = d.sid.as_str();
        // Checked again right before Codex continues: the offer may have waited.
        if self.drop_unsafe_codex(sid) {
            return None;
        }
        let owned = self.is_owned(sid);
        // Checked again at the claim: a conversation opened at the Mac since the offer (the
        // offer made the process count as busy, so the watcher kept it for a turn that
        // never came) takes nothing more. The instruction stays queued until the
        // conversation is closed there, and the driver, waiting again, lets the process go
        // (`owned_rewait`).
        let at_mac = owned && self.owned_queued_for_mac(sid);
        let s = self.sessions.get_mut(sid)?;
        let ours = s.waiter.as_ref().is_some_and(|w| {
            w.id == d.waiter && w.delivering.as_deref() == Some(d.command_id.as_str())
        });
        if at_mac
            || !ours
            || s.queue.front().map(|p| p.command_id.as_str()) != Some(d.command_id.as_str())
        {
            if s.waiter.as_ref().is_some_and(|w| w.id == d.waiter) {
                s.waiter = None;
            }
            return None;
        }
        let turn = s.waiter.take().and_then(|w| w.turn);
        let p = s.queue.pop_front().expect("checked");
        s.bound.remove(&p.command_id);
        s.rec.delivery_command_id = Some(p.command_id.clone());
        // The agent writes it to its transcript as a prompt, which a catch-up or the
        // reading of a conversation open at the Mac shouldn't take for the PC's (kept until
        // the turn's end has passed it, `pull_transcript`).
        if owned {
            s.rec
                .transcript_echoes
                .push(transcript::prompt_key(&d.text));
            let over = s.rec.transcript_echoes.len().saturating_sub(MAX_ECHOES);
            s.rec.transcript_echoes.drain(..over);
        }
        // Codex may still drop a Stop hook's continuation (another hook can end the turn), so
        // it is only sent until a later hook shows Codex went on with it (`settle_sent`).
        let state = if owned {
            // A process of the daemon's: delivered once it is written to its input
            // (`owned_written`), or once Codex has taken the turn, whatever it reports of it
            // before then.
            let _ = turn;
            PromptState::Sent
        } else if s.rec.agent == Agent::Codex {
            s.sent = Some((p.clone(), turn));
            PromptState::Sent
        } else {
            PromptState::Delivered
        };
        self.dirty.insert(sid.to_owned());
        self.ops.push(StoreOp::Prompt(PromptRec {
            state: PromptRowState::Delivered,
            ..p.clone()
        }));
        self.emit(
            sid,
            EventBody::prompt_state(p.command_id.clone(), state, None, None),
        );
        if owned && let Some(l) = self.owned_launch_mut(sid) {
            l.unacked.insert(p.command_id.clone(), l.run);
        }
        if !d.compact {
            self.title_from_prompt(sid, &p.text);
        }
        let mut attachments = self.show_attachments(&p.attachments);
        // The event must fit in a message: a long instruction keeps its images' ids but not
        // their previews, and one too long even alone is shown shortened (masked first, so
        // a cut never hides the start of a secret). The agent gets all of it.
        let size = |t: &str| serde_json::to_string(t).map_or(usize::MAX, |j| j.len());
        let masked = self.redactor.text(&p.text);
        let shortened = size(&masked) > MESSAGE_WITH_PREVIEWS;
        let text = if shortened {
            let mut keep = masked.chars().count();
            let mut short = masked.clone();
            // Sized as it is sent: masked once more.
            while keep > 0 && size(&self.redactor.text(&short)) > MESSAGE_WITH_PREVIEWS {
                keep /= 2;
                short = truncate_chars(&masked, keep);
            }
            short
        } else {
            p.text.clone()
        };
        let previews: usize = attachments
            .iter()
            .filter_map(|a| a.thumb.as_ref().map(String::len))
            .sum();
        if shortened || size(&masked).saturating_add(previews) > MESSAGE_WITH_PREVIEWS {
            for a in &mut attachments {
                a.thumb = None;
            }
        }
        self.emit(
            sid,
            EventBody::MessageUser {
                origin: Origin::Device,
                device: Some(p.device_id.clone()),
                command_id: Some(p.command_id.clone()),
                text,
                attachments,
                command: p.command.clone(),
            },
        );
        self.set_turn(sid, TurnState::Running, Some(Origin::Device));
        // A background subagent asked for something since it was offered.
        self.carry_aside(sid);
        self.positions_changed(sid);
        block(d.text.clone())
    }

    /// Codex: whether an instruction sent through the `Stop` hook was taken up, from the next
    /// hooks of the session. A tool hook or a `PermissionRequest` of the turn whose `Stop`
    /// hook took it, or that turn's next `Stop` with `stop_hook_active`, shows Codex
    /// continued with it: delivered. Input that starts another turn, that turn's `Stop`
    /// without `stop_hook_active`, or the end of the session shows it didn't: discarded.
    /// Hooks of other turns (a late one from an earlier turn) and more input for the same
    /// turn settle nothing, and an `Interrupt` leaves it unknown (`on_interrupt`).
    fn settle_sent(&mut self, sid: &str, event: &str, input: &Value) {
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        let Some((_, turn)) = &s.sent else {
            return;
        };
        let pid = prompt_id(input);
        let same_turn = turn.is_none() || pid.is_none() || pid == *turn;
        let continued = input.get("stop_hook_active").and_then(Value::as_bool) == Some(true);
        let delivered = match event {
            "SessionEnd" => false,
            "UserPromptSubmit" if !same_turn => false,
            _ if !same_turn => return,
            "PreToolUse" | "PostToolUse" | "PermissionRequest" => true,
            "Stop" => continued,
            _ => return,
        };
        let (p, _) = s.sent.take().expect("checked");
        s.rec.delivery_command_id = None;
        self.dirty.insert(sid.to_owned());
        if delivered {
            self.emit(
                sid,
                EventBody::prompt_state(p.command_id, PromptState::Delivered, None, None),
            );
        } else {
            self.hook_discarded = event == "Stop";
            self.ops.push(StoreOp::Prompt(PromptRec {
                state: PromptRowState::Discarded,
                ..p.clone()
            }));
            self.emit(
                sid,
                EventBody::prompt_state(
                    p.command_id,
                    PromptState::Discarded,
                    Some(Text::not_continued()),
                    None,
                ),
            );
        }
    }

    /// The hook acknowledged, but its result couldn't be written: delivery is unknown.
    pub fn delivery_unknown(&mut self, d: &Delivery) {
        if self
            .sessions
            .get(&d.sid)
            .and_then(|s| s.rec.delivery_command_id.as_deref())
            == Some(d.command_id.as_str())
        {
            self.report_unknown_delivery(&d.sid);
            self.commit();
        }
    }

    /// The hook went away before acknowledging: the instruction stays queued.
    pub fn delivery_failed(&mut self, d: &Delivery) {
        if let Some(s) = self.sessions.get_mut(&d.sid)
            && s.waiter.as_ref().is_some_and(|w| w.id == d.waiter)
        {
            s.waiter = None;
        }
    }

    /// Discards the instructions `owner` sent that are still queued, in every session: its
    /// device was revoked (docs/spec/06-security.md#revocation). One being handed to a
    /// `Stop` hook isn't delivered: the hook's take of it no longer matches, and the hook
    /// ends with nothing (as when a stop discards the queue).
    pub(super) fn discard_queued_from(&mut self, owner: &str, reason: Text) {
        let ids: Vec<String> = self.sessions.keys().cloned().collect();
        for sid in ids {
            let s = self.sessions.get_mut(&sid).expect("listed");
            if !s.queue.iter().any(|p| p.owner == owner) {
                continue;
            }
            let (dropped, kept): (Vec<PromptRec>, Vec<PromptRec>) =
                s.queue.drain(..).partition(|p| p.owner == owner);
            s.queue = kept.into();
            for p in &dropped {
                s.bound.remove(&p.command_id);
            }
            if let Some(w) = s.waiter.as_mut()
                && dropped
                    .iter()
                    .any(|p| w.delivering.as_deref() == Some(p.command_id.as_str()))
            {
                w.delivering = None;
            }
            self.dirty.insert(sid.clone());
            for p in dropped {
                self.ops.push(StoreOp::Prompt(PromptRec {
                    state: PromptRowState::Discarded,
                    ..p.clone()
                }));
                self.emit(
                    &sid,
                    EventBody::prompt_state(
                        p.command_id,
                        PromptState::Discarded,
                        Some(reason.clone()),
                        None,
                    ),
                );
            }
            self.positions_changed(&sid);
        }
    }

    fn positions_changed(&mut self, sid: &str) {
        let Some(s) = self.sessions.get(sid) else {
            return;
        };
        let updates: Vec<(String, usize)> = s
            .queue
            .iter()
            .enumerate()
            .map(|(i, p)| (p.command_id.clone(), i + 1))
            .collect();
        for (command_id, position) in updates {
            self.emit(
                sid,
                EventBody::prompt_state(command_id, PromptState::Queued, None, Some(position)),
            );
        }
    }

    /// Codex runs the `Interrupt` hook after the turn is detached, so a newer turn may
    /// already be running: an interrupt applies only to its own turn.
    fn is_stale_interrupt(&self, sid: &str, input: &Value) -> bool {
        let Some(s) = self.sessions.get(sid) else {
            return false;
        };
        // An interrupt naming a newer turn (Codex turn ids tell) is that turn's.
        let stale = matches!(
            (prompt_id(input), s.rec.turn_prompt_id.as_ref()),
            (Some(pid), Some(cur)) if pid != *cur && turn_newer(cur, &pid) != Some(true)
        );
        if stale {
            tracing::debug!(sid, "ignored an interrupt of an earlier turn");
        }
        stale
    }

    fn on_interrupt(&mut self, sid: &str, input: &Value) {
        let Some(s) = self.sessions.get(sid) else {
            return;
        };
        if self.is_stale_interrupt(sid, input) {
            return;
        }
        let was_stopping = s.rec.turn == TurnState::Stopping;
        let ended = prompt_id(input).or_else(|| s.rec.turn_prompt_id.clone());
        if let Some(s) = self.sessions.get_mut(sid) {
            s.interrupted = ended;
        }
        if !self.rc_is_on(sid) {
            // An instruction handed to the turn and not yet taken up may never have been.
            self.report_unknown_delivery(sid);
            // The turn ended: a pending or deferred stop is over, and so are its approvals.
            let deferred = self.sessions[sid].rec.stop_requested;
            if was_stopping || deferred {
                self.close_approvals(sid, ApprovalResolution::Pc);
                if let Some(s) = self.sessions.get_mut(sid) {
                    s.rec.stop_requested = false;
                }
                self.set_turn(sid, TurnState::Idle, None);
            }
            return;
        }
        self.release_waiter(sid);
        self.report_unknown_delivery(sid);
        self.close_approvals(sid, ApprovalResolution::Expired);
        if let Some(s) = self.sessions.get_mut(sid) {
            s.inflight.clear();
            s.rec.stop_requested = false;
        }
        if was_stopping {
            self.emit(
                sid,
                EventBody::notice(NoticeLevel::Info, "turn.stopped", Text::stopped(), None),
            );
        }
        self.set_turn(sid, TurnState::Idle, None);
    }

    fn on_notification(&mut self, sid: &str, input: &Value) {
        if !self.rc_is_on(sid) {
            return;
        }
        let kind = s_str(input, "notification_type").unwrap_or("");
        let s = &self.sessions[sid];
        if kind == "permission_prompt" && s.open_approval().is_some() {
            return;
        }
        // Waiting for input only between turns: one handled after a newer turn started (its
        // hook waited on the transcript meanwhile) is about an earlier turn. While a background
        // subagent runs, the agent goes on by itself when it finishes.
        if kind == "idle_prompt"
            && (s.waiter.is_some()
                || s.rec.turn != TurnState::Idle
                || self.hook_turn_gen.is_some_and(|g| g != s.rec.turn_gen)
                || s.background.iter().any(|t| t.kind == "subagent"))
        {
            return;
        }
        let Some(message) = s_str(input, "message").filter(|m| !m.is_empty()) else {
            return;
        };
        let text = self.clip(message, 2000);
        self.emit(
            sid,
            EventBody::notice(
                NoticeLevel::Info,
                &format!(
                    "agent.{}",
                    if kind.is_empty() {
                        "notification"
                    } else {
                        kind
                    }
                ),
                Text::plain(text),
                None,
            ),
        );
    }

    /// `SubagentStart` and `SubagentStop`: the session's list of running subagents, while rc
    /// is on.
    fn on_subagent(&mut self, sid: &str, event: &str, input: &Value) {
        if !self.rc_is_on(sid) {
            return;
        }
        let Some(id) = s_str(input, "agent_id").filter(|id| !id.is_empty()) else {
            return;
        };
        let agent_type = s_str(input, "agent_type")
            .filter(|t| !t.is_empty())
            .map(|t| self.clip(t, MAX_RUNNING_TEXT));
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        let before = s.subagents.len();
        if event == "SubagentStart" {
            if s.subagents.iter().any(|a| a.id == id) || s.subagents.len() >= MAX_RUNNING {
                return;
            }
            s.subagents.push(denrei_proto::Subagent {
                id: id.to_owned(),
                agent_type,
            });
        } else {
            s.subagents.retain(|a| a.id != id);
            // A background subagent that ended is no longer one of the session's tasks.
            let tasks = s.background.len();
            s.background.retain(|t| t.id != id);
            if s.background.len() != tasks {
                self.dirty.insert(sid.to_owned());
            }
        }
        if s.subagents.len() != before {
            self.dirty.insert(sid.to_owned());
        }
    }

    /// A `<task-notification>` prompt: a background task finished, and Claude Code goes on
    /// with it in a turn of its own. That turn belongs to whoever started the one that left the
    /// task running, so its approvals wait as long.
    fn on_task_notification(&mut self, sid: &str, pid: Option<String>, prompt: &str) {
        let field = |name: &str| {
            let open = format!("<{name}>");
            let start = prompt.find(&open)? + open.len();
            let end = prompt[start..].find(&format!("</{name}>"))? + start;
            Some(prompt[start..end].trim().to_owned())
        };
        let summary = field("summary").filter(|t| !t.is_empty());
        let task = field("task-id");
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        if let Some(task) = &task {
            let before = s.background.len();
            s.background.retain(|t| &t.id != task);
            if s.background.len() != before {
                self.dirty.insert(sid.to_owned());
            }
        }
        let s = self.sessions.get_mut(sid).expect("checked");
        if s.rec.turn == TurnState::Idle && s.waiter.is_none() {
            self.background_turn(sid, pid);
        } else if s.rec.turn != TurnState::Idle && pid.is_some() && pid != s.rec.turn_prompt_id {
            // The running (or stopping) turn goes on with it, and its next hooks name its
            // prompt; those that came in before still name the one before.
            if let Some(old) = s.rec.turn_prompt_id.take() {
                let gen_ = s.rec.turn_gen;
                match &mut s.prompts_before {
                    Some((g, list)) if *g == gen_ => {
                        list.push(old);
                        if list.len() > MAX_RUNNING {
                            list.remove(0);
                        }
                    }
                    other => *other = Some((gen_, vec![old])),
                }
            }
            s.rec.turn_prompt_id = pid;
            self.dirty.insert(sid.to_owned());
        }
        if let Some(summary) = summary {
            let text = self.clip(&summary, MAX_RUNNING_TEXT);
            self.emit(
                sid,
                EventBody::notice(
                    NoticeLevel::Info,
                    "background.done",
                    Text::background_done(&text),
                    None,
                ),
            );
        }
    }

    /// Claude Code: a turn the agent starts by itself between turns, for its background work
    /// (a task's result, or a background subagent's tool call). It belongs to whoever started
    /// the latest turn, so its approvals wait as long. As with a turn started at the PC,
    /// replies to what came before no longer answer it.
    fn background_turn(&mut self, sid: &str, pid: Option<String>) {
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        let origin = s.rec.turn_origin.unwrap_or(Origin::Pc);
        s.background_from = Some(s.rec.turn_gen);
        s.prompts_before = s
            .rec
            .turn_prompt_id
            .clone()
            .map(|p| (s.rec.turn_gen + 1, vec![p]));
        s.inflight.clear();
        s.on_turn = false;
        s.rec.check_turn = false;
        s.rec.stop_requested = false;
        s.rec.synced = true;
        s.rec.turn_prompt_id = pid;
        self.set_turn(sid, TurnState::Running, Some(origin));
        // The hook being handled belongs to the turn it just started.
        if let Some(s) = self.sessions.get(sid) {
            self.hook_turn_gen = Some(s.rec.turn_gen);
        }
        // `set_turn` does this for a PC turn.
        if origin != Origin::Pc
            && let Some(s) = self.sessions.get_mut(sid)
        {
            s.pc_turn_seq = s.rec.last_seq;
            self.drop_bound_replies(sid);
        }
    }

    /// Claude Code's `background_tasks` in a `Stop`: the ones still running, which wake the
    /// session by themselves when they finish.
    fn running_background(&self, input: &Value) -> Vec<denrei_proto::BackgroundTask> {
        let Some(tasks) = input.get("background_tasks").and_then(Value::as_array) else {
            return Vec::new();
        };
        let mut tasks: Vec<denrei_proto::BackgroundTask> = tasks
            .iter()
            .filter(|t| s_str(t, "status") == Some("running"))
            .filter_map(|t| {
                Some(denrei_proto::BackgroundTask {
                    id: s_str(t, "id").filter(|id| !id.is_empty())?.to_owned(),
                    kind: self.clip(s_str(t, "type").unwrap_or("task"), MAX_RUNNING_TEXT),
                    description: self.clip(s_str(t, "description").unwrap_or(""), MAX_RUNNING_TEXT),
                    agent_type: s_str(t, "agent_type")
                        .filter(|a| !a.is_empty())
                        .map(|a| self.clip(a, MAX_RUNNING_TEXT)),
                })
            })
            // Subagents first, so that the cap never hides one (`on_stop` looks for them).
            .collect::<Vec<_>>();
        tasks.sort_by_key(|t| t.kind != "subagent");
        tasks.truncate(MAX_RUNNING);
        tasks
    }

    fn on_session_end(&mut self, sid: &str) {
        let Some(s) = self.sessions.get(sid) else {
            return;
        };
        if s.rec.status == SessionStatus::Closed {
            // Closed before (idle and off for too long): its process ends only now.
            self.launch_session_ended(sid);
            return;
        }
        let was_on = s.rec.rc;
        self.launch_session_ended(sid);
        self.report_unknown_delivery(sid);
        self.release_waiter(sid);
        self.discard_queue(sid, Text::session_ended());
        self.close_approvals(sid, ApprovalResolution::Expired);
        let s = self.sessions.get_mut(sid).expect("checked");
        s.inflight.clear();
        s.background.clear();
        s.subagents.clear();
        s.rec.rc = false;
        s.rec.stop_requested = false;
        s.rec.status = SessionStatus::Closed;
        s.rec.closed_at = Some(now_ms());
        self.dirty.insert(sid.to_owned());
        if was_on {
            self.emit(
                sid,
                EventBody::disconnected(Origin::Pc, Text::session_ended()),
            );
        }
        self.set_turn(sid, TurnState::Idle, None);
    }

    /// `session.close`: a session that is rc off, with no launch of it still running and
    /// no stop of denrei's under way (of its turn, or of its launch's process), is closed as its `SessionEnd` would close it: a turn
    /// it still shows counts as ended, and its approvals expire. Nothing is stopped: the
    /// agent's conversation stays, and an rc on in it opens it again.
    fn close_from_device(&mut self, sid: &str, id: &str, sent_at: i64) -> CommandResult {
        let Some(s) = self.sessions.get(sid) else {
            return CommandResult::err(id, "no_session", Text::unknown_session());
        };
        if s.rec.status == SessionStatus::Closed {
            return CommandResult::ok(id, Some(Text::already_closed()));
        }
        if s.rec.rc {
            return CommandResult::err(id, "rc_on", Text::close_rc_on());
        }
        // A close sent before the session was last opened (rc on, a resume) was for the
        // conversation as it was then; a retry of it must not take this one off the list.
        if self.on_daemon_clock(sent_at) < s.rec.rc_epoch_at {
            return CommandResult::err(id, "old_epoch", Text::reconnected_since_sent());
        }
        if self.launch_running(sid) {
            return CommandResult::err(id, "launch_active", Text::close_launch_active());
        }
        // A stop of the turn, or of the launch's process (End's), still under way.
        if s.rec.turn == TurnState::Stopping
            || s.rec.stop_requested
            || self.launch_stop_pending(sid)
        {
            return CommandResult::err(id, "busy", Text::close_busy());
        }
        tracing::info!(sid, "closed from a device");
        self.on_session_end(sid);
        CommandResult::ok(id, Some(Text::closed()))
    }

    // ---------------------------------------------------------------- device commands

    /// A command from a client that isn't a paired device (the local development client).
    pub fn command(&mut self, device: &str, cmd: &Command) -> CommandResult {
        self.run_command(device, None, cmd, None)
    }

    /// A command from a paired device's channel. `name` is shown in events.
    pub fn device_command(&mut self, name: &str, device_id: &str, cmd: &Command) -> CommandResult {
        self.run_command(name, Some(device_id), cmd, None)
    }

    /// A command from a sealed message (docs/spec/05-protocol.md#sealed-one-shot-messages):
    /// the same de-duplication and path as a channel command, for the commands a sealed
    /// message may carry, bound to what the user saw. `now_ms` is the receive time.
    pub fn sealed_command(
        &mut self,
        device: &crate::store::DeviceRec,
        cmd: &Command,
        now_ms: i64,
    ) -> CommandResult {
        let refusal = sealed_refusal(cmd, now_ms);
        let result = self.run_command(&device.name, Some(&device.id), cmd, refusal);
        self.keep_sealed_result(&device.id, &result);
        result
    }

    /// The device's next channel gets the result (see `sealed_results`).
    fn keep_sealed_result(&mut self, device_id: &str, result: &CommandResult) {
        if self.stopped || self.store_failed || result.command_id.is_empty() {
            return;
        }
        let json = serde_json::to_string(result).unwrap_or_default();
        if let Err(e) = self
            .store
            .put_sealed_result(device_id, &result.command_id, &json)
        {
            tracing::warn!(error = %e, "cannot keep a command result");
        }
    }

    /// Results of the device's sealed commands that no channel has carried yet.
    pub fn sealed_results(&self, device_id: &str) -> Vec<CommandResult> {
        self.store
            .sealed_results(device_id)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(_, json)| serde_json::from_str(&json).ok())
            .collect()
    }

    /// A channel carried the result.
    pub fn sealed_result_sent(&mut self, device_id: &str, command_id: &str) {
        if self.stopped {
            return;
        }
        if let Err(e) = self.store.drop_sealed_result(device_id, command_id) {
            tracing::warn!(error = %e, "cannot forget a command result");
        }
    }

    /// Stores and returns `result` for a sealed command that couldn't be read as one the
    /// daemon knows (an op it doesn't implement yet), unless `command_id` already has one.
    pub fn refuse_command(
        &mut self,
        device: &crate::store::DeviceRec,
        command_id: &str,
        result: CommandResult,
    ) -> CommandResult {
        if self.store_failed || self.stopped {
            return result;
        }
        match self.store.command_result(command_id) {
            Ok(Some((_, owner))) if owner.as_deref() != Some(device.id.as_str()) => {
                let r = in_use(command_id);
                self.keep_sealed_result(&device.id, &r);
                return r;
            }
            Ok(Some((stored, _))) => {
                if let Ok(r) = serde_json::from_str::<CommandResult>(&stored) {
                    // Asked again: the device's next channel gets it again.
                    self.keep_sealed_result(&device.id, &r);
                    return r;
                }
            }
            _ => {}
        }
        self.ops.push(StoreOp::CommandSeen {
            command_id: command_id.to_owned(),
            device_id: device.name.clone(),
            owner: device.id.clone(),
            result_json: serde_json::to_string(&result).unwrap_or_default(),
        });
        self.commit();
        self.keep_sealed_result(&device.id, &result);
        result
    }

    fn run_command(
        &mut self,
        device: &str,
        device_id: Option<&str>,
        cmd: &Command,
        refusal: Option<CommandResult>,
    ) -> CommandResult {
        let result = self.run_command_checked(device, device_id, cmd, refusal);
        // Only ever for the command it was made for.
        self.base_checked = None;
        result
    }

    /// The files an allow in `cmd` is bound to, if it is one: read them (`BaseCheck::run`)
    /// outside the lock, then hand the check to `set_base_check` right before the command.
    pub fn base_to_check(&self, cmd: &Command) -> Option<BaseCheck> {
        let CommandOp::ApprovalDecide {
            s: sid,
            n,
            decision,
            ..
        } = &cmd.op
        else {
            return None;
        };
        if *decision == Decision::Deny {
            return None;
        }
        let a = self
            .sessions
            .get(sid)?
            .approvals
            .iter()
            .find(|a| a.n == Some(*n) && a.device_open)?;
        Some(BaseCheck {
            sid: sid.clone(),
            n: *n,
            base: a.base.clone()?,
            holds: false,
        })
    }

    /// The check `base_to_check` asked for, made; for the next command only.
    pub fn set_base_check(&mut self, check: Option<BaseCheck>) {
        self.base_checked = check;
    }

    fn run_command_checked(
        &mut self,
        device: &str,
        device_id: Option<&str>,
        cmd: &Command,
        refusal: Option<CommandResult>,
    ) -> CommandResult {
        let storage_error = |cmd: &Command| {
            let mut r = CommandResult::err(&cmd.command_id, "storage", Text::db_unwritable());
            r.id = cmd.id.clone();
            r
        };
        if self.store_failed {
            return storage_error(cmd);
        }
        let owner = Self::owner_of(device, device_id);
        match self.store.command_result(&cmd.command_id) {
            // Another sender's: neither its result nor run again.
            Ok(Some((_, seen_by))) if seen_by.as_deref() != Some(owner.as_str()) => {
                let mut r = in_use(&cmd.command_id);
                r.id = cmd.id.clone();
                return r;
            }
            Ok(Some((stored, _))) => {
                if let Ok(mut r) = serde_json::from_str::<CommandResult>(&stored) {
                    r.id = cmd.id.clone();
                    return r;
                }
            }
            Ok(None) => {}
            Err(e) => {
                tracing::error!(error = %e, "store read failed");
                return storage_error(cmd);
            }
        }
        if self.stopped {
            return storage_error(cmd);
        }
        let mut result = match refusal {
            Some(r) => r,
            None => self.command_inner(device, device_id, cmd),
        };
        result.command_id = cmd.command_id.clone();
        self.ops.push(StoreOp::CommandSeen {
            command_id: cmd.command_id.clone(),
            device_id: device.to_owned(),
            owner,
            result_json: serde_json::to_string(&result).unwrap_or_default(),
        });
        self.commit();
        if self.store_failed {
            // The effect happened in memory but wasn't recorded: report failure, not success.
            tracing::error!(command_id = %cmd.command_id, "command result not persisted");
            return storage_error(cmd);
        }
        result.id = cmd.id.clone();
        result
    }

    /// The result stored for a command, if it ran.
    pub fn stored_result(&self, command_id: &str) -> Option<CommandResult> {
        let (text, _) = self.store.command_result(command_id).ok()??;
        serde_json::from_str(&text).ok()
    }

    /// Writes what is pending and stops writing, before the startup lock is released.
    pub fn shutdown(&mut self) {
        self.commit();
        self.stopped = true;
    }

    pub fn store_failed(&self) -> bool {
        self.store_failed
    }

    /// Sets when the next commands' channel received them (ms since the Unix epoch, before
    /// anything was read for them) and the channel's clock offset (the daemon's clock minus
    /// the device's, from its `hello`). `None`: received now, on the daemon's clock.
    pub fn set_command_clock(&mut self, clock: Option<(i64, i64)>) {
        self.command_clock = clock;
    }

    /// A device's `sent_at`, corrected to the daemon's clock.
    fn on_daemon_clock(&self, sent_at: i64) -> i64 {
        sent_at.saturating_add(self.command_clock.map_or(0, |(_, offset)| offset))
    }

    /// Whether a command sent at `sent_at` (the device's clock) was received more than
    /// `staleThreshold` after it was sent.
    pub(super) fn sent_too_long_ago(&self, sent_at: i64) -> bool {
        let received = self.received_at();
        received.saturating_sub(self.on_daemon_clock(sent_at))
            > self.cfg.stale_threshold.as_millis() as i64
    }

    /// Common acceptance rules for commands that act on a running session.
    #[allow(clippy::result_large_err)]
    fn check_live(&self, sid: &str, sent_at: i64) -> Result<(), CommandResult> {
        let err = |code: &str, msg: Text| Err(CommandResult::err("", code, msg));
        let Some(s) = self.sessions.get(sid) else {
            return err("no_session", Text::unknown_session());
        };
        if s.rec.status != SessionStatus::Active || !s.rec.rc {
            return err("rc_off", Text::session_rc_off());
        }
        if !s.rec.synced {
            return err("unsynced", Text::unsynced());
        }
        if self.sent_too_long_ago(sent_at) {
            return err("stale", Text::stale());
        }
        if self.on_daemon_clock(sent_at) < s.rec.rc_epoch_at {
            return err("old_epoch", Text::reconnected_since_sent());
        }
        Ok(())
    }

    /// What an instruction for session `sid` must meet besides `check_live`: a reply is
    /// bound to the rc epoch and the event it answers, and an instruction sent before a
    /// stop from the same sender, and overtaken by it, isn't taken. Checked before a wake
    /// too, so only an instruction that would be taken asks for one.
    #[allow(clippy::result_large_err)]
    fn prompt_admissible(
        &self,
        device: &str,
        device_id: Option<&str>,
        cmd: &Command,
        sid: &str,
        epoch: Option<i64>,
        after_seq: Option<i64>,
    ) -> Result<(), CommandResult> {
        let id = &cmd.command_id;
        let s = self
            .sessions
            .get(sid)
            .ok_or_else(|| CommandResult::err(id, "no_session", Text::unknown_session()))?;
        match (epoch, after_seq) {
            (None, None) => {}
            (Some(e), Some(_)) if e != s.rec.rc_epoch => {
                return Err(CommandResult::err(
                    id,
                    "old_epoch",
                    Text::reconnected_since_answered(),
                ));
            }
            (Some(_), Some(seq)) if seq > s.rec.last_seq || seq < 1 => {
                return Err(CommandResult::err(
                    id,
                    "bad_request",
                    Text::plain("after_seq names no event of this session"),
                ));
            }
            (Some(_), Some(seq)) if s.pc_turn_seq > seq => {
                return Err(CommandResult::err(id, "newer_turn", Text::newer_turn()));
            }
            (Some(_), Some(_)) => {}
            _ => {
                return Err(CommandResult::err(
                    id,
                    "bad_request",
                    Text::plain("epoch and after_seq go together"),
                ));
            }
        }
        // Sent before a stop from the same sender, and overtaken by it.
        let owner = Self::owner_of(device, device_id);
        let (window, received) = (self.stop_window(), self.received_at());
        if s.stops.get(&owner).is_some_and(|v| {
            v.iter()
                .any(|(at, taken)| cmd.sent_at < *at && received - taken <= window)
        }) {
            return Err(CommandResult::err(
                id,
                "stopped",
                Text::stopped_since_sent(),
            ));
        }
        Ok(())
    }

    fn command_inner(
        &mut self,
        device: &str,
        device_id: Option<&str>,
        cmd: &Command,
    ) -> CommandResult {
        let id = &cmd.command_id;
        match &cmd.op {
            CommandOp::LaunchCandidates { .. }
            | CommandOp::LaunchStart { .. }
            | CommandOp::LaunchHistory { .. }
            | CommandOp::LaunchSettings { .. }
            | CommandOp::SessionEnd { .. } => self.launch_command(device, device_id, cmd),
            CommandOp::AttachBegin {
                mime,
                bytes,
                sha256,
            } => {
                let owner = Self::owner_of(device, device_id);
                self.attach_begin(&owner, id, mime, *bytes, sha256)
            }
            CommandOp::SessionCommand { s: sid, name, args } => {
                self.session_command(device, device_id, cmd, sid, name, args.as_deref())
            }
            CommandOp::SideAsk { .. }
            | CommandOp::SideCancel { .. }
            | CommandOp::SideClear { .. } => self.side_command(cmd),
            CommandOp::ScheduleCancel { s: sid, task } => {
                self.schedule_cancel(device, device_id, cmd, sid, task)
            }
            // Run with work off the lock (`control.rs`).
            CommandOp::LaunchModels { .. }
            | CommandOp::CommandsList { .. }
            | CommandOp::SessionUnarchive { .. }
            | CommandOp::TasksList { .. }
            | CommandOp::TaskOutput { .. }
            | CommandOp::TaskStop { .. }
            | CommandOp::AttachChunk { .. }
            | CommandOp::AttachEnd { .. }
            | CommandOp::AttachDiscard { .. }
            | CommandOp::AttachGet { .. }
            | CommandOp::VocabGet { .. } => CommandResult::err(
                id,
                "not_allowed",
                Text::plain("this command is for channels only"),
            ),
            CommandOp::PromptSend {
                s: sid,
                text,
                attachments,
                epoch,
                after_seq,
                command,
            } => {
                // A slash command: what is delivered is written here from it, unless the
                // instruction is refused anyway (below).
                let live = self.check_live(sid, cmd.sent_at);
                let checked = match &live {
                    Ok(()) => true,
                    Err(r) => r.code.as_deref() == Some("unsynced"),
                };
                let built = match command {
                    Some(c) if checked => match self.agent_command_text(sid, c) {
                        Ok(t) => Some(t),
                        Err(r) => {
                            self.reject_prompt(sid, id, &r);
                            return r;
                        }
                    },
                    _ => None,
                };
                let text = built.as_ref().unwrap_or(text);
                if let Err(r) = self.check_live(sid, cmd.sent_at) {
                    self.reject_prompt(sid, id, &r);
                    return r;
                }
                if let Err(r) =
                    self.prompt_admissible(device, device_id, cmd, sid, *epoch, *after_seq)
                {
                    self.reject_prompt(sid, id, &r);
                    return r;
                }
                // A conversation the daemon runs, being let go of, or whose process is left
                // from before a restart.
                if let Some(r) = self.owned_refusal(id, sid) {
                    self.reject_prompt(sid, id, &r);
                    return r;
                }
                let owner = Self::owner_of(device, device_id);
                if text.trim().is_empty() && attachments.is_empty() {
                    return CommandResult::err(id, "empty", Text::empty_instruction());
                }
                if let Err(r) = self.check_attachments(id, &owner, attachments, Some(sid)) {
                    self.reject_prompt(sid, id, &r);
                    return r;
                }
                let s = self.sessions.get_mut(sid).expect("checked");
                if s.queue.len() >= self.cfg.queue_limit {
                    let waiting = s.queue.len();
                    let r = CommandResult::err(id, "queue_full", Text::queue_full(waiting));
                    self.reject_prompt(sid, id, &r);
                    return r;
                }
                let p = PromptRec {
                    command_id: id.clone(),
                    session_id: sid.clone(),
                    device_id: device.to_owned(),
                    text: text.clone(),
                    attachments: attachments.clone(),
                    sent_at: cmd.sent_at,
                    received_at: now_ms(),
                    state: PromptRowState::Queued,
                    owner: owner.clone(),
                    command: built.as_ref().and(command.clone()),
                };
                s.queue.push_back(p.clone());
                if after_seq.is_some() {
                    s.bound.insert(id.clone());
                }
                let position = s.queue.len();
                let waiting = !s.aside && s.waiter.as_ref().is_some_and(|w| w.delivering.is_none());
                let busy = s.turn_active() || s.rec.turn == TurnState::Stopping;
                if let Some(w) = &s.waiter {
                    let _ = w.tx.send(WaitSignal::Wake);
                }
                self.bind_attachments(attachments, Some(sid), None);
                self.dirty.insert(sid.clone());
                self.ops.push(StoreOp::Prompt(p));
                // Open at the Mac: it waits until the conversation is closed there.
                let at_mac = self
                    .owned_queued_for_mac(sid)
                    .then(|| self.queued_for_mac_text(sid));
                self.emit(
                    sid,
                    EventBody::prompt_state(
                        id.clone(),
                        PromptState::Queued,
                        at_mac.clone(),
                        Some(position),
                    ),
                );
                // A conversation the daemon runs whose process was let go: it starts again.
                let started = !waiting && self.owned_queued(sid);
                let codex = self
                    .sessions
                    .get(sid)
                    .is_some_and(|s| s.rec.agent == Agent::Codex);
                let message = if let Some(text) = at_mac {
                    text
                } else if started && codex {
                    Text::queued_opening()
                } else if started {
                    Text::queued_starting()
                } else if waiting {
                    Text::delivering()
                } else if busy {
                    Text::queued_behind(position)
                } else {
                    Text::queued_not_waiting()
                };
                let mut r = CommandResult::ok(id, Some(message));
                r.data = Some(json!({"state": "queued", "position": position}));
                r
            }
            CommandOp::ApprovalDecide {
                s: sid,
                n,
                decision,
                reason,
                digest,
            } => {
                if let Err(r) = self.check_live(sid, cmd.sent_at) {
                    return r;
                }
                self.decide(
                    device,
                    sid,
                    *n,
                    *decision,
                    reason.clone(),
                    digest.as_deref(),
                    id,
                )
            }
            CommandOp::TurnStop { s: sid, generation } => {
                if let Err(r) = self.check_live(sid, cmd.sent_at) {
                    return r;
                }
                if let Some(g) = generation
                    && self.sessions[sid].rec.turn_gen != *g
                {
                    return CommandResult::err(id, "old_turn", Text::old_turn());
                }
                // A stop for a turn that has since ended leaves the queue to the next one.
                if generation.is_some() && self.sessions[sid].rec.turn == TurnState::Idle {
                    return CommandResult::ok(id, Some(Text::nothing_running()));
                }
                // Nor is there one to stop while only a background subagent asks for something.
                if self.sessions[sid].aside {
                    return CommandResult::ok(id, Some(Text::nothing_running()));
                }
                let owner = Self::owner_of(device, device_id);
                self.note_stop(sid, &owner, cmd.sent_at);
                self.stop_turn(device, sid, id)
            }
            CommandOp::SessionRcOff { s: sid } => {
                if !self.rc_is_on(sid) {
                    return CommandResult::err(id, "rc_off", Text::session_rc_off());
                }
                if self.on_daemon_clock(cmd.sent_at) < self.sessions[sid].rec.rc_epoch_at {
                    return CommandResult::err(id, "old_epoch", Text::reconnected_since_sent());
                }
                if self.codex_end(sid, Origin::Device, Text::turned_off_from_device()) {
                    self.commit();
                    return CommandResult::ok(id, Some(Text::session_ending()));
                }
                self.rc_off(sid, Origin::Device, Text::turned_off_from_device());
                CommandResult::ok(id, Some(Text::rc_off()))
            }
            CommandOp::SessionRename { s: sid, label } => {
                let Some(s) = self.sessions.get_mut(sid) else {
                    return CommandResult::err(id, "no_session", Text::unknown_session());
                };
                let label = label.trim();
                s.rec.label = (!label.is_empty()).then(|| truncate_chars(label, 64));
                self.dirty.insert(sid.clone());
                CommandResult::ok(id, None)
            }
            CommandOp::SessionClose { s: sid } => self.close_from_device(sid, id, cmd.sent_at),
            CommandOp::SessionRelease { s: sid, interrupt } => {
                self.session_release(id, sid, *interrupt, cmd.sent_at)
            }
            CommandOp::SessionTakeOver {
                s: sid,
                hold,
                interrupt,
                when_idle,
            } => {
                let t = denrei_proto::TakeOver {
                    hold: hold.clone(),
                    interrupt: *interrupt,
                    when_idle: *when_idle == Some(true),
                };
                let by = (device.to_owned(), Self::owner_of(device, device_id));
                self.session_take_over(id, sid, by, &t, *when_idle == Some(false), cmd.sent_at)
            }
        }
    }

    /// How long after a stop was taken an instruction sent before it can still arrive and
    /// pass the freshness checks: the longer of `staleThreshold` and a sealed message's
    /// 10 minutes, with its minute for clocks. Past that, the stop's time is no longer
    /// compared, so a device clock that ran ahead and was set back refuses nothing for
    /// long.
    fn stop_window(&self) -> i64 {
        const SEALED_WINDOW_MS: i64 = 11 * 60 * 1000;
        (self.cfg.stale_threshold.as_millis() as i64).max(SEALED_WINDOW_MS)
    }

    /// A stop from `owner` sent at `sent_at` (its clock) was taken: what it sent before
    /// is refused from now on.
    fn note_stop(&mut self, sid: &str, owner: &str, sent_at: i64) {
        let (window, now) = (self.stop_window(), self.received_at());
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        // Each stop keeps its own window; one taken now covers those sent no later.
        let v = s.stops.entry(owner.to_owned()).or_default();
        v.retain(|(at, taken)| now - taken <= window && *at > sent_at);
        v.push((sent_at, now));
        // Stored: the latest, compared again for a window after a restart.
        let latest = v.iter().map(|(at, _)| *at).max().unwrap_or(sent_at);
        self.ops.push(StoreOp::Stop {
            session_id: sid.to_owned(),
            owner: owner.to_owned(),
            sent_at: latest,
        });
    }

    /// When the command being run was received (the daemon's clock).
    fn received_at(&self) -> i64 {
        self.command_clock.map_or_else(now_ms, |(at, _)| at)
    }

    fn reject_prompt(&mut self, sid: &str, command_id: &str, r: &CommandResult) {
        if self.sessions.contains_key(sid) {
            self.emit(
                sid,
                EventBody::prompt_state(
                    command_id.to_owned(),
                    PromptState::Rejected,
                    r.text(),
                    None,
                ),
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn decide(
        &mut self,
        device: &str,
        sid: &str,
        n: i64,
        decision: Decision,
        reason: Option<String>,
        digest: Option<&str>,
        id: &str,
    ) -> CommandResult {
        let s = self.sessions.get_mut(sid).expect("checked");
        if n != s.rec.approval_seq {
            return CommandResult::err(id, "not_latest", Text::newer_approval());
        }
        let agent = s.rec.agent;
        let Some(pos) = s.approvals.iter().position(|a| a.n == Some(n)) else {
            return CommandResult::err(id, "closed", Text::request_closed());
        };
        if !s.approvals[pos].device_open {
            return CommandResult::err(id, "handed_back", Text::answer_at_pc());
        }
        // Bound to the exact input the device showed.
        if let Some(d) = digest
            && s.approvals[pos].digest.as_deref() != Some(d)
        {
            return CommandResult::err(id, "changed", Text::not_the_request());
        }
        if now_ms() >= s.approvals[pos].wait_until {
            // A conversation the daemon runs has no terminal: the request is denied.
            let owned = self.is_owned(sid);
            self.hand_back_approvals(sid);
            return if owned {
                CommandResult::err(id, "closed", Text::wait_ended_denied())
            } else {
                CommandResult::err(id, "handed_back", Text::wait_ended())
            };
        }
        // Checked again right before an allow: the request may have waited for days. A
        // subagent's request is checked against its own rollout, read again at the hand-over
        // (`finish_allow`).
        let subagents = self.sessions[sid].approvals[pos].rollout.is_some();
        if decision != Decision::Deny && !subagents && self.drop_unsafe_codex(sid) {
            return CommandResult::err(id, "handed_back", Text::unsandboxed_now());
        }
        // An allow of a file edit holds only for the files as they were shown: the diff of
        // one changed since is not what the user saw. Checked outside the lock right before
        // this command (`base_to_check`), never under it: without that check (the request
        // opened meanwhile), the allow is refused and can be sent again.
        let checked = self.base_checked.take();
        let s = self.sessions.get_mut(sid).expect("checked");
        if decision != Decision::Deny
            && let Some(pos) = s.approvals.iter().position(|a| a.n == Some(n))
            && let Some(base) = s.approvals[pos].base.clone()
        {
            let holds = match checked {
                Some(c) if c.sid == sid && c.n == n && c.base == base => c.holds,
                _ => {
                    return CommandResult::err(id, "changed", Text::not_the_request());
                }
            };
            if !holds {
                let text = if self.is_owned(sid) {
                    Text::file_changed_denied()
                } else {
                    Text::file_changed()
                };
                self.hand_back_approvals(sid);
                return CommandResult::err(id, "changed", text);
            }
        }
        let s = self.sessions.get_mut(sid).expect("checked");
        let Some(pos) = s.approvals.iter().position(|a| a.n == Some(n)) else {
            return CommandResult::err(id, "closed", Text::request_closed());
        };
        let mut a = s.approvals.remove(pos);
        let mut message = None;
        let outcome = match decision {
            Decision::Allow => PermOutcome::Allow {
                updated_permissions: None,
            },
            Decision::AllowSession => match session_rules(agent, a.suggestions.as_ref()) {
                Some(updated) => PermOutcome::Allow {
                    updated_permissions: Some(updated),
                },
                _ => {
                    message = Some(Text::allowed_once().to_owned());
                    PermOutcome::Allow {
                        updated_permissions: None,
                    }
                }
            },
            Decision::Deny => PermOutcome::Deny {
                message: reason
                    .clone()
                    .map(|r| format!("Denied from denrei: {r}"))
                    .unwrap_or_else(|| "Denied from denrei.".into()),
            },
        };
        // What was applied: a session-wide allow with no rule to add is an allow-once.
        let applied = if decision == Decision::AllowSession && message.is_some() {
            Decision::Allow
        } else {
            decision
        };
        let waiting = a.tx.as_ref().is_some_and(|tx| !tx.is_closed());
        if waiting {
            let tx = a.tx.take().expect("checked");
            self.outbox.push((tx, outcome));
        } else {
            // The hook is gone; the agent asks at the PC.
            let s = self.sessions.get_mut(sid).expect("checked");
            s.approvals.insert(pos.min(s.approvals.len()), a);
            let owned = self.is_owned(sid);
            self.hand_back_approvals(sid);
            return if owned {
                CommandResult::err(id, "closed", Text::request_closed())
            } else {
                CommandResult::err(id, "handed_back", Text::request_gone())
            };
        }
        a.device_open = false;
        let status = if decision == Decision::Deny {
            "denied"
        } else {
            "allowed"
        };
        let mut rec = Self::approval_rec(sid, &a, status);
        rec.decided_by = Some(device.to_owned());
        rec.decision = serde_json::to_value(applied)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned));
        rec.reason = reason;
        let resolution = match applied {
            Decision::Allow => ApprovalResolution::Allow,
            Decision::AllowSession => ApprovalResolution::AllowSession,
            Decision::Deny => ApprovalResolution::Deny,
        };
        // A thread the daemon runs gets the same final check, without a reading: its driver
        // asks for it right before it answers Codex (`owned_finish_allow`).
        let owned = self.is_owned(sid);
        if agent == Agent::Codex
            && (!self.cfg.allow_unsafe_modes || owned)
            && applied != Decision::Deny
        {
            // Recorded once the sandbox is read again right before the hand-over.
            let s = self.sessions.get_mut(sid).expect("checked");
            s.allowing.push(Allowing {
                key: a.key,
                n,
                rc_epoch: s.rec.rc_epoch,
                turn_gen: a.turn_gen,
                rollout: a.rollout.clone(),
                rec,
                resolution,
                by: device.to_owned(),
            });
        } else {
            self.ops.push(StoreOp::Approval(rec.clone()));
            self.handing_over(a.key, n, rec);
            self.emit(
                sid,
                EventBody::ApprovalResolved {
                    n,
                    decision: resolution,
                    by: Some(device.to_owned()),
                },
            );
        }
        self.show_next_approval(sid);
        self.refresh_turn(sid);
        CommandResult::ok(id, message)
    }

    fn stop_turn(&mut self, device: &str, sid: &str, id: &str) -> CommandResult {
        // A stop already asked for (deferred behind a PC approval): as while stopping.
        if self.sessions[sid].rec.stop_requested {
            return CommandResult::ok(id, Some(Text::already_stopping()));
        }
        match self.sessions[sid].rec.turn {
            TurnState::Idle => {
                // A stop from the app with nothing running still clears the queue (a sealed
                // stop for a turn that has ended returned before this).
                self.discard_queue(sid, Text::turn_stopped());
                return CommandResult::ok(id, Some(Text::nothing_running()));
            }
            // Queued after the first stop: for the turn after it.
            TurnState::Stopping => {
                return CommandResult::ok(id, Some(Text::already_stopping()));
            }
            TurnState::Running | TurnState::AwaitingApproval => {}
        }
        self.discard_queue(sid, Text::turn_stopped());
        if self.owned_codex_driven(sid) {
            // A Codex thread the daemon runs: its driver sends the interrupt only for a turn
            // whose owner is settled, so what the stop denies waits for that.
            let s = self.sessions.get_mut(sid).expect("checked");
            s.stop_denies = Some((device.to_owned(), s.rec.turn_gen));
        } else {
            self.deny_for_stop(sid, device);
        }
        let handed_back = self.sessions[sid].approvals.iter().any(|a| !a.device_open);
        if handed_back {
            // The PC decides the open request first; the stop takes effect after it.
            let s = self.sessions.get_mut(sid).expect("checked");
            s.rec.stop_requested = true;
            self.dirty.insert(sid.to_owned());
            return CommandResult::ok(id, Some(Text::stop_after_approval().to_owned()));
        }
        self.set_turn(sid, TurnState::Stopping, None);
        // A process the daemon runs is interrupted.
        self.owned_interrupt(sid);
        CommandResult::ok(id, Some(Text::stopping()))
    }

    /// Session `sid`'s turn's requests still answerable from devices are denied with the stop
    /// message, by `device`'s stop.
    fn deny_for_stop(&mut self, sid: &str, device: &str) {
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        let mut resolved = Vec::new();
        let mut stop_denials = Vec::new();
        // Those of background subagents aren't the turn's.
        s.approvals.retain_mut(|a| {
            if !a.device_open || a.aside {
                return true;
            }
            if let Some(tx) = a.tx.take() {
                stop_denials.push(tx);
            }
            if let Some(n) = a.n {
                let mut rec = Self::approval_rec(sid, a, "denied");
                rec.device_open = false;
                rec.decided_by = Some(device.to_owned());
                rec.decision = Some("deny".into());
                resolved.push((n, rec));
            }
            false
        });
        for tx in stop_denials {
            self.outbox.push((
                tx,
                PermOutcome::Deny {
                    message: STOP_REASON.into(),
                },
            ));
        }
        for (n, rec) in resolved {
            self.ops.push(StoreOp::Approval(rec));
            self.emit(
                sid,
                EventBody::ApprovalResolved {
                    n,
                    decision: ApprovalResolution::Deny,
                    by: Some(device.to_owned()),
                },
            );
        }
    }

    // ---------------------------------------------------------------- clients

    /// Answers `hello`: the welcome, where to replay from, and the cursors live events are
    /// compared with. Subscribe before calling, so no live event is missed. The replay itself
    /// is read page by page with `events_page`, so the engine is never held for long.
    pub fn welcome(&self, hello: &Hello) -> (Welcome, Vec<(String, i64)>, BTreeMap<String, i64>) {
        let sessions: Vec<SessionSummary> = self
            .summaries()
            .into_iter()
            .map(|mut s| {
                s.cwd = self.redactor.text(&s.cwd);
                s.label = s.label.map(|l| self.redactor.text(&l));
                s.title = s.title.map(|t| self.redactor.text(&t));
                s
            })
            .collect();
        let mut gaps = BTreeMap::new();
        let mut replay = Vec::new();
        let mut cursors = BTreeMap::new();
        for s in &sessions {
            cursors.insert(s.id.clone(), s.last_seq);
        }
        let mut from = |sid: &str, after: i64, last: i64| {
            // A cursor ahead of the log belongs to another history (a reset database).
            let after = if after > last {
                gaps.insert(sid.to_owned(), "reset".to_owned());
                0
            } else {
                after
            };
            match self.store.events_after(sid, after, 1) {
                Ok((_, true)) => {
                    gaps.entry(sid.to_owned())
                        .or_insert_with(|| "truncated".to_owned());
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(error = %e, "reading the event log failed");
                    gaps.entry(sid.to_owned())
                        .or_insert_with(|| "unavailable".to_owned());
                }
            }
            replay.push((sid.to_owned(), after));
            after
        };
        // Explicit cursors are honored even for sessions that closed meanwhile.
        for (sid, &after) in &hello.resume.sessions {
            let Some(s) = self.sessions.get(sid) else {
                continue;
            };
            let after = from(sid, after, s.rec.last_seq);
            cursors.insert(sid.clone(), after);
        }
        // Sessions the device has no cursor for: their latest events, when asked.
        let history = hello.want.history.clamp(0, denrei_proto::MAX_HISTORY);
        if history > 0 {
            for s in &sessions {
                if hello.resume.sessions.contains_key(&s.id) {
                    continue;
                }
                // What was said beside it doesn't take the place of the conversation's own.
                let start = self
                    .store
                    .events_before_last(&s.id, history, "side.updated");
                let start = start.unwrap_or(s.last_seq - history).max(0);
                let after = from(&s.id, start, s.last_seq);
                cursors.insert(s.id.clone(), after);
            }
        }
        let host_after = hello
            .resume
            .host
            .map(|after| from("", after, self.host_seq));
        cursors.insert(String::new(), host_after.unwrap_or(self.host_seq));
        let welcome = Welcome {
            host: HostInfo {
                name: self.cfg.host_name.clone(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
                grant: None,
                discovery_key: None,
                discovery_epoch: None,
                enrollment: None,
                internet: (!self.cfg.transport.internet).then_some(false),
                hub: self.hub.then_some(true),
                addrs: self
                    .local_port
                    .map(crate::local::lan::own_addresses)
                    .unwrap_or_default(),
                side_chat: Some(true),
            },
            clock: now_ms(),
            sessions,
            launches: self.welcome_launches(),
            gaps,
            rev: Some(denrei_proto::REVISION),
            min_rev: Some(denrei_proto::MIN_REVISION),
        };
        (welcome, replay, cursors)
    }

    /// What the replay of `welcome` leaves out of the side chats of the sessions the device has
    /// no cursor for (`replay`: where each starts): the last `SIDE_HISTORY` questions before it
    /// with all that was said of them, but for side chats cleared since. They go before it.
    pub fn side_history(&self, hello: &Hello, replay: &[(String, i64)]) -> Vec<Event> {
        let mut out = Vec::new();
        for (sid, after) in replay {
            if sid.is_empty() || hello.resume.sessions.contains_key(sid) {
                continue;
            }
            let all = self.store.events_of_kind(sid, "side.updated");
            out.extend(side::before(all.unwrap_or_default(), *after));
        }
        out
    }

    /// Up to `BACKLOG_PAGE` events after `after`. An empty page ends a replay.
    pub fn events_page(&self, sid: &str, after: i64) -> Vec<Event> {
        match self.store.events_after(sid, after, BACKLOG_PAGE) {
            Ok((page, _)) => page,
            Err(e) => {
                tracing::warn!(error = %e, "reading the event log failed");
                Vec::new()
            }
        }
    }

    /// The newest event of a session (`""` for host-wide events). A replay stops there: what
    /// follows arrives live.
    pub fn last_seq(&self, sid: &str) -> i64 {
        if sid.is_empty() {
            self.host_seq
        } else {
            self.sessions.get(sid).map_or(0, |s| s.rec.last_seq)
        }
    }

    pub fn session_ids(&self) -> Vec<String> {
        self.sessions.keys().cloned().collect()
    }

    // ---------------------------------------------------------------- CLI

    /// `denrei end`: ends a session a device started or resumed, or all of them, as End from
    /// the device would: a turn that runs is interrupted, and the conversation can be
    /// resumed. Those it ended, or is ending (`ending`).
    pub fn cli_end(&mut self, target: Option<&str>) -> Vec<String> {
        let ids: Vec<String> = self
            .sessions
            .iter()
            .filter(|(id, s)| {
                s.rec.rc
                    && target.is_none_or(|t| id.as_str() == t || id.ends_with(&format!(":{t}")))
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in &ids {
            if !self.codex_end(id, Origin::Pc, Text::ended_at_mac()) {
                self.rc_off(id, Origin::Pc, Text::ended_at_mac());
            }
        }
        self.commit();
        ids
    }

    pub fn clients(&self) -> usize {
        self.channel_count()
    }

    /// The relay runs with `keys`: paired devices get grants for it.
    pub fn set_relay_keys(&mut self, keys: std::sync::Arc<crate::keys::HostKeys>) {
        self.relay_keys = Some(keys);
    }

    /// The internet path runs and the Mac is a hub (docs/spec/04-transport.md#through-a-hub).
    pub fn set_hub(&mut self, on: bool) {
        self.hub = on;
    }

    /// The local path listens on `port`.
    pub fn set_local_port(&mut self, port: u16) {
        self.local_port = Some(port);
    }

    /// A new grant for paired device `device_id`, while the relay runs.
    pub fn device_grant(&self, device_id: &str) -> Option<denrei_proto::signed::Signed> {
        let d = self.active_device(device_id)?;
        self.grant_for(&d)
    }

    /// A new grant for device `d`, while the relay runs.
    pub fn grant_for(&self, d: &crate::store::DeviceRec) -> Option<denrei_proto::signed::Signed> {
        let keys = self.relay_keys.as_ref()?;
        crate::relay::device_grant(keys, d, crate::util::now_secs())
    }

    /// A channel opened, of a paired device or a local client. Returns its id for
    /// [`Self::channel_closed`].
    pub fn channel_opened(&mut self) -> u64 {
        self.channel_next += 1;
        self.channels.insert(self.channel_next);
        self.channel_next
    }

    pub fn channel_closed(&mut self, channel: u64) {
        self.channels.remove(&channel);
    }

    fn channel_count(&self) -> usize {
        self.channels.len()
    }

    // ---------------------------------------------------------------- maintenance

    /// Hourly: closes sessions idle and off for too long, purges old closed sessions and
    /// prunes the event log. Returns the attachment files to remove (off the lock).
    pub fn maintenance(&mut self) -> Vec<String> {
        if self.stopped || self.store_failed {
            return Vec::new();
        }
        let now = now_ms();
        let close_after = self.cfg.off_session_close_after.as_millis() as i64;
        let retention = self.cfg.closed_session_retention.as_millis() as i64;
        let to_close: Vec<String> = self
            .sessions
            .values()
            .filter(|s| {
                s.rec.status == SessionStatus::Active
                    && !s.rec.rc
                    && s.rec.turn == TurnState::Idle
                    && s.queue.is_empty()
                    && now - s.rec.last_active_at > close_after
            })
            .map(|s| s.rec.id.clone())
            .collect();
        for sid in to_close {
            if let Some(s) = self.sessions.get_mut(&sid) {
                s.rec.status = SessionStatus::Closed;
                s.rec.closed_at = Some(now);
                self.dirty.insert(sid);
            }
        }
        self.commit();
        let to_purge: Vec<String> = self
            .sessions
            .values()
            .filter(|s| {
                s.rec.status == SessionStatus::Closed
                    && s.rec.closed_at.is_some_and(|c| now - c > retention)
            })
            .map(|s| s.rec.id.clone())
            .collect();
        for sid in to_purge {
            if let Err(e) = self.store.purge_session(&sid) {
                tracing::warn!(error = %e, "purging a session failed");
                continue;
            }
            self.launch_session_purged(&sid);
            self.sessions.remove(&sid);
            self.handled_commands.remove(&sid);
            self.side.purged(&sid);
        }
        // Launches ended with their sessions.
        self.commit();
        let thirty_days = Duration::from_secs(30 * 24 * 3600).as_millis() as i64;
        let week = Duration::from_secs(7 * 24 * 3600).as_millis() as i64;
        self.prune_launches(now - retention);
        if let Err(e) = self
            .store
            .prune(self.cfg.retain_per_session, thirty_days, week)
        {
            tracing::warn!(error = %e, "pruning the event log failed");
        }
        let files = self.purge_attachments(now);
        self.commit();
        // Files go only once their records are gone for good.
        if self.store_failed {
            return Vec::new();
        }
        files
    }
}

/// The digest of an approval's masked input: SHA-256 of its compact JSON with sorted keys
/// (`serde_json`'s map is ordered), base64url (docs/spec/05-protocol.md#events-daemon--device).
pub fn input_digest(input: &Value) -> String {
    use sha2::Digest;
    let text = serde_json::to_vec(input).unwrap_or_default();
    denrei_proto::ids::b64(&sha2::Sha256::digest(&text))
}

/// The digest of what an approval shows: its masked input, and with the session rules an
/// allow for the session grants and, for a file edit, the state of its files (kept in the
/// daemon), `{"input": …, "session_rules": …, "base": …}`.
pub fn approval_digest(
    input: &Value,
    session_rules: Option<&Value>,
    base: Option<&Value>,
) -> String {
    if session_rules.is_none() && base.is_none() {
        return input_digest(input);
    }
    let mut v = json!({"input": input});
    if let Some(rules) = session_rules {
        v["session_rules"] = rules.clone();
    }
    if let Some(base) = base {
        v["base"] = base.clone();
    }
    input_digest(&v)
}

/// Why a sealed command from the relay is refused before it runs, if it is: only the commands
/// docs/spec/05-protocol.md#sealed-one-shot-messages allows, with the fields that bind them
/// to what the user saw, sent within the last 10 minutes.
pub(crate) fn sealed_refusal(cmd: &Command, now_ms: i64) -> Option<CommandResult> {
    let id = &cmd.command_id;
    let refuse = |code: &str, msg: Text| Some(CommandResult::err(id, code, msg));
    const WINDOW_MS: i64 = 10 * 60 * 1000;
    const SKEW_MS: i64 = 60 * 1000;
    if now_ms.saturating_sub(cmd.sent_at) > WINDOW_MS
        || cmd.sent_at.saturating_sub(now_ms) > SKEW_MS
    {
        return refuse("stale", Text::stale());
    }
    match &cmd.op {
        CommandOp::TurnStop { generation, .. } => {
            if generation.is_none() {
                return refuse(
                    "bad_request",
                    Text::plain("a stop sent through the relay names its turn (gen)"),
                );
            }
            None
        }
        CommandOp::PromptSend {
            attachments,
            epoch,
            after_seq,
            ..
        } => {
            if !attachments.is_empty() || epoch.is_none() || after_seq.is_none() {
                return refuse(
                    "bad_request",
                    Text::plain(
                        "a reply sent through the relay has no attachments and names its epoch and event",
                    ),
                );
            }
            None
        }
        CommandOp::ApprovalDecide { digest, .. } => {
            if digest.is_none() {
                return refuse(
                    "bad_request",
                    Text::plain("a decision sent through the relay names its digest"),
                );
            }
            None
        }
        _ => refuse(
            "not_allowed",
            Text::plain("this command can't be sent through the relay"),
        ),
    }
}

mod aside;
mod devices;
pub use devices::{TooOld, check_device_name};
mod attachments;
pub use attachments::{ChunkPlan, EndPlan, GetPlan, ImageRead, ImageSource, VocabPlan};
mod launches;
mod mac;
pub use mac::{Continued, MacConversation, MacRelease, MacScan, MacSeen};
mod owned;
mod owned_codex;
pub use launches::Reporter;
#[cfg(test)]
pub use owned::set_next_conversation;
pub use owned::{Held, Watched};
pub use owned_codex::{CodexStart, Copied, CopiedTurn};
mod side;
mod slash;
mod tasks;

/// What reading session `s`'s transcript between hooks asks for: of the turn that runs, or
/// of its conversation open at the Mac. `None` with no transcript known.
fn tail_want(s: &Session) -> Option<transcript::TailWant> {
    let path = s.rec.transcript_path.clone()?;
    let offset = s.rec.transcript_offset;
    let mac = !s.tail_followed();
    let known = s
        .tail_hold
        .as_ref()
        .filter(|h| h.at == offset && !mac)
        .and_then(|h| h.file);
    Some(transcript::TailWant {
        path,
        offset,
        mark: s.rec.transcript_file.clone(),
        known,
        turn: (s.rec.turn_gen, s.rec.rc_epoch),
        mac,
        conversation: mac.then(|| s.rec.agent_session_id.clone()),
    })
}

#[cfg(test)]
pub(crate) mod tests;
