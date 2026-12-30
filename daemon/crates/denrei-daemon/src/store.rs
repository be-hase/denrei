//! SQLite persistence. The in-memory state in [`crate::engine`] is authoritative while the
//! daemon runs; the store makes it survive a restart. Each engine operation is written in
//! one transaction together with the events it emitted.

use std::path::Path;

use anyhow::Context;
use denrei_proto::{Agent, Event, Origin, SessionStatus, Surface, TaskInfo, TaskOutput, TurnState};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Serialize, de::DeserializeOwned};

const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/0001_init.sql"),
    include_str!("../migrations/0002_devices.sql"),
    include_str!("../migrations/0003_push.sql"),
    include_str!("../migrations/0004_discovery_epoch.sql"),
    include_str!("../migrations/0005_push_prefs.sql"),
    include_str!("../migrations/0006_alert_shown.sql"),
    include_str!("../migrations/0007_handoffs.sql"),
    include_str!("../migrations/0008_launches.sql"),
    include_str!("../migrations/0009_launch_stops.sql"),
    include_str!("../migrations/0010_launch_secrets.sql"),
    include_str!("../migrations/0011_attachments.sql"),
    include_str!("../migrations/0012_attachments_shown.sql"),
    include_str!("../migrations/0013_command_owner.sql"),
    include_str!("../migrations/0014_live_activities.sql"),
    include_str!("../migrations/0015_live_activity_ends.sql"),
    include_str!("../migrations/0016_stops.sql"),
    include_str!("../migrations/0017_signal_ids.sql"),
    include_str!("../migrations/0018_unpair_notices.sql"),
    include_str!("../migrations/0019_launch_settings.sql"),
    include_str!("../migrations/0020_launch_reason_detail.sql"),
    include_str!("../migrations/0021_outdated_devices.sql"),
    include_str!("../migrations/0022_relay.sql"),
    include_str!("../migrations/0023_launch_wakes.sql"),
    include_str!("../migrations/0024_prompt_commands.sql"),
    include_str!("../migrations/0025_restart_stops.sql"),
    include_str!("../migrations/0026_launch_mode_unknown.sql"),
    include_str!("../migrations/0027_titles_and_resumes.sql"),
    include_str!("../migrations/0028_owned_launches.sql"),
    include_str!("../migrations/0029_owned_started.sql"),
    include_str!("../migrations/0030_launch_dirs.sql"),
    include_str!("../migrations/0031_codex_turns.sql"),
    include_str!("../migrations/0032_codex_sent.sql"),
    include_str!("../migrations/0033_transcript_file.sql"),
    include_str!("../migrations/0034_transcript_echoes.sql"),
    include_str!("../migrations/0035_transcript_open_reply.sql"),
    include_str!("../migrations/0036_codex_open.sql"),
    include_str!("../migrations/0037_codex_work.sql"),
    include_str!("../migrations/0040_tasks.sql"),
    include_str!("../migrations/0041_unread_conversations.sql"),
    include_str!("../migrations/0042_open_modes.sql"),
    include_str!("../migrations/0043_notify.sql"),
    include_str!("../migrations/0044_aside.sql"),
    include_str!("../migrations/0045_videos.sql"),
];

/// The last diffs of a session's tools; its terms are those of the index `events_diffs`.
const DIFFS_SQL: &str = "SELECT body_json FROM events WHERE session_id = ?1
     AND kind = 'tool.started' AND body_json LIKE '%\"diff\"%' ORDER BY seq DESC LIMIT ?2";

/// The index of migration 0012, which adds `attachments.shown`.
const SHOWN_MIGRATION: usize = 11;
/// The index of the migration that adds `launches.codex_sent`, which a build of the
/// daemon added with its schema 31 already: one it is there in is taken as applied.
const CODEX_SENT_MIGRATION: usize = 31;
/// Marks the attachments that stored events name: an id string in an object of a
/// `message.user`'s `attachments` array, or a `tool.finished`'s `image.id`. Anything else
/// (an event that isn't JSON, other shapes) names none. CASE is evaluated lazily, so the
/// JSON functions only see what the earlier checks let through.
const SHOWN_BACKFILL: &str = "UPDATE attachments SET shown = 1 WHERE kind = 'agent'
   OR EXISTS (SELECT 1 FROM events e,
                json_each(COALESCE(CASE WHEN json_valid(e.body_json) THEN
                            CASE WHEN json_type(e.body_json, '$.attachments') = 'array'
                                 THEN e.body_json END END,
                          '{\"attachments\": []}'), '$.attachments') j
              WHERE e.session_id = attachments.session_id AND e.kind = 'message.user'
                AND CASE WHEN j.type = 'object' THEN
                      CASE WHEN json_type(j.value, '$.id') = 'text'
                           THEN json_extract(j.value, '$.id') END END = attachments.id)
   OR EXISTS (SELECT 1 FROM events e
              WHERE e.session_id = attachments.session_id AND e.kind = 'tool.finished'
                AND CASE WHEN json_valid(e.body_json) THEN
                      CASE WHEN json_type(e.body_json, '$.image.id') = 'text'
                           THEN json_extract(e.body_json, '$.image.id') END END
                    = attachments.id)";

fn has_column(conn: &rusqlite::Connection, table: &str, column: &str) -> rusqlite::Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let names = stmt.query_map([], |r| r.get::<_, String>(1))?;
    for name in names {
        if name? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `meta` key of [`Store::session_floor`].
const SESSION_FLOOR: &str = "session_floor";

/// A paired device.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DeviceRec {
    pub id: String,
    pub name: String,
    pub model: String,
    pub sign_key: Vec<u8>,
    pub box_key: Vec<u8>,
    pub added_at: i64,
    pub revoked_at: Option<i64>,
    pub last_seen_at: Option<i64>,
}

/// Persisted part of a session.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionRec {
    pub id: String,
    pub agent: Agent,
    pub agent_session_id: String,
    pub cwd: String,
    pub label: Option<String>,
    pub surface: Surface,
    pub status: SessionStatus,
    pub rc: bool,
    pub rc_epoch: i64,
    pub rc_epoch_at: i64,
    pub synced: bool,
    pub turn: TurnState,
    pub turn_gen: i64,
    pub turn_origin: Option<Origin>,
    /// No turn runs: the one shown as awaiting approval only stands for what background
    /// subagents ask for (`Engine::aside_turn`).
    pub aside: bool,
    pub delivery_command_id: Option<String>,
    pub stop_requested: bool,
    pub approval_seq: i64,
    pub created_by: Origin,
    pub created_at: i64,
    pub last_active_at: i64,
    pub closed_at: Option<i64>,
    pub last_seq: i64,
    pub transcript_path: Option<String>,
    pub transcript_offset: u64,
    /// The place `transcript_offset` is, when known: the file by its identity and the bytes
    /// before it (`dev:ino:fp`, or `dev:ino` as stored before).
    pub transcript_file: Option<String>,
    /// The keys of the instructions delivered to the agent that the cursor may not have
    /// passed yet (`transcript::prompt_key`), oldest first.
    pub transcript_echoes: Vec<u64>,
    /// The offset at which a reply at the Mac goes on whose prompt was mirrored, while the
    /// cursor is there: a catch-up from it shows the rest of the reply.
    pub transcript_reply_at: Option<u64>,
    /// The agent's own title for the session (Claude Code's session title, or the launch's
    /// own), shown when the user hasn't renamed it (`label`).
    pub title: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptRowState {
    Queued,
    Delivered,
    Discarded,
    Rejected,
}

impl PromptRowState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Delivered => "delivered",
            Self::Discarded => "discarded",
            Self::Rejected => "rejected",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PromptRec {
    pub command_id: String,
    pub session_id: String,
    pub device_id: String,
    pub text: String,
    pub attachments: Vec<String>,
    pub sent_at: i64,
    pub received_at: i64,
    pub state: PromptRowState,
    /// Who sent it: a paired device's id, or `local:<name>`.
    pub owner: String,
    /// The slash command it runs (`prompt.send` with `command`); `text` is what it delivers.
    pub command: Option<denrei_proto::PromptCommand>,
}

#[derive(Debug, Clone)]
pub struct ApprovalRec {
    pub session_id: String,
    pub seq: i64,
    pub turn_gen: i64,
    pub tool_use_id: Option<String>,
    pub tool_name: String,
    pub input_json: String,
    pub suggestions: Option<String>,
    /// pending | allowed | denied | expired
    pub status: &'static str,
    pub device_open: bool,
    pub decided_by: Option<String>,
    pub decision: Option<String>,
    pub reason: Option<String>,
    pub expires_at: i64,
}

