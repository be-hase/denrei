//! Application messages exchanged between the denrei daemon and its clients.
//!
//! See `docs/spec/05-protocol.md`. Every message is one JSON object. The handshake, the
//! record layer, sealed messages and the local framing are in the submodules.

pub mod fingerprint;
pub mod handshake;
pub mod ids;
pub mod local;
pub mod notify;
pub mod relay;
pub mod revision;
pub mod rng;
pub mod rtc;
pub mod sealed;
pub mod signed;
pub mod tasks;
pub mod text;
pub mod usage;

pub use revision::{Fit, MIN_REVISION, REVISION, Revisions};
pub use tasks::{LogItem, TaskInfo, TaskLog, TaskOutput, TasksList};
pub use text::Text;
pub use usage::{BatteryUsage, DiskUsage, MemoryUsage, Usage};

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Errors of the crypto and framing layers. Messages never include key material.
#[derive(Debug, thiserror::Error)]
pub enum ProtoError {
    #[error("malformed {0}")]
    Malformed(&'static str),
    #[error("bad {0} encoding")]
    Encoding(&'static str),
    #[error("signature or MAC check failed")]
    BadSignature,
    #[error("decryption failed")]
    Crypto,
    #[error("message too large")]
    TooLarge,
    /// An authenticated record past the next one expected: one in between went missing
    /// on the way (docs/spec/05-protocol.md#records).
    #[error("a record is missing before this one")]
    OutOfOrder,
    #[error("unsupported protocol version {0}")]
    Version(u8),
    #[error("the peer aborted the handshake: {0}")]
    Aborted(String),
    #[error("the channel has carried its maximum number of records")]
    Exhausted,
    #[error("the peer doesn't acknowledge what it was sent")]
    Stalled,
    #[error("the peer asks for records that were never sent")]
    ResumePoint,
    /// A key kept outside the process ([`ids::Signer`]) didn't sign.
    #[error("the signing key can't be used")]
    Signer,
}

impl ProtoError {
    /// From [`handshake::Channel::open`]: the record couldn't be authenticated (malformed,
    /// oversized, or it doesn't decrypt), so it says nothing about the channel.
    pub fn is_unauthenticated(&self) -> bool {
        matches!(
            self,
            Self::Crypto | Self::TooLarge | Self::Malformed("record")
        )
    }

    /// From [`handshake::Channel::open`]: a fault of the transport rather than of the
    /// peer, which closes only the transport (the channel is resumed on another): a record
    /// that can't be authenticated, or a gap, which only shows that the path lost or held
    /// back a record. Any other error ends the channel.
    pub fn closes_transport(&self) -> bool {
        self.is_unauthenticated() || matches!(self, Self::OutOfOrder)
    }
}

/// Protocol identifier carried in handshakes.
pub const PROTOCOL_VERSION: &str = "denrei/1";

/// Messages sent by a device (or a development client) to the daemon.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ClientMessage {
    Hello(Hello),
    Cmd(Command),
    /// The device unpairs itself from the host: the daemon removes it, as a revocation at
    /// the Mac does, and answers `unpaired.ack`.
    Unpaired {},
    /// The answer to the host's `unpaired` on a channel of a revoked enrollment.
    #[serde(rename = "unpaired.ack")]
    UnpairedAck {
        enrollment: i64,
    },
}

/// Messages sent by the daemon to a device.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ServerMessage {
    Welcome(Welcome),
    Event(Event),
    Result(CommandResult),
    /// The replay after `welcome` is complete: later events are live.
    CaughtUp,
    /// Host details that changed while the channel is open.
    Host(HostUpdate),
    /// The answer to the device's `unpaired`: enrollment `enrollment` is removed.
    #[serde(rename = "unpaired.ack")]
    UnpairedAck {
        enrollment: i64,
    },
    /// The only message on a channel whose device handshake used a revoked enrollment's
    /// key: enrollment `enrollment` was removed at the Mac.
    Unpaired {
        enrollment: i64,
    },
    /// In place of `welcome`: the daemon doesn't serve this device, and says why (a
    /// revision it doesn't speak). The channel ends after it.
    Refused(Refused),
    /// The answer to a side question so far (`side.ask`), masked: not logged, and each one
    /// replaces the one before.
    #[serde(rename = "side.partial")]
    SidePartial(SidePartial),
}

/// The answer to a side question so far (docs/spec/05-protocol.md#side-chats).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SidePartial {
    pub s: String,
    /// The side chat.
    pub side: String,
    /// The `command_id` of the `side.ask`.
    pub command_id: String,
    /// All of the answer so far, Markdown.
    pub text: String,
}

/// The most characters of a side question (`side.ask`).
pub const MAX_SIDE_QUESTION: usize = 8000;

/// How a side question stands (`side.updated`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SideState {
    /// Asked: the answer is on its way.
    Asking,
    Answered,
    Failed,
    /// A device gave it up.
    Cancelled,
    /// The side chat is over: its questions are forgotten.
    Cleared,
}

/// Why the daemon doesn't serve a device channel (docs/spec/05-protocol.md#hello).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Refused {
    /// `outdated`: one side is too old for the other; `detail` says which.
    pub code: String,
    /// What happened, in English.
    pub message: String,
    /// What `message` says, by code (`text::Text`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
    /// The revisions the daemon speaks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rev: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_rev: Option<u32>,
}

/// The `code` of `refused`, and of a `paired` or a result that fails for a revision.
pub const CODE_OUTDATED: &str = "outdated";

impl Refused {
    /// The daemon's refusal for a peer of the revisions that `fit` found it doesn't fit,
    /// `None` if it fits.
    pub fn of(fit: Fit) -> Option<Self> {
        let message = match fit {
            Fit::Speaks(_) => return None,
            Fit::PeerTooOld => Text::app_too_old(),
            Fit::PeerTooNew => Text::mac_too_old(),
        };
        let (message, detail) = message.into_parts();
        Some(Self {
            code: CODE_OUTDATED.into(),
            message,
            detail,
            rev: Some(REVISION),
            min_rev: Some(MIN_REVISION),
        })
    }
}