/// A launch from a device (docs/spec/02-agent-adapters.md#launching-sessions-from-a-device).
#[derive(Debug, Clone, PartialEq)]
pub struct LaunchRec {
    pub id: String,
    pub device_id: String,
    pub device_name: String,
    pub command_id: String,
    pub agent: Agent,
    pub path: String,
    pub cwd: String,
    pub worktree: bool,
    pub prompt: String,
    pub sent_at: i64,
    pub state: denrei_proto::LaunchState,
    pub reason: Option<denrei_proto::Text>,
    pub short_id: Option<String>,
    pub session_id: Option<String>,
    /// Claude Code: the daemon's process, by pid, start time and executable (all set, or
    /// none).
    pub exec_pid: Option<i64>,
    pub exec_start: Option<String>,
    pub exec_path: Option<String>,
    /// What was started is to be stopped; cleared once it was, or couldn't be. A Codex
    /// launch still bound with it is being ended (`Engine::codex_end`): `reason` is then the
    /// one its session ends with.
    pub stop_pending: bool,
    /// Unused: launches have no marker, so it is empty.
    pub secret: String,
    /// The attachments of its prompt, by id.
    pub attachments: Vec<String>,
    /// The model, effort and mode it runs with (as chosen at launch or changed since).
    pub settings: denrei_proto::LaunchSettings,
    /// Not set: a column the launch keeps, shown to devices as `launch.restarting`.
    pub restarting: bool,
    /// While `restarting`, why.
    pub restart_reason: Option<String>,
    /// Unused (false).
    pub settings_pending: bool,
    /// Unused: the settings a launch had before its latest change.
    pub prev_settings: denrei_proto::LaunchSettings,
    /// Unused (false): a change of the permission mode whose answer never came.
    pub mode_unknown: bool,
    /// It continues a conversation: the agent's id of it (`launch.start` `resume`).
    pub resume: Option<String>,
    /// The daemon runs the conversation: Claude Code in a process of its own, Codex as a
    /// client of its thread on the resident app-server
    /// (docs/spec/02-agent-adapters.md#launching-sessions-from-a-device). A bound launch
    /// without it is one a daemon of an earlier version ran as a background session or with
    /// `codex exec`; it is ended at start.
    pub owned: bool,
    /// Owned: Claude Code has begun the conversation (a process reported a turn), so a later
    /// process resumes it; Codex: the daemon has opened the thread, so a later open doesn't
    /// read it for a turn first.
    pub owned_started: bool,
    /// The directory its conversation runs in, once it is known: for a first start in a new
    /// worktree, the one that is made of.
    pub dir: Option<crate::launch::DirMark>,
    /// Codex: the turn the daemon last knew of, by Codex's id, with the session's turn
    /// generation it is and whose it is (`ours`, `mac`, `unsure`, `unknown`: not told yet).
    pub codex_turn: Option<(String, i64, String)>,
    /// Codex: the id of the instruction the daemon sent last, so a turn it began is told by
    /// its first message naming it (`clientId`), also after a restart.
    pub codex_sent: Option<String>,
    /// Codex: a turn has run in the thread (Codex has a rollout of it).
    pub turn_ran: bool,
    /// Codex: the daemon has the thread open, or last had it, and something the session
    /// started may run in it: not once it was let go of with nothing running, or its End was
    /// confirmed.
    pub codex_open: bool,
    /// Codex: a daemon that didn't look at what the thread ran let go of it: End asks Codex.
    pub codex_check: bool,
    /// Codex: what the thread's turns started that may outlive them.
    pub codex_work: Vec<CodexWork>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Whose a turn of a Codex thread is, and what it started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkOwner {
    /// The session's: an instruction of a device's began the turn.
    Ours,
    /// A terminal's at the Mac.
    Mac,
    /// Not told.
    Unsure,
}

/// A command or subagent a turn of a Codex thread started.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CodexWork {
    /// The command's item, or the subagent's thread. (A turn End couldn't tell whose it is
    /// stands by its own id.)
    pub id: String,
    /// The turn that started it.
    pub turn: String,
    pub owner: WorkOwner,
    #[serde(default)]
    pub agent: bool,
    /// Devices were told that it may be the Mac's, so End left it: the next End ends it.
    #[serde(default)]
    pub told: bool,
    /// The daemon didn't follow the thread for a time since it began: the Mac may have given the
    /// subagent work the daemon didn't hear of.
    #[serde(skip)]
    pub missed: bool,
}

/// How many ended tasks are kept per session.
pub const TASKS_KEPT: usize = 50;

/// A command or subagent that runs, or ran, beside a session's turns: what a device is shown of
/// it (masked), and the end of what it wrote, once that was read.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TaskRec {
    pub session_id: String,
    /// `schedule` never, and no `cancel`: a schedule isn't kept.
    pub info: TaskInfo,
    pub output: Option<TaskOutput>,
}

/// An image or a video the daemon stores (docs/spec/05-protocol.md#attachments).
#[derive(Debug, Clone, PartialEq)]
pub struct AttachmentRec {
    pub id: String,
    /// `upload` (from a device), `agent` (an image the agent read) or `sheet` (stills of a video).
    pub kind: String,
    pub device_id: Option<String>,
    pub session_id: Option<String>,
    pub launch_id: Option<String>,
    /// Its file's name in the attachments directory.
    pub file: String,
    pub mime: String,
    pub bytes: u64,
    pub sha256: String,
    pub received: u64,
    /// `uploading` or `ready`.
    pub state: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub thumb: Option<String>,
    pub source_sha256: Option<String>,
    pub created_at: i64,
    pub touched_at: i64,
    /// A session's events name it: paired devices may get it.
    pub shown: bool,
    /// A video: how long it is, and its sheets by id.
    pub seconds: Option<u32>,
    pub sheets: Vec<String>,
}

#[derive(Debug, Clone)]
pub enum StoreOp {
    Session(Box<SessionRec>),
    Launch(Box<LaunchRec>),
    Attachment(Box<AttachmentRec>),
    DeleteAttachment(String),
    Prompt(PromptRec),
    Approval(ApprovalRec),
    Event(Box<Event>),
    CommandSeen {
        command_id: String,
        /// The sender's name.
        device_id: String,
        /// Who sent it: a paired device's id, or `local:<name>`.
        owner: String,
        result_json: String,
    },
    /// A device revoked: its record and the metadata that changes with it (the discovery
    /// key); the results kept for its channels go.
    RevokeDevice {
        device: Box<DeviceRec>,
        meta: Vec<(String, String)>,
    },
    /// The latest stop `owner` sent to a session, by the device's clock (`sent_at`).
    Stop {
        session_id: String,
        owner: String,
        sent_at: i64,
    },
    /// A device's decision of approval `seq` is on its way to its driver (`true`), or that
    /// is over (`false`): taken, or corrected.
    Handoff {
        session_id: String,
        seq: i64,
        open: bool,
    },
    /// A background task as it is now; the oldest ended ones past `TASKS_KEPT` go.
    Task(Box<TaskRec>),
}

pub struct Store {
    conn: Connection,
}

fn enum_str<T: Serialize>(v: &T) -> String {
    match serde_json::to_value(v) {
        Ok(serde_json::Value::String(s)) => s,
        _ => String::new(),
    }
}

fn enum_from<T: DeserializeOwned>(s: &str) -> rusqlite::Result<T> {
    serde_json::from_value(serde_json::Value::String(s.to_owned())).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })
}

/// The schema version a database was migrated to.
fn schema_version(conn: &Connection) -> rusqlite::Result<usize> {
    Ok(conn
        .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?
        .max(0) as usize)
}

/// Refuses a schema newer than any this daemon knows.
fn check_schema(version: usize) -> anyhow::Result<()> {
    if version > MIGRATIONS.len() {
        anyhow::bail!(
            "the database is from a newer Denrei for Mac (schema {version}, this one reads up to {}); update Denrei for Mac",
            MIGRATIONS.len()
        );
    }
    Ok(())
}

impl Store {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        // The schema is read first through a read-only connection, which never checkpoints
        // the WAL into the file or removes it: a newer denrei's database stays as it was. A
        // file that can't be opened so (none yet) is left to the open below.
        if let Ok(probe) = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) {
            probe.busy_timeout(std::time::Duration::from_secs(5))?;
            if let Ok(version) = schema_version(&probe) {
                check_schema(version)?;
            }
        }
        let conn =
            Connection::open(path).with_context(|| format!("cannot open {}", path.display()))?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> anyhow::Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> anyhow::Result<Self> {
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        // A database a newer denrei migrated is left as it is: this one can't read it
        // (docs/spec/08-setup-and-operations.md#upgrades).
        let version = schema_version(&conn)?;
        check_schema(version)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(version) {
            let tx = conn.unchecked_transaction()?;
            if i == SHOWN_MIGRATION {
                if !has_column(&tx, "attachments", "shown")? {
                    tx.execute_batch(sql)?;
                }
                // Attachments that events already name.
                tx.execute_batch(SHOWN_BACKFILL)?;
            } else if i == CODEX_SENT_MIGRATION {
                if !has_column(&tx, "launches", "codex_sent")? {
                    tx.execute_batch(sql)?;
                }
            } else {
                tx.execute_batch(sql)?;
            }
            tx.pragma_update(None, "user_version", (i + 1) as i64)?;
            tx.commit()?;
        }
        Ok(Self { conn })
    }

    pub fn apply(&mut self, ops: &[StoreOp]) -> rusqlite::Result<()> {
        if ops.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        for op in ops {
            match op {
                StoreOp::Session(s) => upsert_session(&tx, s)?,
                StoreOp::Launch(l) => {
                    tx.execute(
                        "INSERT INTO launches (id, device_id, device_name, command_id, agent, path, cwd, worktree,
                           prompt, sent_at, state, reason, short_id, session_id, exec_pid, created_at, updated_at,
                           stop_pending, secret, exec_start, exec_path, attachments, model, effort, mode,
                           restarting, settings_pending, prev_model, prev_effort, prev_mode, reason_detail,
                           waking, restart_reason, restart_stopping, mode_unknown, resume, owned, owned_started,
                           dir_dev, dir_ino, dir_path, codex_turn, codex_turn_gen, codex_turn_owner, turn_ran,
                           codex_sent, codex_open, codex_check, codex_work)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18,
                           ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30, ?31, ?32, ?33, ?34, ?35, ?36,
                           ?37, ?38, ?39, ?40, ?41, ?42, ?43, ?44, ?45, ?46, ?47, ?48, ?49)
                         ON CONFLICT (id) DO UPDATE SET state = excluded.state, reason = excluded.reason,
                           reason_detail = excluded.reason_detail,
                           short_id = excluded.short_id, session_id = excluded.session_id,
                           exec_pid = excluded.exec_pid, updated_at = excluded.updated_at,
                           stop_pending = excluded.stop_pending, prompt = excluded.prompt,
                           exec_start = excluded.exec_start, exec_path = excluded.exec_path,
                           secret = excluded.secret, model = excluded.model, effort = excluded.effort,
                           mode = excluded.mode, restarting = excluded.restarting,
                           settings_pending = excluded.settings_pending, prev_model = excluded.prev_model,
                           prev_effort = excluded.prev_effort, prev_mode = excluded.prev_mode,
                           waking = excluded.waking, restart_reason = excluded.restart_reason,
                           restart_stopping = excluded.restart_stopping,
                           mode_unknown = excluded.mode_unknown, owned = excluded.owned,
                           owned_started = excluded.owned_started, dir_dev = excluded.dir_dev,
                           dir_ino = excluded.dir_ino, dir_path = excluded.dir_path,
                           codex_turn = excluded.codex_turn, codex_turn_gen = excluded.codex_turn_gen,
                           codex_turn_owner = excluded.codex_turn_owner, turn_ran = excluded.turn_ran,
                           codex_sent = excluded.codex_sent, codex_open = excluded.codex_open,
                           codex_check = excluded.codex_check, codex_work = excluded.codex_work",
                        params![
                            l.id,
                            l.device_id,
                            l.device_name,
                            l.command_id,
                            l.agent.as_str(),
                            l.path,
                            l.cwd,
                            l.worktree,
                            l.prompt,
                            l.sent_at,
                            l.state.as_str(),
                            l.reason.as_ref().map(|r| r.english()),
                            l.short_id,
                            l.session_id,
                            l.exec_pid,
                            l.created_at,
                            l.updated_at,
                            l.stop_pending,
                            l.secret,
                            l.exec_start,
                            l.exec_path,
                            serde_json::to_string(&l.attachments).unwrap_or_else(|_| "[]".into()),
                            l.settings.model,
                            l.settings.effort,
                            l.settings.mode,
                            l.restarting,
                            l.settings_pending,
                            l.prev_settings.model,
                            l.prev_settings.effort,
                            l.prev_settings.mode,
                            l.reason
                                .as_ref()
                                .and_then(|r| r.detail())
                                .map(serde_json::Value::to_string),
                            // `waking` and `restart_stopping`: no launch has them.
                            false,
                            l.restart_reason,
                            false,
                            l.mode_unknown,
                            l.resume,
                            l.owned,
                            l.owned_started,
                            // SQLite's integers are signed: the bits are kept.
                            l.dir.as_ref().map(|d| d.id.dev as i64),
                            l.dir.as_ref().map(|d| d.id.ino as i64),
                            l.dir.as_ref().map(|d| d.path.as_str()),
                            l.codex_turn.as_ref().map(|t| t.0.as_str()),
                            l.codex_turn.as_ref().map(|t| t.1),
                            l.codex_turn.as_ref().map(|t| t.2.as_str()),
                            l.turn_ran,
                            l.codex_sent,
                            l.codex_open,
                            l.codex_check,
                            serde_json::to_string(&l.codex_work).unwrap_or_else(|_| "[]".into())
                        ],
                    )?;
                }
                StoreOp::Attachment(a) => {
                    tx.execute(
                        "INSERT INTO attachments (id, kind, device_id, session_id, launch_id, file, mime, bytes,
                           sha256, received, state, width, height, thumb, source_sha256, created_at, touched_at, shown,
                           seconds, sheets)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18,
                           ?19, ?20)
                         ON CONFLICT (id) DO UPDATE SET session_id = excluded.session_id,
                           launch_id = excluded.launch_id, received = excluded.received,
                           state = excluded.state, width = excluded.width, height = excluded.height,
                           thumb = excluded.thumb, touched_at = excluded.touched_at, shown = excluded.shown,
                           seconds = excluded.seconds, sheets = excluded.sheets",
                        params![
                            a.id,
                            a.kind,
                            a.device_id,
                            a.session_id,
                            a.launch_id,
                            a.file,
                            a.mime,
                            a.bytes as i64,
                            a.sha256,
                            a.received as i64,
                            a.state,
                            a.width,
                            a.height,
                            a.thumb,
                            a.source_sha256,
                            a.created_at,
                            a.touched_at,
                            a.shown,
                            a.seconds,
                            serde_json::to_string(&a.sheets).unwrap_or_else(|_| "[]".into())
                        ],
                    )?;
                }
                StoreOp::DeleteAttachment(id) => {
                    tx.execute("DELETE FROM attachments WHERE id = ?1", [id])?;
                }
                StoreOp::Prompt(p) => {
                    tx.execute(
                        "INSERT INTO prompts (command_id, session_id, device_id, text, attachments, sent_at, received_at, state, command, owner)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                         ON CONFLICT (command_id) DO UPDATE SET state = excluded.state",
                        params![
                            p.command_id,
                            p.session_id,
                            p.device_id,
                            p.text,
                            serde_json::to_string(&p.attachments).unwrap_or_else(|_| "[]".into()),
                            p.sent_at,
                            p.received_at,
                            p.state.as_str(),
                            p.command
                                .as_ref()
                                .and_then(|c| serde_json::to_string(c).ok()),
                            p.owner,
                        ],
                    )?;
                }
                StoreOp::RevokeDevice { device, meta } => {
                    upsert_device(&tx, device)?;
                    let meta: Vec<(&str, &str)> =
                        meta.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
                    put_metas(&tx, &meta)?;
                    tx.execute(
                        "DELETE FROM sealed_results WHERE device_id = ?1",
                        [&device.id],
                    )?;
                    tx.execute(
                        "DELETE FROM outdated_devices WHERE device_id = ?1",
                        [&device.id],
                    )?;
                    tx.execute(
                        "DELETE FROM notify_settings WHERE device_id = ?1",
                        [&device.id],
                    )?;
                }
                StoreOp::Stop {
                    session_id,
                    owner,
                    sent_at,
                } => {
                    tx.execute(
                        "INSERT INTO stops (session_id, owner, sent_at) VALUES (?1, ?2, ?3)
                         ON CONFLICT (session_id, owner) DO UPDATE SET sent_at = excluded.sent_at",
                        params![session_id, owner, sent_at],
                    )?;
                }
                StoreOp::Handoff {
                    session_id,
                    seq,
                    open,
                } => {
                    if *open {
                        tx.execute(
                            "INSERT OR IGNORE INTO handoffs (session_id, seq) VALUES (?1, ?2)",
                            params![session_id, seq],
                        )?;
                    } else {
                        tx.execute(
                            "DELETE FROM handoffs WHERE session_id = ?1 AND seq = ?2",
                            params![session_id, seq],
                        )?;
                    }
                }
                StoreOp::Task(t) => put_task(&tx, t)?,
                StoreOp::Approval(a) => {
                    tx.execute(
                        "INSERT INTO approvals (session_id, seq, turn_gen, tool_use_id, tool_name, input_json, suggestions,
                           status, device_open, decided_by, decision, reason, expires_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                         ON CONFLICT (session_id, seq) DO UPDATE SET status = excluded.status,
                           device_open = excluded.device_open, decided_by = excluded.decided_by,
                           decision = excluded.decision, reason = excluded.reason, tool_use_id = excluded.tool_use_id",
                        params![
                            a.session_id,
                            a.seq,
                            a.turn_gen,
                            a.tool_use_id,
                            a.tool_name,
                            a.input_json,
                            a.suggestions,
                            a.status,
                            a.device_open,
                            a.decided_by,
                            a.decision,
                            a.reason,
                            a.expires_at
                        ],
                    )?;
                }
                StoreOp::Event(ev) => {
                    let body = serde_json::to_string(ev).unwrap_or_default();
                    let kind = serde_json::to_value(&ev.body)
                        .ok()
                        .and_then(|v| v.get("kind").and_then(|k| k.as_str()).map(str::to_owned))
                        .unwrap_or_default();
                    tx.execute(
                        "INSERT OR REPLACE INTO events (session_id, seq, kind, body_json, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![ev.s, ev.seq, kind, body, ev.at],
                    )?;
                }
                StoreOp::CommandSeen {
                    command_id,
                    device_id,
                    owner,
                    result_json,
                } => {
                    tx.execute(
                        "INSERT OR IGNORE INTO commands_seen (command_id, device_id, result_json, seen_at, owner) VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![command_id, device_id, result_json, crate::util::now_ms(), owner],
                    )?;
                }
            }
        }
        tx.commit()
    }

    pub fn load_sessions(&self) -> rusqlite::Result<Vec<SessionRec>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, agent, agent_session_id, cwd, label, surface, status, rc, rc_epoch, rc_epoch_at, synced,
                    turn_state, turn_gen, turn_origin, delivery_command_id, stop_requested,
                    approval_seq, created_by, created_at, last_active_at, closed_at, last_seq,
                    transcript_path, transcript_offset, title, transcript_file,
                    transcript_echoes, transcript_reply_at, aside
             FROM sessions",
        )?;
        let rows = stmt.query_map([], session_from_row)?;
        rows.collect()
    }

    pub fn load_launches(&self) -> rusqlite::Result<Vec<LaunchRec>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, device_id, device_name, command_id, agent, path, cwd, worktree, prompt, sent_at,
                    state, reason, short_id, session_id, exec_pid, created_at, updated_at, stop_pending,
                    secret, exec_start, exec_path, attachments, model, effort, mode, restarting,
                    settings_pending, prev_model, prev_effort, prev_mode, reason_detail, waking,
                    restart_reason, restart_stopping, mode_unknown, resume, owned, owned_started,
                    dir_dev, dir_ino, dir_path, codex_turn, codex_turn_gen, codex_turn_owner, turn_ran,
                    codex_sent, codex_open, codex_check, codex_work
             FROM launches ORDER BY created_at",
        )?;
        let rows = stmt.query_map([], |r| {
            let agent: String = r.get(4)?;
            let state: String = r.get(10)?;
            Ok(LaunchRec {
                id: r.get(0)?,
                device_id: r.get(1)?,
                device_name: r.get(2)?,
                command_id: r.get(3)?,
                agent: enum_from(&agent)?,
                path: r.get(5)?,
                cwd: r.get(6)?,
                worktree: r.get(7)?,
                prompt: r.get(8)?,
                sent_at: r.get(9)?,
                state: denrei_proto::LaunchState::parse(&state)
                    .unwrap_or(denrei_proto::LaunchState::Failed),
                reason: r.get::<_, Option<String>>(11)?.map(|english| {
                    let detail = r
                        .get::<_, Option<String>>(30)
                        .ok()
                        .flatten()
                        .and_then(|d| serde_json::from_str(&d).ok());
                    denrei_proto::Text::from_parts(english, detail)
                }),
                short_id: r.get(12)?,
                session_id: r.get(13)?,
                exec_pid: r.get(14)?,
                created_at: r.get(15)?,
                updated_at: r.get(16)?,
                stop_pending: r.get(17)?,
                secret: r.get(18)?,
                exec_start: r.get(19)?,
                exec_path: r.get(20)?,
                attachments: serde_json::from_str(&r.get::<_, String>(21)?).unwrap_or_default(),
                settings: denrei_proto::LaunchSettings {
                    model: r.get(22)?,
                    effort: r.get(23)?,
                    mode: r.get(24)?,
                },
                restarting: r.get(25)?,
                restart_reason: r.get(32)?,
                settings_pending: r.get(26)?,
                prev_settings: denrei_proto::LaunchSettings {
                    model: r.get(27)?,
                    effort: r.get(28)?,
                    mode: r.get(29)?,
                },
                mode_unknown: r.get(34)?,
                resume: r.get(35)?,
                owned: r.get(36)?,
                owned_started: r.get(37)?,
                dir: match (
                    r.get::<_, Option<i64>>(38)?,
                    r.get::<_, Option<i64>>(39)?,
                    r.get::<_, Option<String>>(40)?,
                ) {
                    (Some(dev), Some(ino), Some(path)) => Some(crate::launch::DirMark {
                        id: crate::launch::DirId {
                            dev: dev as u64,
                            ino: ino as u64,
                        },
                        path,
                    }),
                    _ => None,
                },
                codex_turn: match (
                    r.get::<_, Option<String>>(41)?,
                    r.get::<_, Option<i64>>(42)?,
                    r.get::<_, Option<String>>(43)?,
                ) {
                    (Some(id), Some(generation), Some(owner)) => Some((id, generation, owner)),
                    _ => None,
                },
                turn_ran: r.get(44)?,
                codex_sent: r.get(45)?,
                codex_open: r.get(46)?,
                codex_check: r.get(47)?,
                codex_work: serde_json::from_str(&r.get::<_, String>(48)?).unwrap_or_default(),
            })
        })?;
        rows.collect()
    }

    pub fn load_attachments(&self) -> rusqlite::Result<Vec<AttachmentRec>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, kind, device_id, session_id, launch_id, file, mime, bytes, sha256, received,
                    state, width, height, thumb, source_sha256, created_at, touched_at, shown,
                    seconds, sheets
             FROM attachments ORDER BY created_at, rowid",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(AttachmentRec {
                id: r.get(0)?,
                kind: r.get(1)?,
                device_id: r.get(2)?,
                session_id: r.get(3)?,
                launch_id: r.get(4)?,
                file: r.get(5)?,
                mime: r.get(6)?,
                bytes: r.get::<_, i64>(7)?.max(0) as u64,
                sha256: r.get(8)?,
                received: r.get::<_, i64>(9)?.max(0) as u64,
                state: r.get(10)?,
                width: r.get(11)?,
                height: r.get(12)?,
                thumb: r.get(13)?,
                source_sha256: r.get(14)?,
                created_at: r.get(15)?,
                touched_at: r.get(16)?,
                shown: r.get(17)?,
                seconds: r.get(18)?,
                sheets: serde_json::from_str(&r.get::<_, String>(19)?).unwrap_or_default(),
            })
        })?;
        rows.collect()
    }

    /// Forgets launches that ended before `before` and whose session (if any) is gone,
    /// unless a process of theirs may still run (`exec_pid`).
    pub fn prune_launches(&mut self, before: i64) -> rusqlite::Result<usize> {
        self.conn.execute(
            "DELETE FROM launches WHERE state IN ('failed', 'cancelled', 'ended') AND updated_at < ?1
               AND stop_pending = 0 AND exec_pid IS NULL
               AND (session_id IS NULL OR session_id NOT IN (SELECT id FROM sessions))",
            [before],
        )
    }

    /// Takes a signaling message's id until `until` (Unix s), if it wasn't taken already:
    /// `Some(true)` when taken now, `Some(false)` for a replay, `None` when `max` ids are
    /// kept already. Ids whose time is over (by `now`) are dropped first.
    pub fn take_signal_id(
        &mut self,
        id: &[u8; 16],
        until: u64,
        now: u64,
        max: usize,
    ) -> rusqlite::Result<Option<bool>> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM signal_ids WHERE until <= ?1", [now as i64])?;
        let seen: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM signal_ids WHERE id = ?1)",
            [id.as_slice()],
            |r| r.get(0),
        )?;
        if seen {
            tx.commit()?;
            return Ok(Some(false));
        }
        let kept: i64 = tx.query_row("SELECT COUNT(*) FROM signal_ids", [], |r| r.get(0))?;
        if kept as usize >= max {
            tx.commit()?;
            return Ok(None);
        }
        tx.execute(
            "INSERT INTO signal_ids (id, until) VALUES (?1, ?2)",
            params![id.as_slice(), until as i64],
        )?;
        tx.commit()?;
        Ok(Some(true))
    }

    /// The latest stop each device sent to each session: (session, owner, `sent_at`).
    pub fn stops(&self) -> rusqlite::Result<Vec<(String, String, i64)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT session_id, owner, sent_at FROM stops")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect()
    }

    pub fn queued_prompts(&self) -> rusqlite::Result<Vec<PromptRec>> {
        let mut stmt = self.conn.prepare(
            "SELECT command_id, session_id, device_id, text, attachments, sent_at, received_at, command,
                    owner
             FROM prompts WHERE state = 'queued' ORDER BY rowid",
        )?;
        let rows = stmt.query_map([], |r| {
            let attachments: String = r.get(4)?;
            let command: Option<String> = r.get(7)?;
            Ok(PromptRec {
                command_id: r.get(0)?,
                session_id: r.get(1)?,
                device_id: r.get(2)?,
                text: r.get(3)?,
                attachments: serde_json::from_str(&attachments).unwrap_or_default(),
                sent_at: r.get(5)?,
                received_at: r.get(6)?,
                state: PromptRowState::Queued,
                owner: r.get::<_, Option<String>>(8)?.unwrap_or_default(),
                command: command.and_then(|c| serde_json::from_str(&c).ok()),
            })
        })?;
        rows.collect()
    }

    pub fn pending_approvals(&self) -> rusqlite::Result<Vec<ApprovalRec>> {
        let mut stmt = self.conn.prepare(
            "SELECT session_id, seq, turn_gen, tool_use_id, tool_name, input_json, suggestions, expires_at
             FROM approvals WHERE status = 'pending'",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(ApprovalRec {
                session_id: r.get(0)?,
                seq: r.get(1)?,
                turn_gen: r.get(2)?,
                tool_use_id: r.get(3)?,
                tool_name: r.get(4)?,
                input_json: r.get(5)?,
                suggestions: r.get(6)?,
                status: "pending",
                device_open: false,
                decided_by: None,
                decision: None,
                reason: None,
                expires_at: r.get(7)?,
            })
        })?;
        rows.collect()
    }

    /// Approvals decided on a device whose driver never took the decision (`Handoff`).
    pub fn undelivered_approvals(&self) -> rusqlite::Result<Vec<ApprovalRec>> {
        let mut stmt = self.conn.prepare(
            "SELECT a.session_id, a.seq, a.turn_gen, a.tool_use_id, a.tool_name, a.input_json,
               a.suggestions, a.expires_at
             FROM handoffs h JOIN approvals a ON a.session_id = h.session_id AND a.seq = h.seq",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(ApprovalRec {
                session_id: r.get(0)?,
                seq: r.get(1)?,
                turn_gen: r.get(2)?,
                tool_use_id: r.get(3)?,
                tool_name: r.get(4)?,
                input_json: r.get(5)?,
                suggestions: r.get(6)?,
                status: "expired",
                device_open: false,
                decided_by: None,
                decision: None,
                reason: None,
                expires_at: r.get(7)?,
            })
        })?;
        rows.collect()
    }

    pub fn max_host_seq(&self) -> rusqlite::Result<i64> {
        self.conn.query_row(
            "SELECT COALESCE(MAX(seq), 0) FROM events WHERE session_id = ''",
            [],
            |r| r.get(0),
        )
    }

    /// Events of `session` with `seq > after`, oldest first, and whether older events the
    /// caller hasn't seen were already pruned.
    /// The diffs of session `session`'s last `limit` mirrored edits, newest first, at most
    /// `max_bytes` in all.
    /// The diffs of a session's latest `limit` edits, newest first, at most `max_bytes` in
    /// all, and whether that cut them short.
    pub fn recent_diffs(
        &self,
        session: &str,
        limit: usize,
        max_bytes: usize,
    ) -> (Vec<String>, bool) {
        let Ok(mut stmt) = self.conn.prepare(DIFFS_SQL) else {
            return (Vec::new(), false);
        };
        let Ok(rows) = stmt.query_map(params![session, limit as i64], |r| r.get::<_, String>(0))
        else {
            return (Vec::new(), false);
        };
        let mut out = Vec::new();
        let mut total = 0;
        for body in rows.flatten() {
            let diff = serde_json::from_str::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| v.get("diff").and_then(|d| d.as_str()).map(str::to_owned));
            if let Some(d) = diff {
                total += d.len();
                if total > max_bytes {
                    return (out, true);
                }
                out.push(d);
            }
        }
        (out, false)
    }

    pub fn events_after(
        &self,
        session: &str,
        after: i64,
        limit: usize,
    ) -> rusqlite::Result<(Vec<Event>, bool)> {
        let min: Option<i64> = self
            .conn
            .query_row(
                "SELECT MIN(seq) FROM events WHERE session_id = ?1",
                [session],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let gap = matches!(min, Some(m) if m > after + 1);
        let mut stmt = self.conn.prepare(
            "SELECT body_json FROM events WHERE session_id = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![session, after, limit as i64], |r| {
            r.get::<_, String>(0)
        })?;
        let mut out = Vec::new();
        for body in rows {
            if let Ok(ev) = serde_json::from_str::<Event>(&body?) {
                out.push(ev);
            }
        }
        Ok((out, gap))
    }

    /// The result stored for a command, and who sent it (`None`: not recorded).
    pub fn command_result(
        &self,
        command_id: &str,
    ) -> rusqlite::Result<Option<(String, Option<String>)>> {
        self.conn
            .query_row(
                "SELECT result_json, owner FROM commands_seen WHERE command_id = ?1",
                [command_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
    }

    /// Deletes a closed session and everything that belongs to it.
    pub fn devices(&self) -> rusqlite::Result<Vec<DeviceRec>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, model, sign_key, box_key, added_at, revoked_at, last_seen_at
             FROM devices ORDER BY added_at",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(DeviceRec {
                id: r.get(0)?,
                name: r.get(1)?,
                model: r.get(2)?,
                sign_key: r.get(3)?,
                box_key: r.get(4)?,
                added_at: r.get(5)?,
                revoked_at: r.get(6)?,
                last_seen_at: r.get(7)?,
            })
        })?;
        rows.collect()
    }

    pub fn put_device(&mut self, d: &DeviceRec) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO devices (id, name, model, sign_key, box_key, added_at, revoked_at, last_seen_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(id) DO UPDATE SET name = ?2, model = ?3, sign_key = ?4, box_key = ?5,
               added_at = ?6, revoked_at = ?7, last_seen_at = ?8",
            params![d.id, d.name, d.model, d.sign_key, d.box_key, d.added_at, d.revoked_at, d.last_seen_at],
        )?;
        Ok(())
    }

    /// The paired devices last refused for their revisions: id, the enrollment refused (its
    /// `added_at`) and the side that was too old, as `TooOld` names it.
    pub fn outdated_devices(&self) -> rusqlite::Result<Vec<(String, i64, String)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT device_id, enrollment, too_old FROM outdated_devices")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect()
    }

    pub fn put_outdated(
        &mut self,
        device_id: &str,
        enrollment: i64,
        too_old: &str,
    ) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO outdated_devices (device_id, enrollment, too_old) VALUES (?1, ?2, ?3)
             ON CONFLICT(device_id) DO UPDATE SET enrollment = ?2, too_old = ?3",
            params![device_id, enrollment, too_old],
        )?;
        Ok(())
    }

    pub fn drop_outdated(&mut self, device_id: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "DELETE FROM outdated_devices WHERE device_id = ?1",
            [device_id],
        )?;
        Ok(())
    }

    /// Who sent instruction `command_id`.
    pub fn prompt_owner(&self, command_id: &str) -> rusqlite::Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT owner FROM prompts WHERE command_id = ?1",
                [command_id],
                |r| r.get(0),
            )
            .optional()
            .map(Option::flatten)
    }

    /// What each device said of its notifications: id, enrollment and settings (JSON).
    pub fn notify_settings(&self) -> rusqlite::Result<Vec<(String, i64, String)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT device_id, enrollment, settings FROM notify_settings")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect()
    }

    pub fn put_notify_settings(
        &mut self,
        device_id: &str,
        enrollment: i64,
        settings: &str,
    ) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO notify_settings (device_id, enrollment, settings) VALUES (?1, ?2, ?3)
             ON CONFLICT(device_id) DO UPDATE SET enrollment = ?2, settings = ?3",
            params![device_id, enrollment, settings],
        )?;
        Ok(())
    }

    pub fn drop_notify_settings(&mut self, device_id: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "DELETE FROM notify_settings WHERE device_id = ?1",
            [device_id],
        )?;
        Ok(())
    }

    pub fn meta(&self, key: &str) -> rusqlite::Result<Option<String>> {
        self.conn
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .optional()
    }

    pub fn set_meta(&mut self, key: &str, value: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = ?2",
            params![key, value],
        )?;
        Ok(())
    }

    /// Writes several `meta` values in one transaction.
    pub fn set_metas(&mut self, meta: &[(&str, &str)]) -> rusqlite::Result<()> {
        let tx = self.conn.transaction()?;
        put_metas(&tx, meta)?;
        tx.commit()
    }

    /// The seq of the `turn.updated` that started the session's latest turn at the PC: the
    /// first of the highest generation with origin `pc`, if the log still has it.
    pub fn pc_turn_start(&self, session_id: &str) -> rusqlite::Result<Option<i64>> {
        self.conn
            .query_row(
                "SELECT seq FROM events WHERE session_id = ?1 AND kind = 'turn.updated'
                   AND json_extract(body_json, '$.origin') = 'pc'
                 ORDER BY json_extract(body_json, '$.gen') DESC, seq ASC LIMIT 1",
                [session_id],
                |r| r.get(0),
            )
            .optional()
    }

    /// The `approval.resolved` event of approval `n`, if the log still has it.
    pub fn approval_resolution(&self, session_id: &str, n: i64) -> rusqlite::Result<Option<Event>> {
        self.approval_event(session_id, "approval.resolved", n)
    }

    /// The `approval.requested` event of approval `n`, if the log still has it.
    pub fn approval_request(&self, session_id: &str, n: i64) -> rusqlite::Result<Option<Event>> {
        self.approval_event(session_id, "approval.requested", n)
    }

    /// The sequence number after which the session has its latest `n` events, those of kind
    /// `but` not counted.
    pub fn events_before_last(&self, session_id: &str, n: i64, but: &str) -> rusqlite::Result<i64> {
        self.conn
            .query_row(
                "SELECT seq FROM events WHERE session_id = ?1 AND kind != ?3
                 ORDER BY seq DESC LIMIT 1 OFFSET ?2",
                params![session_id, n, but],
                |r| r.get(0),
            )
            .optional()
            .map(|seq| seq.unwrap_or(0))
    }

    /// The session's events of kind `kind` that the log still has, oldest first.
    pub fn events_of_kind(&self, session_id: &str, kind: &str) -> rusqlite::Result<Vec<Event>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT body_json FROM events WHERE session_id = ?1 AND kind = ?2 ORDER BY seq",
        )?;
        let rows = stmt.query_map([session_id, kind], |r| r.get::<_, String>(0))?;
        let bodies = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(bodies
            .iter()
            .filter_map(|b| serde_json::from_str(b).ok())
            .collect())
    }

    fn approval_event(
        &self,
        session_id: &str,
        kind: &str,
        n: i64,
    ) -> rusqlite::Result<Option<Event>> {
        let body: Option<String> = self
            .conn
            .query_row(
                "SELECT body_json FROM events WHERE session_id = ?1 AND kind = ?2
                   AND json_extract(body_json, '$.n') = ?3
                 ORDER BY seq DESC LIMIT 1",
                params![session_id, kind, n],
                |r| r.get(0),
            )
            .optional()?;
        Ok(body.and_then(|b| serde_json::from_str::<Event>(&b).ok()))
    }

    /// Keeps the result of a sealed command for the device's next channel.
    pub fn put_sealed_result(
        &mut self,
        device_id: &str,
        command_id: &str,
        result_json: &str,
    ) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO sealed_results (command_id, device_id, result_json, at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(device_id, command_id) DO UPDATE SET result_json = ?3",
            params![command_id, device_id, result_json, crate::util::now_ms()],
        )?;
        Ok(())
    }

    /// The results kept for a device: command id and result, oldest first.
    pub fn sealed_results(&self, device_id: &str) -> rusqlite::Result<Vec<(String, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT command_id, result_json FROM sealed_results WHERE device_id = ?1
             ORDER BY at LIMIT 100",
        )?;
        let rows = stmt.query_map([device_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect()
    }

    pub fn drop_sealed_result(
        &mut self,
        device_id: &str,
        command_id: &str,
    ) -> rusqlite::Result<()> {
        self.conn.execute(
            "DELETE FROM sealed_results WHERE device_id = ?1 AND command_id = ?2",
            [device_id, command_id],
        )?;
        Ok(())
    }

    /// Where a new session's rc epoch, turn generation and approval numbers start: the
    /// highest any purged session reached (0 before any was purged).
    pub fn session_floor(&self) -> rusqlite::Result<i64> {
        Ok(self
            .meta(SESSION_FLOOR)?
            .and_then(|v| v.parse().ok())
            .unwrap_or(0))
    }

    pub fn purge_session(&mut self, id: &str) -> rusqlite::Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO meta (key, value)
               SELECT ?2, MAX(rc_epoch, turn_gen, approval_seq) FROM sessions WHERE id = ?1
             ON CONFLICT(key) DO UPDATE SET value = MAX(CAST(value AS INTEGER), CAST(excluded.value AS INTEGER))",
            params![id, SESSION_FLOOR],
        )?;
        tx.execute("DELETE FROM handoffs WHERE session_id = ?1", [id])?;
        tx.execute("DELETE FROM stops WHERE session_id = ?1", [id])?;
        tx.execute("DELETE FROM events WHERE session_id = ?1", [id])?;
        tx.execute("DELETE FROM prompts WHERE session_id = ?1", [id])?;
        tx.execute("DELETE FROM approvals WHERE session_id = ?1", [id])?;
        tx.execute("DELETE FROM tasks WHERE session_id = ?1", [id])?;
        tx.execute("DELETE FROM sessions WHERE id = ?1", [id])?;
        tx.commit()
    }

    /// The background tasks of session `sid`: those that run, as last stored, and those that
    /// ended, the latest first. Without what they wrote (`task`).
    pub fn tasks(&self, sid: &str) -> rusqlite::Result<Vec<TaskRec>> {
        let order = "ORDER BY COALESCE(ended_at, updated_at) DESC, rowid DESC";
        let mut stmt = self
            .conn
            .prepare(&format!("{TASK_COLUMNS} WHERE session_id = ?1 {order}"))?;
        stmt.query_map([sid], task_from_row)?.collect()
    }

    /// The background tasks of every session stored as running.
    pub fn running_tasks(&self) -> rusqlite::Result<Vec<TaskRec>> {
        let mut stmt = self
            .conn
            .prepare(&format!("{TASK_COLUMNS} WHERE state = 'running'"))?;
        stmt.query_map([], task_from_row)?.collect()
    }

    /// Background task `id` of session `sid`, with the end of what it wrote.
    pub fn task(&self, sid: &str, id: &str) -> rusqlite::Result<Option<TaskRec>> {
        self.conn
            .query_row(
                "SELECT session_id, id, kind, state, title, command, agent_type, by, started_at, ended_at,
                        exit, output, output_truncated, output_binary
                 FROM tasks WHERE session_id = ?1 AND id = ?2",
                [sid, id],
                task_from_row,
            )
            .optional()
    }

    /// Keeps the newest `keep` events per session, and anything younger than `min_age_ms`.
    pub fn prune(
        &mut self,
        keep: i64,
        min_age_ms: i64,
        commands_max_age_ms: i64,
    ) -> rusqlite::Result<usize> {
        let now = crate::util::now_ms();
        let tx = self.conn.transaction()?;
        let n = tx.execute(
            "DELETE FROM events WHERE created_at < ?2 AND seq <= (
               SELECT MAX(e2.seq) FROM events e2 WHERE e2.session_id = events.session_id) - ?1",
            params![keep, now - min_age_ms],
        )?;
        tx.execute(
            "DELETE FROM commands_seen WHERE seen_at < ?1",
            [now - commands_max_age_ms],
        )?;
        tx.execute(
            "DELETE FROM sealed_results WHERE at < ?1",
            [now - commands_max_age_ms],
        )?;
        tx.execute(
            "DELETE FROM prompts WHERE state != 'queued' AND received_at < ?1",
            [now - commands_max_age_ms],
        )?;
        tx.commit()?;
        Ok(n)
    }
}