/// Host details that changed; absent fields are unchanged.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct HostUpdate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery_key: Option<String>,
    /// The epoch of `discovery_key`, present with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery_epoch: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AppInfo {
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<u64>,
}

/// First message of every channel.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Hello {
    pub app: AppInfo,
    /// Device clock, ms since the Unix epoch.
    pub clock: i64,
    #[serde(default)]
    pub resume: Resume,
    #[serde(default)]
    pub want: Want,
    /// The revisions the app speaks (absent: 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rev: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_rev: Option<u32>,
}

impl Hello {
    pub fn revisions(&self) -> Revisions {
        Revisions {
            rev: self.rev,
            min_rev: self.min_rev,
        }
    }
}

/// What the device wants beyond its cursors.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Want {
    /// For each session without a cursor: replay up to this many of its latest events.
    #[serde(default)]
    pub history: i64,
}

/// The most events `want.history` replays per session.
pub const MAX_HISTORY: i64 = 1000;

/// Last sequence number the device has seen, per stream.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Resume {
    /// Host-wide events (session id `""`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<i64>,
    #[serde(default)]
    pub sessions: BTreeMap<String, i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HostInfo {
    pub name: String,
    pub version: String,
    /// The device's grant for the relay, which the Mac issues anew on every `welcome`
    /// (docs/spec/04-transport.md#relay); for paired devices only, and absent while the Mac
    /// has no relay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<signed::Signed>,
    /// The current discovery key, base64url; for paired devices only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery_key: Option<String>,
    /// The epoch of `discovery_key`, present with it: each key that replaces one has a
    /// higher epoch (taken from the clock, so it also rises after a restore from a backup).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery_epoch: Option<u64>,
    /// The device's enrollment: when it was paired (ms since the Unix epoch). Every sealed
    /// message the device sends names it (`enrollment`); for paired devices only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enrollment: Option<i64>,
    /// False: the Mac uses the local network only, so the device doesn't try the internet
    /// path. Absent: true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub internet: Option<bool>,
    /// True: the Mac relays channels to other Macs on its network, for its own paired devices
    /// (docs/spec/04-transport.md#through-a-hub). Absent: false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub: Option<bool>,
    /// The Mac's own addresses on its local path, `ip:port` (IPv4 first), which the device
    /// links it to a hub by (docs/spec/04-transport.md#through-a-hub). Absent: none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addrs: Vec<String>,
    /// True: the Mac answers side questions (`side.ask`, docs/spec/05-protocol.md#side-chats).
    /// Absent: false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side_chat: Option<bool>,
    /// True: an instruction that waits in the queue can be cancelled (`prompt.cancel`). Absent:
    /// false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_cancel: Option<bool>,
    /// The most bytes of a video the Mac takes with an instruction
    /// (docs/spec/05-protocol.md#attachments). Absent: it takes none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_bytes: Option<u64>,
    /// True: the Mac takes notification addresses (`notify.set`). Absent: false, also while it
    /// has no way to send any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify: Option<bool>,
    /// True: the Mac, a hub, passes on notifications of other Macs
    /// (docs/spec/04-transport.md#through-a-hub-to-the-gateway). Absent: false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub_notify: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Welcome {
    pub host: HostInfo,
    pub clock: i64,
    pub sessions: Vec<SessionSummary>,
    /// Launches starting, and bound ones whose session has remote control on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub launches: Vec<LaunchInfo>,
    /// Sessions whose resume cursor is older than the retained log.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub gaps: BTreeMap<String, String>,
    /// The revisions the daemon speaks (absent: 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rev: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_rev: Option<u32>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Agent {
    Claude,
    Codex,
}