/// A task without what it wrote, for `task_from_row`.
const TASK_COLUMNS: &str =
    "SELECT session_id, id, kind, state, title, command, agent_type, by, started_at,
         ended_at, exit, NULL, 0, 0 FROM tasks";

fn task_from_row(r: &Row<'_>) -> rusqlite::Result<TaskRec> {
    let state: String = r.get(3)?;
    let text: Option<String> = r.get(11)?;
    let (truncated, binary) = (r.get(12)?, r.get(13)?);
    Ok(TaskRec {
        session_id: r.get(0)?,
        output: text.map(|text| TaskOutput {
            text,
            truncated,
            binary,
            state: state.clone(),
        }),
        info: TaskInfo {
            id: r.get(1)?,
            kind: r.get(2)?,
            state,
            title: r.get(4)?,
            command: r.get(5)?,
            agent_type: r.get(6)?,
            by: r.get(7)?,
            started_at: r.get(8)?,
            ended_at: r.get(9)?,
            exit: r.get(10)?,
            ..TaskInfo::default()
        },
    })
}

fn put_task(tx: &rusqlite::Transaction<'_>, t: &TaskRec) -> rusqlite::Result<()> {
    let (i, o) = (&t.info, t.output.as_ref());
    tx.execute(
        "INSERT INTO tasks (session_id, id, kind, state, title, command, agent_type, by, started_at,
           ended_at, exit, output, output_truncated, output_binary, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
         ON CONFLICT (session_id, id) DO UPDATE SET kind = ?3, state = ?4, title = ?5, command = ?6,
           agent_type = ?7, by = ?8, started_at = ?9, ended_at = ?10, exit = ?11, output = ?12,
           output_truncated = ?13, output_binary = ?14, updated_at = ?15",
        params![
            t.session_id,
            i.id,
            i.kind,
            i.state,
            i.title,
            i.command,
            i.agent_type,
            i.by,
            i.started_at,
            i.ended_at,
            i.exit,
            o.map(|o| &o.text),
            o.is_some_and(|o| o.truncated),
            o.is_some_and(|o| o.binary),
            crate::util::now_ms()
        ],
    )?;
    if i.state != "running" {
        tx.execute(
            "DELETE FROM tasks WHERE session_id = ?1 AND state != 'running' AND id NOT IN (
               SELECT id FROM tasks WHERE session_id = ?1 AND state != 'running'
               ORDER BY COALESCE(ended_at, updated_at) DESC, rowid DESC LIMIT ?2)",
            params![t.session_id, TASKS_KEPT as i64],
        )?;
    }
    Ok(())
}

fn upsert_device(tx: &rusqlite::Transaction<'_>, d: &DeviceRec) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO devices (id, name, model, sign_key, box_key, added_at, revoked_at, last_seen_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(id) DO UPDATE SET name = ?2, model = ?3, sign_key = ?4, box_key = ?5,
           added_at = ?6, revoked_at = ?7, last_seen_at = ?8",
        params![d.id, d.name, d.model, d.sign_key, d.box_key, d.added_at, d.revoked_at, d.last_seen_at],
    )?;
    Ok(())
}

fn put_metas(tx: &rusqlite::Transaction<'_>, meta: &[(&str, &str)]) -> rusqlite::Result<()> {
    for (key, value) in meta {
        tx.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = ?2",
            params![key, value],
        )?;
    }
    Ok(())
}

/// `check_turn` and `turn_prompt_id`, which an earlier version used, are cleared.
fn upsert_session(tx: &rusqlite::Transaction<'_>, s: &SessionRec) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO sessions (id, agent, agent_session_id, cwd, label, surface, status, rc, rc_epoch, rc_epoch_at,
           synced, turn_state, turn_gen, turn_origin, delivery_command_id, stop_requested,
           approval_seq, created_by, created_at, last_active_at, closed_at, last_seq, transcript_path, transcript_offset,
           title, transcript_file, transcript_echoes, transcript_reply_at, aside)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29)
         ON CONFLICT (id) DO UPDATE SET cwd = excluded.cwd, label = excluded.label, surface = excluded.surface,
           status = excluded.status, rc = excluded.rc, rc_epoch = excluded.rc_epoch, rc_epoch_at = excluded.rc_epoch_at,
           synced = excluded.synced, turn_state = excluded.turn_state, turn_gen = excluded.turn_gen,
           turn_origin = excluded.turn_origin, turn_prompt_id = NULL,
           delivery_command_id = excluded.delivery_command_id, stop_requested = excluded.stop_requested,
           approval_seq = excluded.approval_seq, last_active_at = excluded.last_active_at,
           closed_at = excluded.closed_at, last_seq = excluded.last_seq,
           transcript_path = excluded.transcript_path, transcript_offset = excluded.transcript_offset,
           check_turn = 0, title = excluded.title,
           transcript_file = excluded.transcript_file, transcript_echoes = excluded.transcript_echoes,
           transcript_reply_at = excluded.transcript_reply_at, aside = excluded.aside",
        params![
            s.id,
            s.agent.as_str(),
            s.agent_session_id,
            s.cwd,
            s.label,
            enum_str(&s.surface),
            enum_str(&s.status),
            s.rc,
            s.rc_epoch,
            s.rc_epoch_at,
            s.synced,
            enum_str(&s.turn),
            s.turn_gen,
            s.turn_origin.as_ref().map(enum_str),
            s.delivery_command_id,
            s.stop_requested,
            s.approval_seq,
            enum_str(&s.created_by),
            s.created_at,
            s.last_active_at,
            s.closed_at,
            s.last_seq,
            s.transcript_path,
            s.transcript_offset as i64,
            s.title,
            s.transcript_file,
            (!s.transcript_echoes.is_empty())
                .then(|| serde_json::to_string(&s.transcript_echoes).unwrap_or_default()),
            s.transcript_reply_at.map(|o| o as i64),
            s.aside,
        ],
    )?;
    Ok(())
}