impl Agent {
    pub fn as_str(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Surface {
    Terminal,
    Desktop,
    Launched,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Active,
    Closed,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TurnState {
    Idle,
    Running,
    AwaitingApproval,
    Stopping,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Pc,
    Device,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionSummary {
    pub id: String,
    pub agent: Agent,
    pub cwd: String,
    /// The user's name for the session (`session.rename`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The agent's own title for it: Claude Code's session title, or a launch's own. A
    /// device shows `label`, else this, else the directory's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub surface: Surface,
    pub rc: bool,
    pub status: SessionStatus,
    pub turn: TurnState,
    /// The turn's generation, as `turn.updated` names it: a stop of the turn shown names it.
    #[serde(default)]
    pub turn_gen: i64,
    /// `turn` only shows that a background subagent asks for something: no turn runs, and
    /// there is none to stop.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub aside: bool,
    /// The turn that runs was started at the Mac.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub turn_at_mac: bool,
    pub synced: bool,
    /// Instructions waiting for delivery.
    pub queue: usize,
    /// Highest event sequence number of this session.
    pub last_seq: i64,
    /// Launched sessions: the launch and how to continue at the PC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<LaunchRef>,
    /// Claude Code: the background tasks its latest `Stop` reported as running. The agent
    /// goes on by itself when one finishes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub background: Vec<BackgroundTask>,
    /// The subagents running now, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subagents: Vec<Subagent>,
}

/// The kind of a `BackgroundTask` that is a prompt the agent scheduled for later.
pub const SCHEDULE: &str = "schedule";

/// A background task an agent left running (`session.updated` `background`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BackgroundTask {
    pub id: String,
    /// `shell`, `subagent`, `schedule` (a prompt scheduled in the session, which is its
    /// `description`), or another kind the agent names.
    pub kind: String,
    /// What the agent said it does.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// A subagent's type, such as `Explore`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
    /// `mac` for one started at the Mac, `unsure` for one that may have been: the end of the
    /// session leaves it. Absent for the session's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

/// A running subagent (`session.updated` `subagents`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Subagent {
    pub id: String,
    /// Its type, such as `Explore` (Claude Code) or `default` (Codex).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
}

/// A launched session's launch (`session.updated`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LaunchRef {
    pub id: String,
    /// `claude attach <short id>` or `codex resume <thread id>`, once known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attach_hint: Option<String>,
    /// The session's settings, as chosen at launch or changed since; absent when all are
    /// the agent's defaults.
    #[serde(default, skip_serializing_if = "LaunchSettings::is_default")]
    pub settings: LaunchSettings,
    /// Claude Code: the model its last reply came from, wherever it was written. It may be
    /// another than the one in `settings`: chosen at the Mac, or by its configuration there.
    /// Codex: the one its thread has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The effort it runs with, as its process or thread says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Codex: the permission mode its thread has, when it is one denrei has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// The session is restarting with new settings (`launch.settings`), or compacting.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub restarting: bool,
    /// While `restarting`: why, `settings` (`launch.settings`) or `compact` (`/compact`,
    /// `session.command`). Absent when not restarting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart_reason: Option<String>,
    /// Claude Code: who has the conversation (docs/spec/02-agent-adapters.md#claude-code-1):
    /// `daemon` while the daemon's process runs it, `released` when the daemon has given
    /// the process up (the next instruction starts it again), `mac` while it is open at the
    /// Mac (instructions are refused). Absent for Codex. A value a receiver doesn't know
    /// reads as absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<String>,
    /// What has the conversation at the Mac: Claude Code, while `held` is `mac`; Codex, while
    /// another Codex than the one denrei shares has the thread. An older daemon sends none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac: Option<Box<AtMac>>,
    /// Codex: the thread is archived, so nothing goes on in it until it no longer is
    /// (`session.unarchive`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
}

/// What has a conversation at the Mac
/// (docs/spec/05-protocol.md#who-has-it-at-the-mac). A value of `place` or `state` a receiver
/// doesn't know reads as `unknown`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AtMac {
    /// Claude Code: `terminal`, `claude_app` (the Claude desktop app), `other` or `unknown`.
    /// Codex: `codex_app` (an app with a Codex of its own, `app`) or `codex` (another Codex).
    pub place: String,
    /// `idle`, `busy` (a turn runs), `waiting` (a turn waits for the user there), `background`
    /// (something it started runs, or is scheduled), `suspended` (Ctrl-Z in a terminal) or
    /// `unknown`.
    pub state: String,
    /// Since when it is in that state (ms since the Unix epoch), if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<i64>,
    /// The daemon can close it there, for a device to go on (`session.take_over`,
    /// `launch.start` with `take_over`), and names the process in `hold`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub take_over: bool,
    /// Names that process, so that no other is ever closed: opaque, and good until the daemon
    /// restarts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<String>,
    /// It is also connected to the Claude app's Remote Control.
    #[serde(default, skip_serializing_if = "is_false")]
    pub remote: bool,
    /// The daemon closes it there once it is idle (`when_idle`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub when_idle: bool,
    /// It is being closed there now.
    #[serde(default, skip_serializing_if = "is_false")]
    pub closing: bool,
    /// With `place` `codex_app`: the app's name (`ChatGPT`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// A device can go on in a copy of the conversation (`launch.start` with `copy`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub copy: bool,
    /// `terminal`, `idle`: something is scheduled in it (`/loop`), which the terminal runs when it
    /// is due. Closed there for a device, it runs again once the daemon's process has the
    /// conversation: from the device's next instruction.
    #[serde(default, skip_serializing_if = "is_false")]
    pub scheduled: bool,
    /// In `launch.history`, Claude Code: a device can open the conversation as it is there, with
    /// nothing closed at the Mac (`launch.start` with `read`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub read: bool,
}

/// What `launch.start` with `resume` does about a terminal at the Mac that has the
/// conversation: as `session.take_over`'s fields.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TakeOver {
    pub hold: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub interrupt: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub when_idle: bool,
}

/// The settings a launched session runs with. Each one left out is the agent's own
/// default: no flag is passed for it (docs/spec/02-agent-adapters.md#settings).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LaunchSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// The permission mode: one of `LaunchModels::permission_modes` for the agent, in Claude
    /// Code's names (Codex takes `manual`, `auto` and `plan`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

impl LaunchSettings {
    pub fn is_default(&self) -> bool {
        self.model.is_none() && self.effort.is_none() && self.mode.is_none()
    }
}

/// A model a device may pick for a launched session, from the agent's catalog: Codex's own,
/// or denrei's list of Claude Code's (`launch.models`, docs/spec/05-protocol.md#models).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentModel {
    /// What `model` names it as in `launch.start` and `launch.settings`.
    pub model: String,
    /// Its name as shown.
    pub name: String,
    /// The effort it runs with when none is chosen, one of `efforts`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
    /// The effort levels it takes, in the catalog's order (none: the catalog lists none).
    #[serde(default)]
    pub efforts: Vec<String>,
    /// The model the agent runs when none is chosen, as far as its catalog says. At most one
    /// model of a list has it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub default: bool,
    /// An earlier model, which the agent lists apart from those it recommends.
    #[serde(default, skip_serializing_if = "is_false")]
    pub older: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// The `data` of a `launch.models` result: the models, in the catalog's order, and the
/// permission modes the agent takes (`mode` of `launch.start` and `launch.settings`), in the
/// order to offer them. An older daemon sends no `permission_modes`: then Claude Code takes
/// its own five and Codex none.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LaunchModels {
    pub models: Vec<AgentModel>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permission_modes: Vec<String>,
    /// The daemon lists the agent's past conversations (`launch.history`) and resumes them
    /// (`launch.start` `resume`). An older daemon sends none.
    #[serde(default, skip_serializing_if = "is_false")]
    pub resume: bool,
    /// The daemon goes on in a copy of one (`launch.start` `copy`). An older daemon sends none.
    #[serde(default, skip_serializing_if = "is_false")]
    pub copy: bool,
}