fn session_from_row(r: &Row<'_>) -> rusqlite::Result<SessionRec> {
    let turn_origin: Option<String> = r.get(13)?;
    Ok(SessionRec {
        id: r.get(0)?,
        agent: enum_from(&r.get::<_, String>(1)?)?,
        agent_session_id: r.get(2)?,
        cwd: r.get(3)?,
        label: r.get(4)?,
        surface: enum_from(&r.get::<_, String>(5)?)?,
        status: enum_from(&r.get::<_, String>(6)?)?,
        rc: r.get(7)?,
        rc_epoch: r.get(8)?,
        rc_epoch_at: r.get(9)?,
        synced: r.get(10)?,
        turn: enum_from(&r.get::<_, String>(11)?)?,
        turn_gen: r.get(12)?,
        turn_origin: turn_origin.as_deref().map(enum_from).transpose()?,
        delivery_command_id: r.get(14)?,
        stop_requested: r.get(15)?,
        approval_seq: r.get(16)?,
        created_by: enum_from(&r.get::<_, String>(17)?)?,
        created_at: r.get(18)?,
        last_active_at: r.get(19)?,
        closed_at: r.get(20)?,
        last_seq: r.get(21)?,
        transcript_path: r.get(22)?,
        transcript_offset: r.get::<_, i64>(23)?.max(0) as u64,
        title: r.get(24)?,
        transcript_file: r.get(25)?,
        transcript_echoes: r
            .get::<_, Option<String>>(26)?
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default(),
        transcript_reply_at: r.get::<_, Option<i64>>(27)?.map(|o| o.max(0) as u64),
        aside: r.get(28)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use denrei_proto::{EventBody, NoticeLevel};

    fn rec() -> SessionRec {
        SessionRec {
            id: "claude:1".into(),
            agent: Agent::Claude,
            agent_session_id: "1".into(),
            cwd: "/tmp".into(),
            label: None,
            surface: Surface::Terminal,
            status: SessionStatus::Active,
            rc: true,
            rc_epoch: 1,
            rc_epoch_at: 5,
            synced: true,
            turn: TurnState::AwaitingApproval,
            turn_gen: 3,
            turn_origin: Some(Origin::Device),
            aside: true,
            delivery_command_id: None,
            stop_requested: false,
            approval_seq: 2,
            created_by: Origin::Pc,
            created_at: 1,
            last_active_at: 2,
            closed_at: None,
            last_seq: 7,
            transcript_path: Some("/t".into()),
            transcript_offset: 99,
            transcript_file: Some("1:2".into()),
            transcript_echoes: vec![7, u64::MAX],
            transcript_reply_at: Some(42),
            title: Some("Fix the build".into()),
        }
    }

    #[test]
    fn the_upgrade_to_the_relay_drops_what_pushes_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("denrei.db");
        {
            let conn = Connection::open(&path).unwrap();
            for sql in &MIGRATIONS[..21] {
                conn.execute_batch(sql).unwrap();
            }
            conn.pragma_update(None, "user_version", 21).unwrap();
            conn.execute_batch(
                "INSERT INTO host_addresses (device_id, address, gen, issued_at, expires,
                   binding_sig, discovery_key) VALUES ('d', '{}', 4, 1, 2, 'bs', 'k');
                 INSERT INTO meta (key, value) VALUES ('push_token', '{}'), ('kept', 'x');",
            )
            .unwrap();
        }
        let store = Store::open(&path).unwrap();
        let tables: Vec<String> = store
            .conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        for gone in [
            "host_addresses",
            "device_addresses",
            "push_prefs",
            "alert_shown",
            "live_activities",
            "live_activity_starts",
            "unpair_notices",
        ] {
            assert!(!tables.iter().any(|t| t == gone), "{gone}");
        }
        assert!(tables.iter().any(|t| t == "sealed_results"));
        assert_eq!(store.meta("push_token").unwrap(), None);
        assert_eq!(store.meta("kept").unwrap().as_deref(), Some("x"));
    }

    /// A session an earlier version stored with what only a terminal's session had: it loads,
    /// and its next write clears that.
    #[test]
    fn what_an_earlier_version_kept_of_a_terminals_session_is_cleared() {
        let mut store = Store::open_in_memory().unwrap();
        store.apply(&[StoreOp::Session(Box::new(rec()))]).unwrap();
        store
            .conn
            .execute(
                "UPDATE sessions SET check_turn = 1, turn_prompt_id = 'p'",
                [],
            )
            .unwrap();
        let loaded = store.load_sessions().unwrap();
        assert_eq!(loaded, [rec()]);
        store.apply(&[StoreOp::Session(Box::new(rec()))]).unwrap();
        let left: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM sessions WHERE check_turn = 0 AND turn_prompt_id IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(left, 1);
    }

    #[test]
    fn a_database_from_a_newer_denrei_is_refused_and_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("denrei.db");
        let newer = MIGRATIONS.len() as i64 + 1;
        drop(Store::open(&path).unwrap());
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("CREATE TABLE from_the_future (x INTEGER)")
                .unwrap();
            conn.pragma_update(None, "user_version", newer).unwrap();
        }
        let before = std::fs::read(&path).unwrap();
        let err = format!("{:#}", Store::open(&path).err().expect("refused"));
        assert_eq!(
            std::fs::read(&path).unwrap(),
            before,
            "the file is untouched"
        );
        assert_eq!(
            err,
            format!(
                "the database is from a newer Denrei for Mac (schema {newer}, this one reads up to {}); update Denrei for Mac",
                MIGRATIONS.len()
            )
        );
        let conn = Connection::open(&path).unwrap();
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, newer);
        assert!(has_column(&conn, "from_the_future", "x").unwrap());
        drop(conn);

        // A newer schema still only in the WAL, with no connection open (copied while its
        // writer was): read there, and the database and its WAL are left as they were.
        let live = dir.path().join("live.db");
        drop(Store::open(&live).unwrap());
        let writer = Connection::open(&live).unwrap();
        writer.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
        writer.pragma_update(None, "user_version", newer).unwrap();
        let path = dir.path().join("wal.db");
        let wal = dir.path().join("wal.db-wal");
        std::fs::copy(&live, &path).unwrap();
        std::fs::copy(dir.path().join("live.db-wal"), &wal).unwrap();
        drop(writer);
        let before = std::fs::read(&path).unwrap();
        let wal_before = std::fs::read(&wal).unwrap();
        assert!(!wal_before.is_empty());
        let err = format!("{:#}", Store::open(&path).err().expect("refused"));
        assert!(
            err.starts_with("the database is from a newer Denrei for Mac"),
            "{err}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(std::fs::read(&wal).unwrap(), wal_before);
    }

    /// Signaling replay ids outlive a restart until they expire, and their number is bounded.
    #[test]
    fn signal_ids_are_kept_across_a_restart_until_they_expire() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("denrei.db");
        {
            let mut store = Store::open(&path).unwrap();
            assert_eq!(store.take_signal_id(&[1; 16], 100, 10, 2), Ok(Some(true)));
            assert_eq!(store.take_signal_id(&[1; 16], 100, 11, 2), Ok(Some(false)));
            assert_eq!(store.take_signal_id(&[2; 16], 50, 12, 2), Ok(Some(true)));
            assert_eq!(store.take_signal_id(&[3; 16], 100, 13, 2), Ok(None), "full");
        }
        let mut store = Store::open(&path).unwrap();
        assert_eq!(store.take_signal_id(&[1; 16], 100, 20, 2), Ok(Some(false)));
        assert_eq!(store.take_signal_id(&[2; 16], 50, 49, 2), Ok(Some(false)));
        // Once [2] expired, it is forgotten, and there is room again.
        assert_eq!(store.take_signal_id(&[3; 16], 100, 50, 2), Ok(Some(true)));
        assert_eq!(store.take_signal_id(&[1; 16], 100, 100, 2), Ok(Some(true)));
    }

    #[test]
    fn round_trips_sessions_and_events() {
        let mut store = Store::open_in_memory().unwrap();
        let ev = Event {
            s: "claude:1".into(),
            seq: 1,
            at: 3,
            body: EventBody::notice(
                NoticeLevel::Info,
                "x",
                denrei_proto::Text::plain("hi"),
                None,
            ),
        };
        store
            .apply(&[
                StoreOp::Session(Box::new(rec())),
                StoreOp::Event(Box::new(ev.clone())),
            ])
            .unwrap();
        assert_eq!(store.load_sessions().unwrap(), vec![rec()]);
        let (events, gap) = store.events_after("claude:1", 0, 10).unwrap();
        assert_eq!(events, vec![ev]);
        assert!(!gap);
        let (_, gap) = store.events_after("claude:1", -5, 10).unwrap();
        assert!(gap);
    }

    #[test]
    fn finds_an_approvals_resolution() {
        let mut store = Store::open_in_memory().unwrap();
        let resolved = |seq, n| Event {
            s: "claude:1".into(),
            seq,
            at: 3,
            body: EventBody::ApprovalResolved {
                n,
                decision: denrei_proto::ApprovalResolution::Expired,
                by: None,
            },
        };
        let mut ops = vec![StoreOp::Session(Box::new(rec()))];
        ops.extend((1..=150).map(|n| StoreOp::Event(Box::new(resolved(n, n)))));
        store.apply(&ops).unwrap();
        assert_eq!(
            store.approval_resolution("claude:1", 1).unwrap(),
            Some(resolved(1, 1)),
            "older than the latest 100 too"
        );
        assert_eq!(store.approval_resolution("claude:1", 151).unwrap(), None);
        // A purge raises where new sessions start.
        store.purge_session("claude:1").unwrap();
        assert_eq!(store.session_floor().unwrap(), 3);
    }
}