/// A past conversation of an agent (`launch.history`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Conversation {
    /// The agent's id: what `resume` of `launch.start` takes.
    pub id: String,
    /// Its title, as the agent has it; absent when it has none denrei can show.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// When it was last written (ms since the epoch).
    pub updated_at: i64,
    /// It may be running now (it can't be resumed then).
    #[serde(default, skip_serializing_if = "is_false")]
    pub running: bool,
    /// It is open at the Mac, in a terminal or an app (`running` is set too).
    #[serde(default, skip_serializing_if = "is_false")]
    pub at_mac: bool,
    /// With `at_mac`: what has it there. An older daemon sends none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac: Option<AtMac>,
    /// denrei's session for it, when denrei has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

/// The `data` of a `launch.history` result: a page of conversations, newest first, and the
/// cursor of the next page.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LaunchHistory {
    pub conversations: Vec<Conversation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// A slash command a session offers (`commands.list`, docs/spec/05-protocol.md#commands-list).
/// `kind`, `source`, `run` and `why` are open sets: a value a device doesn't know is shown
/// as it is, and an unknown `run` is taken as `none`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SlashCommand {
    /// Without the slash (or Codex's `$`), as typed: `hello`, `sub:deep`, `compact`.
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// What its arguments are, as its author wrote it: `<name>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// `custom` (commands, skills) or `builtin`.
    pub kind: String,
    /// Where a custom one comes from: `user`, `project`, `plugin:<name>`, `synced`, and for
    /// Codex `repo`, `system`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// How it runs from a device: `agent` (`prompt.send` with `command`), `daemon`
    /// (`session.command`), `settings` (`launch.settings`), `new_session` (end the session,
    /// launch another in its place) or `none`.
    pub run: String,
    /// When `run` is `none`: why, `launched_only` or `user_only`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// The `data` of a `commands.list` result.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommandsList {
    pub commands: Vec<SlashCommand>,
    /// When the list was read from the agent, ms since the Unix epoch.
    pub fresh_at: i64,
}

/// The slash command an instruction runs (`prompt.send`, `message.user`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PromptCommand {
    /// As in `commands.list`.
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub args: String,
}

impl PromptCommand {
    /// What a session of `agent` gets for it: `/name args` (Claude Code) or `$name args`
    /// (a Codex skill). A device sends it as the instruction's `text` too, which a daemon
    /// that doesn't know `command` delivers as it is.
    pub fn text(&self, agent: Agent) -> String {
        let sigil = match agent {
            Agent::Claude => '/',
            Agent::Codex => '$',
        };
        let args = self.args.trim();
        if args.is_empty() {
            format!("{sigil}{}", self.name)
        } else {
            format!("{sigil}{} {args}", self.name)
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LaunchState {
    Starting,
    Bound,
    Failed,
    Cancelled,
    Ended,
}

impl LaunchState {
    pub fn as_str(self) -> &'static str {
        match self {
            LaunchState::Starting => "starting",
            LaunchState::Bound => "bound",
            LaunchState::Failed => "failed",
            LaunchState::Cancelled => "cancelled",
            LaunchState::Ended => "ended",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "starting" => LaunchState::Starting,
            "bound" => LaunchState::Bound,
            "failed" => LaunchState::Failed,
            "cancelled" => LaunchState::Cancelled,
            "ended" => LaunchState::Ended,
            _ => return None,
        })
    }
}

/// A launch as devices see it (`launch.updated`, `welcome.launches`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LaunchInfo {
    pub launch: String,
    pub agent: Agent,
    pub path: String,
    pub worktree: bool,
    pub state: LaunchState,
    /// The name of the device that asked for it.
    pub device: String,
    /// Once bound: the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// What `reason` says, by code (`text::Text`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attach_hint: Option<String>,
    /// The `command_id` of the `launch.start` that asked for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_id: Option<String>,
    /// The settings it was started with, or changed to since.
    #[serde(default, skip_serializing_if = "LaunchSettings::is_default")]
    pub settings: LaunchSettings,
}

/// An image or a video the daemon stores: a device's upload or the agent's image
/// (docs/spec/05-protocol.md#attachments).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AttachmentRef {
    pub id: String,
    pub mime: String,
    pub bytes: u64,
    pub width: u32,
    pub height: u32,
    /// A JPEG preview, base64.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumb: Option<String>,
    /// A video: how long it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seconds: Option<u32>,
}

/// A file on the Mac that a reply names: a page or an image
/// (docs/spec/05-protocol.md#files-a-reply-names).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileRef {
    /// Absolute.
    pub path: String,
    pub mime: String,
    /// Its size when the reply was written.
    pub bytes: u64,
}

/// One entry of a session's event log.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Event {
    /// Session id, or `""` for host-wide events.
    pub s: String,
    pub seq: i64,
    /// Daemon time, ms since the Unix epoch.
    pub at: i64,
    #[serde(flatten)]
    pub body: EventBody,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind")]
pub enum EventBody {
    #[serde(rename = "session.updated")]
    SessionUpdated(SessionSummary),
    #[serde(rename = "session.connected")]
    SessionConnected {
        by: Origin,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_prompt: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_reply: Option<String>,
    },
    #[serde(rename = "session.disconnected")]
    SessionDisconnected {
        by: Origin,
        reason: String,
        /// What `reason` says, by code (`text::Text`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<Value>,
    },
    #[serde(rename = "message.user")]
    MessageUser {
        origin: Origin,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device: Option<String>,
        /// A device's instruction: the `command_id` of its `prompt.send` (or `launch.start`),
        /// which its `prompt.state` events name too.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command_id: Option<String>,
        text: String,
        /// Images sent with a device's instruction.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<AttachmentRef>,
        /// The slash command a device's instruction runs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command: Option<PromptCommand>,
    },
    #[serde(rename = "message.assistant")]
    MessageAssistant {
        #[serde(rename = "final")]
        is_final: bool,
        markdown: String,
        /// The pages and images on the Mac that the text names, which a device can open.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<FileRef>,
    },
    #[serde(rename = "tool.started")]
    ToolStarted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_use_id: Option<String>,
        name: String,
        summary: String,
        input: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diff: Option<String>,
        /// As `approval.requested`'s.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diff_detail: Option<Value>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        subagent: bool,
    },
    #[serde(rename = "tool.finished")]
    ToolFinished {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_use_id: Option<String>,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        excerpt: Option<String>,
        /// An image the tool read or returned.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        image: Option<AttachmentRef>,
        /// How it went isn't known: a call at the Mac whose result was never read. `ok` is
        /// false then.
        #[serde(default, skip_serializing_if = "is_false")]
        lost: bool,
    },
    #[serde(rename = "approval.requested")]
    ApprovalRequested {
        n: i64,
        tool: String,
        summary: String,
        input: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diff: Option<String>,
        /// `diff` only stands for one not shown (too large, or not available), so what the
        /// tool changes isn't all shown.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        diff_partial: bool,
        /// When `diff` only stands for one not shown: what it says, as a text's detail
        /// (`diff_too_large`, `diff_unread` or `diff_unavailable`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diff_detail: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command: Option<String>,
        /// The directory the agent runs the tool in, when the hook says.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        options: Vec<Decision>,
        wait_until: i64,
        displayable: bool,
        /// The permission rules an `allow_session` decision adds for the session (Claude's
        /// suggestions), masked like `input`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_rules: Option<Value>,
        /// Masking changed `session_rules`: what Allow for this session adds isn't all
        /// shown.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        session_rules_partial: bool,
        /// SHA-256 of the canonical JSON of the masked `input` (with `session_rules`, and
        /// for a file edit the state of its files, of those), base64url: a decision bound
        /// to it applies only to what was shown.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        digest: Option<String>,
    },
    #[serde(rename = "approval.resolved")]
    ApprovalResolved {
        n: i64,
        decision: ApprovalResolution,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
    #[serde(rename = "turn.updated")]
    TurnUpdated {
        state: TurnState,
        #[serde(rename = "gen")]
        generation: i64,
        origin: Origin,
    },
    #[serde(rename = "prompt.state")]
    PromptState {
        command_id: String,
        state: PromptState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// What `reason` says, by code (`text::Text`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        position: Option<usize>,
        /// With the first `queued`: what the instruction says, so that a device that didn't
        /// send it, or was started again since, can show it, and send it again if it is
        /// dropped. Shortened as `message.user`'s is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        /// With `text`: it isn't all of what the agent gets, or not as it is (masked, or
        /// shortened), so it isn't to be sent again from here.
        #[serde(default, skip_serializing_if = "is_false")]
        partial: bool,
        /// With `text`: how many images go with it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        images: Option<usize>,
        /// With `text`: the slash command it runs, as in `message.user`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command: Option<PromptCommand>,
    },
    #[serde(rename = "notice")]
    Notice {
        level: NoticeLevel,
        code: String,
        text: String,
        /// The launch it is about (`launch.*` notices).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        launch: Option<String>,
        /// The `session.command` it is about (`command.failed`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command_id: Option<String>,
        /// What `text` says, by code (`text::Text`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<Value>,
    },
    /// What a built-in command the daemon ran says (`session.command`: `context`, `usage`,
    /// `diff`, `btw`, `review`).
    #[serde(rename = "command.output")]
    CommandOutput {
        /// The `command_id` of the `session.command`.
        command_id: String,
        name: String,
        /// The command's arguments as the device sent them (`/btw`'s question), when it
        /// had any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        args: Option<String>,
        /// Markdown, as the agent wrote it, or what `format` says.
        text: String,
        /// What `text` is: absent, Markdown; `diff`, a unified diff (`git diff`'s). An open
        /// set: a device shows one it doesn't know as plain text.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        format: Option<String>,
    },
    /// A question of a side chat (`side.ask`) was asked, answered or given up, or the side
    /// chat was cleared (docs/spec/05-protocol.md#side-chats).
    #[serde(rename = "side.updated")]
    SideUpdated {
        side: String,
        /// The `command_id` of the `side.ask` (or, `cleared`, of the `side.clear`).
        command_id: String,
        state: SideState,
        /// `asking`: what was asked.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        question: Option<String>,
        /// `answered`: the answer, Markdown.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answer: Option<String>,
        /// `failed`: why.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// What `reason` says, by code (`text::Text`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<Value>,
    },
    /// Host-wide: a launch changed state.
    #[serde(rename = "launch.updated")]
    LaunchUpdated(LaunchInfo),
    /// Stands in for an event too large to send, keeping its place in the sequence.
    #[serde(rename = "event.omitted")]
    Omitted {
        /// The kind of the event left out.
        original: String,
    },
}

impl EventBody {
    /// A `prompt.state` event.
    pub fn prompt_state(
        command_id: impl Into<String>,
        state: PromptState,
        reason: Option<Text>,
        position: Option<usize>,
    ) -> Self {
        let (reason, detail) = split(reason);
        Self::PromptState {
            command_id: command_id.into(),
            state,
            reason,
            detail,
            position,
            text: None,
            partial: false,
            images: None,
            command: None,
        }
    }

    /// The first `prompt.state` of an instruction, `queued` at `position`, with what it says
    /// (and whether that is only a part of it).
    pub fn prompt_queued(
        command_id: impl Into<String>,
        reason: Option<Text>,
        position: usize,
        (said, cut): (String, bool),
        images: usize,
        runs: Option<PromptCommand>,
    ) -> Self {
        let mut body = Self::prompt_state(command_id, PromptState::Queued, reason, Some(position));
        if let Self::PromptState {
            text,
            partial,
            images: count,
            command,
            ..
        } = &mut body
        {
            *text = Some(said);
            *partial = cut;
            *count = (images > 0).then_some(images);
            *command = runs;
        }
        body
    }