#[cfg(test)]
mod shown_tests {
    use super::*;

    #[test]
    fn diffs_are_found_by_their_index() {
        let store = Store::open_in_memory().unwrap();
        let plan: Vec<String> = store
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {DIFFS_SQL}"))
            .unwrap()
            .query_map(params!["claude:s", 10], |r| r.get::<_, String>(3))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert!(plan.iter().any(|p| p.contains("events_diffs")), "{plan:?}");
    }

    #[test]
    fn earlier_commands_get_their_sender() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("denrei.db");
        {
            let conn = Connection::open(&path).unwrap();
            for sql in &MIGRATIONS[..12] {
                conn.execute_batch(sql).unwrap();
            }
            conn.pragma_update(None, "user_version", 12).unwrap();
            conn.execute_batch(
                "INSERT INTO devices (id, name, model, sign_key, box_key, added_at)
                   VALUES ('d1', 'phone', 'm', x'00', x'00', 0),
                          ('d2', 'pad', 'm', x'00', x'00', 0),
                          ('d3', 'pad', 'm', x'00', x'00', 0);
                 INSERT INTO commands_seen (command_id, device_id, result_json, seen_at)
                   VALUES ('c1', 'phone', '{}', 0), ('c2', 'dev', '{}', 0), ('c3', 'pad', '{}', 0);
                 INSERT INTO sealed_results (command_id, device_id, result_json, at)
                   VALUES ('c1', 'd1', '{}', 0);",
            )
            .unwrap();
        }
        let mut store = Store::open(&path).unwrap();
        let owner = |s: &Store, id: &str| s.command_result(id).unwrap().unwrap().1;
        assert_eq!(owner(&store, "c1").as_deref(), Some("d1"));
        assert_eq!(owner(&store, "c2").as_deref(), Some("local:dev"));
        // Two devices of that name: no one's.
        assert_eq!(owner(&store, "c3"), None);
        // Results kept per device.
        store.put_sealed_result("d2", "c1", "{\"x\":1}").unwrap();
        assert_eq!(
            store.sealed_results("d1").unwrap(),
            [("c1".into(), "{}".into())]
        );
        store.drop_sealed_result("d2", "c1").unwrap();
        assert_eq!(store.sealed_results("d1").unwrap().len(), 1);
    }

    /// A database at schema `version` with one bound Codex launch, every column that must
    /// have a value given one.
    fn launch_at_schema(path: &Path, version: usize) {
        let conn = Connection::open(path).unwrap();
        for sql in &MIGRATIONS[..version] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", version as i64)
            .unwrap();
        let mut cols = Vec::new();
        let mut stmt = conn.prepare("PRAGMA table_info(launches)").unwrap();
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, Option<String>>(4)?,
                ))
            })
            .unwrap();
        for row in rows {
            let (name, ty, notnull, default) = row.unwrap();
            if (notnull == 1 && default.is_none()) || name == "id" {
                let v = match (name.as_str(), ty.as_str()) {
                    ("id", _) => "'l1'".to_owned(),
                    ("agent", _) => "'codex'".to_owned(),
                    ("state", _) => "'bound'".to_owned(),
                    (_, "INTEGER") => "0".to_owned(),
                    _ => "''".to_owned(),
                };
                cols.push((name, v));
            }
        }
        drop(stmt);
        let names: Vec<&str> = cols.iter().map(|(n, _)| n.as_str()).collect();
        let values: Vec<&str> = cols.iter().map(|(_, v)| v.as_str()).collect();
        conn.execute_batch(&format!(
            "INSERT INTO launches ({}) VALUES ({})",
            names.join(", "),
            values.join(", ")
        ))
        .unwrap();
    }

    /// Launches stored before their thread's turns were are taken to have run, so none is
    /// asked of Codex as a new thread at a restart, nor ended for a rollout not found.
    #[test]
    fn earlier_launches_are_taken_to_have_run() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("denrei.db");
        launch_at_schema(&path, 30);
        let store = Store::open(&path).unwrap();
        let launches = store.load_launches().unwrap();
        assert_eq!(launches.len(), 1);
        assert!(launches[0].turn_ran);
        assert_eq!(launches[0].codex_turn, None);
        assert_eq!(launches[0].codex_sent, None);
    }

    /// A database with the launches' turns opens, whether or not it has the instruction
    /// sent last already (a build gave schema 31 that column), and stores it from then on.
    #[test]
    fn launches_get_the_instruction_sent_last() {
        for with_sent in [false, true] {
            launches_get_the_instruction_sent_last_at_31(with_sent);
        }
    }

    fn launches_get_the_instruction_sent_last_at_31(with_sent: bool) {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("denrei.db");
        launch_at_schema(&path, 31);
        if with_sent {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(MIGRATIONS[CODEX_SENT_MIGRATION])
                .unwrap();
        }
        let mut store = Store::open(&path).unwrap();
        let version: i64 = store
            .conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, MIGRATIONS.len() as i64);
        let mut l = store.load_launches().unwrap().remove(0);
        assert_eq!(l.codex_sent, None);
        l.codex_sent = Some("c1".into());
        store.apply(&[StoreOp::Launch(Box::new(l))]).unwrap();
        let store = Store::open(&path).unwrap();
        assert_eq!(
            store.load_launches().unwrap()[0].codex_sent.as_deref(),
            Some("c1")
        );
    }

    /// A bound Codex launch opened by a daemon that didn't look at what its thread ran is to be
    /// checked at its End; what the turns started is stored.
    #[test]
    fn codex_launches_opened_before_are_to_be_checked() {
        for (opened, check) in [(1, true), (0, false)] {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("denrei.db");
            launch_at_schema(&path, 36);
            let conn = Connection::open(&path).unwrap();
            conn.execute(
                "UPDATE launches SET owned = 1, owned_started = ?1",
                [opened],
            )
            .unwrap();
            drop(conn);
            let mut store = Store::open(&path).unwrap();
            let mut l = store.load_launches().unwrap().remove(0);
            assert_eq!((l.codex_check, l.codex_open), (check, false));
            assert!(l.codex_work.is_empty());
            l.codex_work = vec![CodexWork {
                id: "c1".into(),
                turn: "t1".into(),
                owner: WorkOwner::Mac,
                agent: false,
                told: true,
                missed: false,
            }];
            store
                .apply(&[StoreOp::Launch(Box::new(l.clone()))])
                .unwrap();
            assert_eq!(store.load_launches().unwrap()[0].codex_work, l.codex_work);
        }
    }

    /// A database at schema 11, with `shown` already there or not.
    fn at_schema_11(path: &Path, with_shown: bool) {
        let conn = Connection::open(path).unwrap();
        for sql in &MIGRATIONS[..11] {
            conn.execute_batch(sql).unwrap();
        }
        if with_shown {
            conn.execute_batch(MIGRATIONS[11]).unwrap();
        }
        conn.pragma_update(None, "user_version", 11).unwrap();
        for (id, kind, session) in [
            ("named", "upload", Some("claude:s")),
            ("queued", "upload", Some("claude:s")),
            ("unused", "upload", None),
            ("agent", "agent", Some("claude:s")),
            ("read_back", "upload", Some("claude:s")),
        ] {
            conn.execute(
                "INSERT INTO attachments (id, kind, session_id, file, mime, bytes, sha256, received,
                   state, created_at, touched_at)
                 VALUES (?1, ?2, ?3, ?1, 'image/png', 1, '', 1, 'ready', 0, 0)",
                params![id, kind, session],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO events (session_id, seq, kind, body_json, created_at)
             VALUES ('claude:s', 1, 'message.user',
                     '{\"text\":\"queued\",\"attachments\":[{\"id\":\"named\"}]}', 0),
                    ('claude:s', 2, 'tool.finished', '{\"image\":{\"id\":\"read_back\"}}', 0),
                    ('claude:s', 3, 'message.user', '', 0),
                    ('claude:s', 5, 'message.user', '{\"attachments\":[\"queued\",3]}', 0),
                    ('claude:s', 6, 'message.user', '{\"attachments\":\"queued\"}', 0),
                    ('claude:s', 7, 'message.user', '{\"attachments\":{\"x\":{\"id\":\"queued\"}}}', 0),
                    ('claude:s', 8, 'tool.finished', '{\"image\":\"queued\"}', 0),
                    ('claude:s', 4, 'tool.finished', 'not json', 0)",
            [],
        )
        .unwrap();
    }

    #[test]
    fn attachments_named_by_events_are_shown_after_the_upgrade() {
        for with_shown in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("denrei.db");
            at_schema_11(&path, with_shown);
            let store = Store::open(&path).unwrap();
            let shown: Vec<(String, bool)> = store
                .load_attachments()
                .unwrap()
                .into_iter()
                .map(|a| (a.id, a.shown))
                .collect();
            assert_eq!(
                shown,
                [
                    ("named".to_owned(), true),
                    ("queued".to_owned(), false),
                    ("unused".to_owned(), false),
                    ("agent".to_owned(), true),
                    ("read_back".to_owned(), true)
                ],
                "{with_shown}"
            );
        }
    }

    /// Conversations 0.2.1 followed from their end, without having read them, are to be read from
    /// their start; others keep their place.
    #[test]
    fn conversations_never_read_are_read_after_the_upgrade() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("denrei.db");
        let conn = Connection::open(&path).unwrap();
        for sql in &MIGRATIONS[..38] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 38).unwrap();
        let session = |id: &str, resume: Option<&str>, events: &[(i64, &str, &str)]| {
            conn.execute(
                "INSERT INTO sessions (id, agent, agent_session_id, cwd, surface, status, rc, rc_epoch,
                   rc_epoch_at, synced, turn_state, turn_gen, created_by, transcript_offset,
                   created_at, last_active_at)
                 VALUES (?1, 'claude', ?1, '/w', 'launched', 'active', 1, 1, 0, 1, 'idle', 0,
                   'device', 100, 0, 0)",
                [id],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO launches (id, device_id, device_name, command_id, agent, path, cwd, worktree,
                   prompt, state, secret, session_id, resume, sent_at, created_at, updated_at)
                 VALUES (?1, 'd', 'd', ?1, 'claude', '/w', '/w', 0, '', 'bound', '', ?1, ?2, 0, 0, 0)",
                params![id, resume],
            )
            .unwrap();
            for (seq, kind, body) in events {
                conn.execute(
                    "INSERT INTO events (session_id, seq, kind, body_json, created_at)
                     VALUES (?1, ?2, ?3, ?4, 0)",
                    params![id, seq, kind, body],
                )
                .unwrap();
            }
        };
        let (on, said, asked) = ("session.connected", "message.assistant", "message.user");
        session("nothing", Some("c"), &[(1, on, "{}")]);
        session(
            "within",
            Some("c"),
            &[(1, on, "{}"), (2, said, "{}"), (3, asked, "{}")],
        );
        session(
            "read",
            Some("c"),
            &[(1, on, "{}"), (2, asked, "{}"), (3, said, "{}")],
        );
        session("new", None, &[(1, on, "{}")]);
        session("pruned", Some("c"), &[(7, said, "{}")]);
        let cut = r#"{"code":"session.caught_up"}"#;
        session(
            "cut",
            Some("c"),
            &[(1, on, "{}"), (2, "notice", cut), (3, said, "{}")],
        );
        drop(conn);
        let store = Store::open(&path).unwrap();
        let mut unread: Vec<String> = store
            .load_sessions()
            .unwrap()
            .into_iter()
            .filter(|s| s.transcript_offset == crate::transcript::FROM_THE_END)
            .map(|s| s.id)
            .collect();
        unread.sort();
        assert_eq!(unread, ["nothing", "within"]);
    }
}