    /// A `notice` event.
    pub fn notice(level: NoticeLevel, code: &str, text: Text, launch: Option<String>) -> Self {
        let (text, detail) = text.into_parts();
        Self::Notice {
            level,
            code: code.to_owned(),
            text,
            launch,
            command_id: None,
            detail,
        }
    }

    /// The `command.failed` notice of `session.command` `command_id`.
    pub fn command_failed(command_id: &str, text: Text) -> Self {
        let (text, detail) = text.into_parts();
        Self::Notice {
            level: NoticeLevel::Warn,
            code: "command.failed".to_owned(),
            text,
            launch: None,
            command_id: Some(command_id.to_owned()),
            detail,
        }
    }

    /// A `session.disconnected` event.
    pub fn disconnected(by: Origin, reason: Text) -> Self {
        let (reason, detail) = reason.into_parts();
        Self::SessionDisconnected { by, reason, detail }
    }

    /// The `kind` the event is sent with.
    pub fn kind(&self) -> String {
        serde_json::to_value(self)
            .ok()
            .and_then(|v| v.get("kind").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Allow,
    AllowSession,
    Deny,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalResolution {
    Allow,
    AllowSession,
    Deny,
    /// The request went away without a decision (turn ended, session closed, restart).
    Expired,
    /// Decided at the PC after it was handed back to the terminal.
    Pc,
    /// No longer answerable from devices (timeout, rc off); the PC decides now.
    HandedBack,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PromptState {
    Queued,
    /// Handed to Codex's `Stop` hook; `delivered` follows once Codex continues with it.
    Sent,
    Delivered,
    Discarded,
    Rejected,
    /// Handed to the hook, but no sign yet that the agent received it.
    Unknown,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NoticeLevel {
    Info,
    Warn,
    Error,
}

/// A command from a device. `command_id` stays the same on every retry.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Command {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub command_id: String,
    /// Device clock when the user acted, ms since the Unix epoch.
    pub sent_at: i64,
    #[serde(flatten)]
    pub op: CommandOp,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "op")]
pub enum CommandOp {
    #[serde(rename = "prompt.send")]
    PromptSend {
        s: String,
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<String>,
        /// The rc epoch the reply was written in. Required in sealed messages.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        epoch: Option<i64>,
        /// The event the reply answers. Required in sealed messages.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after_seq: Option<i64>,
        /// A slash command the agent runs (`run: agent` in `commands.list`): the daemon
        /// writes what is delivered from it, and `text` is what an older daemon delivers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command: Option<PromptCommand>,
    },
    /// Takes instruction `prompt` out of the queue of session `s`, if it still waits there.
    #[serde(rename = "prompt.cancel")]
    PromptCancel {
        s: String,
        /// The `command_id` of its `prompt.send` (or `launch.start`).
        prompt: String,
    },
    #[serde(rename = "approval.decide")]
    ApprovalDecide {
        s: String,
        n: i64,
        decision: Decision,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// The digest from `approval.requested`. Required in sealed messages.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        digest: Option<String>,
    },
    #[serde(rename = "turn.stop")]
    TurnStop {
        s: String,
        /// Only if this turn is still the current one. Required in sealed messages.
        #[serde(rename = "gen", default, skip_serializing_if = "Option::is_none")]
        generation: Option<i64>,
    },
    #[serde(rename = "session.rc_off")]
    SessionRcOff { s: String },
    #[serde(rename = "session.rename")]
    SessionRename { s: String, label: String },
    /// Takes a disconnected session (rc off, with no launch of it still running and no stop
    /// under way) off the list: closed as its `SessionEnd` would close it, a turn it still
    /// shows included, with nothing stopped.
    #[serde(rename = "session.close")]
    SessionClose { s: String },
    /// Hands a launched Claude Code session to the Mac: the daemon gives its process up once
    /// the turn under way ends, or at once with `interrupt` (the turn is stopped first).
    /// Channels only (docs/spec/05-protocol.md#sessionrelease).
    #[serde(rename = "session.release")]
    SessionRelease {
        s: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        interrupt: bool,
    },
    /// Goes on from the device with a Claude Code conversation a terminal at the Mac has open:
    /// the daemon closes it there, if it is still the process `hold` names. Channels only
    /// (docs/spec/05-protocol.md#sessiontake_over).
    #[serde(rename = "session.take_over")]
    SessionTakeOver {
        s: String,
        hold: String,
        /// Also while it works there: what runs is stopped.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        interrupt: bool,
        /// While it works there: once it is done. `false` takes that back.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        when_idle: Option<bool>,
    },
    /// Takes a launched session's Codex thread out of the archive, for the session to go on
    /// (docs/spec/05-protocol.md#sessionunarchive). Channels only.
    #[serde(rename = "session.unarchive")]
    SessionUnarchive { s: String },
    /// Ends a launched session (`s`) or a launch (`launch`).
    #[serde(rename = "session.end")]
    SessionEnd {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        s: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        launch: Option<String>,
    },
    #[serde(rename = "launch.candidates")]
    LaunchCandidates {
        agent: Agent,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        query: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<String>,
    },
    /// The models the agent's catalog offers (an empty list when there is none).
    #[serde(rename = "launch.models")]
    LaunchModels { agent: Agent },
    /// What the agent runs with in a directory when nothing is chosen.
    #[serde(rename = "launch.defaults")]
    LaunchDefaults {
        agent: Agent,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    #[serde(rename = "launch.start")]
    LaunchStart {
        agent: Agent,
        path: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        worktree: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<String>,
        /// The agent's model, effort and (Claude Code) permission mode; each one left out
        /// is the agent's default.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<String>,
        /// The agent's id of a conversation to continue (a Claude Code session id, a Codex
        /// thread id) instead of starting a new one (docs/spec/05-protocol.md#launchstart).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resume: Option<String>,
        /// With `resume`, for a conversation a terminal at the Mac has open: closes it there
        /// first. A daemon that doesn't know it refuses to resume one that is open.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        take_over: Option<TakeOver>,
        /// With `resume`, Codex: goes on in a copy of the conversation, a new one with what was
        /// said so far, and leaves the original as it is. Offered only where the daemon says
        /// so (`AtMac::copy`): one that doesn't know it would resume the original.
        #[serde(default, skip_serializing_if = "is_false")]
        copy: bool,
        /// With `resume`, Claude Code: when something at the Mac has the conversation, opens it
        /// as it is there, to be read, and closes nothing. A daemon that doesn't know it
        /// refuses to resume one that is open.
        #[serde(default, skip_serializing_if = "is_false")]
        read: bool,
    },
    /// The agent's past conversations in a candidate directory, newest first
    /// (docs/spec/05-protocol.md#launchhistory).
    #[serde(rename = "launch.history")]
    LaunchHistory {
        agent: Agent,
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<String>,
    },
    /// Changes the settings of a session launched from a device, while it is idle: all
    /// of them, each one left out being the agent's default.
    #[serde(rename = "launch.settings")]
    LaunchSettings {
        s: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<String>,
        /// Settings (`model`, `effort`, `mode`) this command doesn't mean to change: the session
        /// keeps the one it has, whatever is given for it, which is for a daemon that doesn't
        /// know this field. Other names are ignored.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        keep: Vec<String>,
    },
    /// Starts or resumes an upload.
    #[serde(rename = "attach.begin")]
    AttachBegin {
        mime: String,
        bytes: u64,
        sha256: String,
    },
    /// Part of an upload: `data` (base64) from `offset`.
    #[serde(rename = "attach.chunk")]
    AttachChunk {
        attachment_id: String,
        offset: u64,
        data: String,
    },
    #[serde(rename = "attach.end")]
    AttachEnd { attachment_id: String },
    /// Drops an upload of the device's own that isn't used yet.
    #[serde(rename = "attach.discard")]
    AttachDiscard { attachment_id: String },
    /// Part of an attachment, from `offset`.
    #[serde(rename = "attach.get")]
    AttachGet {
        attachment_id: String,
        #[serde(default)]
        offset: u64,
    },
    /// Part of a file that event `seq` of session `s` names (`message.assistant.files`), from
    /// `offset`; with `asset`, of a file its page needs, by its path from the page's directory.
    #[serde(rename = "file.get")]
    FileGet {
        s: String,
        seq: i64,
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        asset: Option<String>,
        #[serde(default)]
        offset: u64,
    },
    /// The slash commands session `s` offers.
    #[serde(rename = "commands.list")]
    CommandsList { s: String },
    /// Runs a built-in command the daemon carries out (`run: daemon`): `context`, `usage`,
    /// `compact`.
    #[serde(rename = "session.command")]
    SessionCommand {
        s: String,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        args: Option<String>,
    },
    /// Asks `text` in side chat `side` of session `s` (an id the device makes): answered
    /// from the conversation, which never sees it. `side.updated` says how it stands.
    #[serde(rename = "side.ask")]
    SideAsk {
        s: String,
        side: String,
        text: String,
    },
    /// Gives up question `asked` of side chat `side`, if it is still under way.
    #[serde(rename = "side.cancel")]
    SideCancel {
        s: String,
        side: String,
        /// The `command_id` of its `side.ask`.
        asked: String,
    },
    /// Forgets side chat `side`.
    #[serde(rename = "side.clear")]
    SideClear { s: String, side: String },
    /// What runs in the background of session `s`, what is scheduled in it, and what ended last.
    #[serde(rename = "tasks.list")]
    TasksList { s: String },
    /// The end of what task `task` wrote, running or ended.
    #[serde(rename = "task.output")]
    TaskOutput { s: String, task: String },
    /// What subagent `task` was told, did and said: the latest of it, only what comes after item
    /// `after`, or what comes before item `before`.
    #[serde(rename = "task.log")]
    TaskLog {
        s: String,
        task: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<String>,
    },
    /// Ends task `task`; without one, all that run and are the session's.
    #[serde(rename = "task.stop")]
    TaskStop {
        s: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<String>,
        /// Also if it was started at the Mac, or may have been.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        mac: bool,
    },
    /// Cancels schedule `task`, as its `cancel` says.
    #[serde(rename = "schedule.cancel")]
    ScheduleCancel { s: String, task: String },
    /// Words for speech recognition, for a session or a launch candidate.
    #[serde(rename = "vocab.get")]
    VocabGet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        s: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    /// How much of the Mac's CPU, memory and disk is in use.
    #[serde(rename = "host.usage")]
    HostUsage {},
    /// Which notifications the device wants from this Mac, and where they go. It replaces what
    /// the device said before (docs/spec/05-protocol.md#notifyset).
    #[serde(rename = "notify.set")]
    NotifySet {
        /// `answer` and `done`; one the daemon doesn't know is ignored.
        on: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        address: Option<signed::Signed>,
        /// The device's notification key, base64url of the SEC1 point.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        hubs: Vec<NotifyHub>,
    },
}

/// How a Mac reaches a hub that passes its notifications on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotifyHub {
    /// The hub's host signing key, as the address names it.
    pub host: String,
    /// The hub's box key.
    #[serde(rename = "box")]
    pub box_key: String,
    /// `ip:port` on its local network.
    pub addrs: Vec<String>,
}

impl CommandOp {
    /// Every `op` this build knows. A command with another one is a newer app's: the daemon
    /// answers it `unsupported` (docs/spec/05-protocol.md#versions-and-compatibility).
    pub const NAMES: &'static [&'static str] = &[
        "prompt.send",
        "prompt.cancel",
        "approval.decide",
        "turn.stop",
        "session.rc_off",
        "session.rename",
        "session.close",
        "session.release",
        "session.take_over",
        "session.unarchive",
        "session.end",
        "launch.candidates",
        "launch.models",
        "launch.defaults",
        "launch.start",
        "launch.history",
        "launch.settings",
        "attach.begin",
        "attach.chunk",
        "attach.end",
        "attach.discard",
        "attach.get",
        "file.get",
        "commands.list",
        "session.command",
        "side.ask",
        "side.cancel",
        "side.clear",
        "tasks.list",
        "task.output",
        "task.log",
        "task.stop",
        "schedule.cancel",
        "vocab.get",
        "host.usage",
        "notify.set",
    ];

    pub fn is_known(op: &str) -> bool {
        Self::NAMES.contains(&op)
    }
}

/// The result code of a command whose `op` the daemon doesn't know.
pub const CODE_UNSUPPORTED: &str = "unsupported";

/// The message types a device sends that this build knows. Others are a newer app's, and
/// are ignored.
pub const CLIENT_TYPES: &[&str] = &["hello", "cmd", "unpaired", "unpaired.ack"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CommandResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub command_id: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// What `message` says, by code (`text::Text`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// A text's English and its detail, as two fields.
fn split(text: Option<Text>) -> (Option<String>, Option<Value>) {
    match text.map(Text::into_parts) {
        Some((english, detail)) => (Some(english), detail),
        None => (None, None),
    }
}

impl CommandResult {
    pub fn ok(command_id: &str, message: Option<Text>) -> Self {
        let (message, detail) = split(message);
        Self {
            id: None,
            command_id: command_id.to_owned(),
            ok: true,
            code: None,
            message,
            detail,
            data: None,
        }
    }

    pub fn err(command_id: &str, code: &str, message: Text) -> Self {
        let (message, detail) = split(Some(message));
        Self {
            id: None,
            command_id: command_id.to_owned(),
            ok: false,
            code: Some(code.to_owned()),
            message,
            detail,
            data: None,
        }
    }

    /// Replaces `message`, with its detail.
    pub fn set_message(&mut self, message: Text) {
        (self.message, self.detail) = split(Some(message));
    }

    /// `message` with its detail.
    pub fn text(&self) -> Option<Text> {
        self.message
            .as_ref()
            .map(|m| Text::from_parts(m.clone(), self.detail.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn event_is_flat_with_kind() {
        let ev = Event {
            s: "claude:abc".into(),
            seq: 3,
            at: 10,
            body: EventBody::MessageAssistant {
                is_final: true,
                markdown: "done".into(),
                files: vec![],
            },
        };
        let v = serde_json::to_value(ServerMessage::Event(ev.clone())).unwrap();
        assert_eq!(
            v,
            json!({"t":"event","s":"claude:abc","seq":3,"at":10,"kind":"message.assistant","final":true,"markdown":"done"})
        );
        let back: ServerMessage = serde_json::from_value(v).unwrap();
        assert_eq!(back, ServerMessage::Event(ev));
    }

    #[test]
    fn command_round_trip() {
        let raw = json!({"t":"cmd","id":"1","command_id":"c1","sent_at":5,"op":"approval.decide","s":"claude:x","n":2,"decision":"allow_session"});
        let msg: ClientMessage = serde_json::from_value(raw.clone()).unwrap();
        match &msg {
            ClientMessage::Cmd(Command {
                op: CommandOp::ApprovalDecide { n, decision, .. },
                ..
            }) => {
                assert_eq!(*n, 2);
                assert_eq!(*decision, Decision::AllowSession);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(serde_json::to_value(&msg).unwrap(), raw);
    }

    #[test]
    fn every_op_is_named() {
        // Serde lists the variants it expects for an unknown one.
        let err = serde_json::from_value::<CommandOp>(json!({"op": "zz.unknown"}))
            .unwrap_err()
            .to_string();
        let (_, expected) = err.split_once("expected one of ").expect(&err);
        let mut known: Vec<&str> = expected
            .split(", ")
            .map(|name| name.trim_matches(|c: char| c == '`' || c.is_whitespace()))
            .map(|name| name.split('`').next().unwrap_or(name))
            .collect();
        let mut names = CommandOp::NAMES.to_vec();
        known.sort_unstable();
        names.sort_unstable();
        assert_eq!(known, names);
        assert!(!CommandOp::is_known("zz.unknown"));
    }

    #[test]
    fn unknown_fields_are_ignored() {
        let msg: ClientMessage = serde_json::from_value(json!({"t": "hello",
            "app": {"version": "9", "flavor": "x"}, "clock": 1, "rev": 2, "min_rev": 1,
            "brand_new": {"a": 1}}))
        .unwrap();
        let ClientMessage::Hello(h) = msg else {
            panic!()
        };
        assert_eq!(h.revisions().read(), (2, 1));
        let cmd: ClientMessage = serde_json::from_value(json!({"t": "cmd", "command_id": "c",
            "sent_at": 1, "op": "turn.stop", "s": "claude:x", "brand_new": true}))
        .unwrap();
        assert!(matches!(
            cmd,
            ClientMessage::Cmd(Command {
                op: CommandOp::TurnStop { .. },
                ..
            })
        ));
    }

    #[test]
    fn a_refusal_names_the_side_that_is_too_old() {
        assert_eq!(Refused::of(Fit::Speaks(1)), None);
        let old = Refused::of(Fit::PeerTooOld).unwrap();
        assert_eq!(old.code, "outdated");
        assert_eq!(old.detail, Some(json!({"code": "app_too_old"})));
        let new = Refused::of(Fit::PeerTooNew).unwrap();
        assert_eq!(new.detail, Some(json!({"code": "mac_too_old"})));
        let v = serde_json::to_value(ServerMessage::Refused(new)).unwrap();
        assert_eq!(v["t"], "refused");
        assert_eq!(
            (v["rev"].clone(), v["min_rev"].clone()),
            (json!(1), json!(1))
        );
    }

    #[test]
    fn hello_defaults() {
        let msg: ClientMessage =
            serde_json::from_value(json!({"t":"hello","app":{"version":"dev"},"clock":1})).unwrap();
        let ClientMessage::Hello(h) = msg else {
            panic!()
        };
        assert!(h.resume.sessions.is_empty());
    }
}
