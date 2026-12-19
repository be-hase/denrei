//! SQLite persistence. The in-memory state in [`crate::engine`] is authoritative while the
//! daemon runs; the store makes it survive a restart. Each engine operation is written in
//! one transaction together with the events it emitted.

use std::path::Path;

use anyhow::Context;
use denrei_proto::push::Signed;
use denrei_proto::{Agent, Event, Origin, SessionStatus, Surface, TurnState};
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
];

/// The last diffs of a session's tools; its terms are those of the index `events_diffs`.
const DIFFS_SQL: &str = "SELECT body_json FROM events WHERE session_id = ?1
     AND kind = 'tool.started' AND body_json LIKE '%\"diff\"%' ORDER BY seq DESC LIMIT ?2";

/// The index of migration 0012, which adds `attachments.shown`.
const SHOWN_MIGRATION: usize = 11;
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

/// A Live Activity the daemon updates (docs/spec/08-notifications.md#live-activities).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveRec {
    pub device_id: String,
    pub activity: String,
    pub session_id: String,
    /// The push address of its update token; `None` after a `410`.
    pub address: Option<Signed>,
    pub generation: u64,
    /// When the address (or its binding) ends, Unix seconds.
    pub expires: u64,
    /// Another activity of the device shows the session now: this one is ended.
    pub replaced: bool,
    /// The device ended it: kept, without an address, only so that a late token doesn't
    /// bring it back.
    pub ended: bool,
    /// What was pushed last, as the sender keeps it.
    pub sent: Option<String>,
    /// When the daemon learned of it, Unix seconds.
    pub created_at: u64,
}

/// An event that decides what a session's Live Activities show, as [`Store::live_facts`]
/// reads it: its kind and the fields that matter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactRow {
    pub seq: i64,
    pub kind: String,
    /// Unix milliseconds.
    pub at: i64,
    pub state: Option<String>,
    pub generation: Option<i64>,
    pub tool_use_id: Option<String>,
    pub name: Option<String>,
}

/// A Live Activity the daemon started by push-to-start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveStartRec {
    pub device_id: String,
    pub ref_id: String,
    pub session_id: String,
    pub created_at: u64,
    /// The activity that took it, once its token arrived.
    pub activity: Option<String>,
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

/// The Mac app's push address for one device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostAddressRec {
    pub device_id: String,
    pub address: Signed,
    pub generation: u64,
    pub issued_at: u64,
    pub expires: u64,
    pub binding_sig: String,
    pub discovery_key: String,
    pub acked_gen: u64,
    /// The epoch of `discovery_key`; 0 for an address issued before epochs were kept.
    pub discovery_epoch: u64,
}

/// One of a device's push addresses for this host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceAddressRec {
    pub device_id: String,
    pub slot: String,
    pub generation: u64,
    pub address: Signed,
    pub expires: u64,
    pub gone: bool,
}

/// A revocation at the Mac to tell the device it revokes (docs/spec/06-security.md#revocation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnpairNotice {
    pub device_id: String,
    /// The revoked enrollment: its `added_at`.
    pub enrollment: i64,
    pub box_key: Vec<u8>,
    /// The device's app address, as it was when the device was revoked.
    pub address: Signed,
    /// When `address` expires, Unix s.
    pub expires: u64,
    pub attempts: u32,
    /// When the next push is due, Unix s.
    pub next_at: u64,
    /// When the last push was tried, Unix s; 0 before the first. A resend the device's traffic
    /// asks for waits until a minute after it (pushed forward by a `Retry-After`).
    pub last_at: u64,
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
    pub turn_prompt_id: Option<String>,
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
    /// The current turn is a launch's check turn: not mirrored, no tools.
    pub check_turn: bool,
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
    /// Who sent it: a paired device's id, or `local:<name>` (in memory only, not stored).
    pub owner: String,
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
    /// Codex: the running `exec`, by pid, start time and executable (all set, or none).
    pub exec_pid: Option<i64>,
    pub exec_start: Option<String>,
    pub exec_path: Option<String>,
    /// What was started is to be stopped; cleared once the runner has done it.
    pub stop_pending: bool,
    /// The secret of the launch's marker. Never sent to devices.
    pub secret: String,
    /// The attachments of its prompt, by id.
    pub attachments: Vec<String>,
    /// The model, effort and mode it runs with (as chosen at launch or changed since).
    pub settings: denrei_proto::LaunchSettings,
    /// Claude Code: its session is restarting with new settings.
    pub restarting: bool,
    /// Codex: the next wake switches the thread to `settings`.
    pub settings_pending: bool,
    /// Codex: the settings the thread had before the latest change, put back when the
    /// switch to `settings` fails.
    pub prev_settings: denrei_proto::LaunchSettings,
    pub created_at: i64,
    pub updated_at: i64,
}

/// An image the daemon stores (docs/spec/05-protocol.md#attachments).
#[derive(Debug, Clone, PartialEq)]
pub struct AttachmentRec {
    pub id: String,
    /// `upload` (from a device) or `agent` (an image the agent read).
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
}

#[derive(Debug, Clone)]
pub enum StoreOp {
    Session(Box<SessionRec>),
    Launch(Box<LaunchRec>),
    Attachment(Box<AttachmentRec>),
    DeleteAttachment(String),
    Prompt(PromptRec),
    Approval(ApprovalRec),
    Event(Event),
    CommandSeen {
        command_id: String,
        /// The sender's name.
        device_id: String,
        /// Who sent it: a paired device's id, or `local:<name>`.
        owner: String,
        result_json: String,
    },
    /// A device revoked: its record, the metadata that changes with it (the discovery key),
    /// and its push state dropped. `notice`, when the device is to be told, is kept.
    RevokeDevice {
        device: Box<DeviceRec>,
        meta: Vec<(String, String)>,
        notice: Option<Box<UnpairNotice>>,
    },
    /// The latest stop `owner` sent to a session, by the device's clock (`sent_at`).
    Stop {
        session_id: String,
        owner: String,
        sent_at: i64,
    },
    /// A device's decision of approval `seq` is on its way to its hook (`true`), or that
    /// is over (`false`): taken, or corrected.
    Handoff {
        session_id: String,
        seq: i64,
        open: bool,
    },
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
            "the database is from a newer denrei for Mac (schema {version}, this one reads up to {}); update denrei for Mac",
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
        // (docs/spec/09-setup-and-operations.md#upgrades).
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
                           restarting, settings_pending, prev_model, prev_effort, prev_mode, reason_detail)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18,
                           ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30, ?31)
                         ON CONFLICT (id) DO UPDATE SET state = excluded.state, reason = excluded.reason,
                           reason_detail = excluded.reason_detail,
                           short_id = excluded.short_id, session_id = excluded.session_id,
                           exec_pid = excluded.exec_pid, updated_at = excluded.updated_at,
                           stop_pending = excluded.stop_pending, prompt = excluded.prompt,
                           exec_start = excluded.exec_start, exec_path = excluded.exec_path,
                           secret = excluded.secret, model = excluded.model, effort = excluded.effort,
                           mode = excluded.mode, restarting = excluded.restarting,
                           settings_pending = excluded.settings_pending, prev_model = excluded.prev_model,
                           prev_effort = excluded.prev_effort, prev_mode = excluded.prev_mode",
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
                                .map(serde_json::Value::to_string)
                        ],
                    )?;
                }
                StoreOp::Attachment(a) => {
                    tx.execute(
                        "INSERT INTO attachments (id, kind, device_id, session_id, launch_id, file, mime, bytes,
                           sha256, received, state, width, height, thumb, source_sha256, created_at, touched_at, shown)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
                         ON CONFLICT (id) DO UPDATE SET session_id = excluded.session_id,
                           launch_id = excluded.launch_id, received = excluded.received,
                           state = excluded.state, width = excluded.width, height = excluded.height,
                           thumb = excluded.thumb, touched_at = excluded.touched_at, shown = excluded.shown",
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
                            a.shown
                        ],
                    )?;
                }
                StoreOp::DeleteAttachment(id) => {
                    tx.execute("DELETE FROM attachments WHERE id = ?1", [id])?;
                }
                StoreOp::Prompt(p) => {
                    tx.execute(
                        "INSERT INTO prompts (command_id, session_id, device_id, text, attachments, sent_at, received_at, state)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                         ON CONFLICT (command_id) DO UPDATE SET state = excluded.state",
                        params![
                            p.command_id,
                            p.session_id,
                            p.device_id,
                            p.text,
                            serde_json::to_string(&p.attachments).unwrap_or_else(|_| "[]".into()),
                            p.sent_at,
                            p.received_at,
                            p.state.as_str()
                        ],
                    )?;
                }
                StoreOp::RevokeDevice {
                    device,
                    meta,
                    notice,
                } => {
                    upsert_device(&tx, device)?;
                    let meta: Vec<(&str, &str)> =
                        meta.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
                    put_metas(&tx, &meta)?;
                    forget_push_state(&tx, &device.id)?;
                    tx.execute(
                        "DELETE FROM unpair_notices WHERE device_id = ?1",
                        [&device.id],
                    )?;
                    tx.execute(
                        "DELETE FROM outdated_devices WHERE device_id = ?1",
                        [&device.id],
                    )?;
                    if let Some(n) = notice {
                        put_unpair_notice(&tx, n)?;
                    }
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
                    turn_state, turn_gen, turn_origin, turn_prompt_id, delivery_command_id, stop_requested,
                    approval_seq, created_by, created_at, last_active_at, closed_at, last_seq,
                    transcript_path, transcript_offset, check_turn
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
                    settings_pending, prev_model, prev_effort, prev_mode, reason_detail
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
                settings_pending: r.get(26)?,
                prev_settings: denrei_proto::LaunchSettings {
                    model: r.get(27)?,
                    effort: r.get(28)?,
                    mode: r.get(29)?,
                },
            })
        })?;
        rows.collect()
    }

    pub fn load_attachments(&self) -> rusqlite::Result<Vec<AttachmentRec>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, kind, device_id, session_id, launch_id, file, mime, bytes, sha256, received,
                    state, width, height, thumb, source_sha256, created_at, touched_at, shown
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
            })
        })?;
        rows.collect()
    }

    /// Forgets launches that ended before `before` and whose session (if any) is gone.
    pub fn prune_launches(&mut self, before: i64) -> rusqlite::Result<usize> {
        self.conn.execute(
            "DELETE FROM launches WHERE state IN ('failed', 'cancelled', 'ended') AND updated_at < ?1
               AND stop_pending = 0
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
            "SELECT command_id, session_id, device_id, text, attachments, sent_at, received_at
             FROM prompts WHERE state = 'queued' ORDER BY rowid",
        )?;
        let rows = stmt.query_map([], |r| {
            let attachments: String = r.get(4)?;
            Ok(PromptRec {
                command_id: r.get(0)?,
                session_id: r.get(1)?,
                device_id: r.get(2)?,
                text: r.get(3)?,
                attachments: serde_json::from_str(&attachments).unwrap_or_default(),
                sent_at: r.get(5)?,
                received_at: r.get(6)?,
                state: PromptRowState::Queued,
                owner: String::new(),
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

    /// Approvals decided on a device whose hook never took the decision (`Handoff`).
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

    /// Whether a device not revoked is still owed the withdrawal of an approval alert of
    /// the session, or may be owed a correction of one, sent since `since` (ms).
    pub fn owes_withdrawal(&self, session_id: &str, since: i64) -> rusqlite::Result<bool> {
        self.conn
            .query_row(
                "SELECT 1 FROM alert_shown a JOIN devices d ON d.id = a.device_id
                 WHERE a.session_id = ?1 AND d.revoked_at IS NULL AND a.at >= ?2 LIMIT 1",
                params![session_id, since],
                |_| Ok(()),
            )
            .optional()
            .map(|r| r.is_some())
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

    pub fn host_addresses(&self) -> rusqlite::Result<Vec<HostAddressRec>> {
        let mut stmt = self.conn.prepare(
            "SELECT device_id, address, gen, issued_at, expires, binding_sig, discovery_key,
               acked_gen, discovery_epoch FROM host_addresses",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(HostAddressRec {
                device_id: r.get(0)?,
                address: json_col(r, 1)?,
                generation: r.get::<_, i64>(2)? as u64,
                issued_at: r.get::<_, i64>(3)? as u64,
                expires: r.get::<_, i64>(4)? as u64,
                binding_sig: r.get(5)?,
                discovery_key: r.get(6)?,
                acked_gen: r.get::<_, i64>(7)? as u64,
                discovery_epoch: r.get::<_, i64>(8)? as u64,
            })
        })?;
        rows.collect()
    }

    pub fn host_address(&self, device_id: &str) -> rusqlite::Result<Option<HostAddressRec>> {
        Ok(self
            .host_addresses()?
            .into_iter()
            .find(|a| a.device_id == device_id))
    }

    /// Writes a newly issued address together with the host-wide generation counter.
    pub fn put_host_address(&mut self, a: &HostAddressRec, gen_key: &str) -> rusqlite::Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO host_addresses (device_id, address, gen, issued_at, expires, binding_sig,
               discovery_key, acked_gen, discovery_epoch)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(device_id) DO UPDATE SET address = ?2, gen = ?3, issued_at = ?4,
               expires = ?5, binding_sig = ?6, discovery_key = ?7, acked_gen = ?8,
               discovery_epoch = ?9",
            params![
                a.device_id,
                to_json(&a.address),
                a.generation as i64,
                a.issued_at as i64,
                a.expires as i64,
                a.binding_sig,
                a.discovery_key,
                a.acked_gen as i64,
                a.discovery_epoch as i64
            ],
        )?;
        tx.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = ?2",
            params![gen_key, a.generation.to_string()],
        )?;
        tx.commit()
    }

    pub fn set_host_acked(&mut self, device_id: &str, acked: u64) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE host_addresses SET acked_gen = MAX(acked_gen, ?2) WHERE device_id = ?1",
            params![device_id, acked as i64],
        )?;
        Ok(())
    }

    pub fn device_addresses(&self, device_id: &str) -> rusqlite::Result<Vec<DeviceAddressRec>> {
        let mut stmt = self.conn.prepare(
            "SELECT device_id, slot, gen, address, expires, gone FROM device_addresses
             WHERE device_id = ?1 ORDER BY slot",
        )?;
        let rows = stmt.query_map([device_id], |r| {
            Ok(DeviceAddressRec {
                device_id: r.get(0)?,
                slot: r.get(1)?,
                generation: r.get::<_, i64>(2)? as u64,
                address: json_col(r, 3)?,
                expires: r.get::<_, i64>(4)? as u64,
                gone: r.get(5)?,
            })
        })?;
        rows.collect()
    }

    pub fn put_device_address(&mut self, a: &DeviceAddressRec) -> rusqlite::Result<()> {
        self.put_device_addresses(std::slice::from_ref(a), None)
    }

    /// Writes device addresses together, and clears the meta value `clear` (a pending
    /// enrollment) in the same transaction.
    pub fn put_device_addresses(
        &mut self,
        list: &[DeviceAddressRec],
        clear: Option<&str>,
    ) -> rusqlite::Result<()> {
        let tx = self.conn.transaction()?;
        for a in list {
            tx.execute(
                "INSERT INTO device_addresses (device_id, slot, gen, address, expires, gone)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(device_id, slot) DO UPDATE SET gen = ?3, address = ?4,
                   expires = ?5, gone = ?6",
                params![
                    a.device_id,
                    a.slot,
                    a.generation as i64,
                    to_json(&a.address),
                    a.expires as i64,
                    a.gone
                ],
            )?;
        }
        if let Some(key) = clear {
            tx.execute(
                "INSERT INTO meta (key, value) VALUES (?1, '') ON CONFLICT(key) DO UPDATE SET value = ''",
                [key],
            )?;
        }
        tx.commit()
    }

    /// A device's notification preferences, as stored.
    pub fn push_prefs(&self, device_id: &str) -> rusqlite::Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT prefs FROM push_prefs WHERE device_id = ?1",
                params![device_id],
                |r| r.get(0),
            )
            .optional()
    }

    /// The approval whose alert the device was last sent, per session, until its
    /// withdrawal is sent: `(device, session, n)`.
    pub fn alerts_shown(&self) -> rusqlite::Result<Vec<(String, String, i64)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT device_id, session_id, n FROM alert_shown WHERE withdrawn = 0")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect()
    }

    /// Withdrawals sent saying a device decided, which a correction may still replace:
    /// `(device, session, n)`.
    pub fn alerts_withdrawn(&self) -> rusqlite::Result<Vec<(String, String, i64)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT device_id, session_id, n FROM alert_shown WHERE withdrawn = 1")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect()
    }

    /// The withdrawal of approval `n` sent to a device said a device decided it.
    pub fn set_alert_withdrawn(
        &mut self,
        device_id: &str,
        session_id: &str,
        n: i64,
    ) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO alert_shown (device_id, session_id, n, at, withdrawn) VALUES (?1, ?2, ?3, ?4, 1)
             ON CONFLICT(device_id, session_id) DO UPDATE SET n = ?3, at = ?4, withdrawn = 1",
            params![device_id, session_id, n, crate::util::now_ms()],
        )?;
        Ok(())
    }

    /// Keeps (`Some`) or forgets (`None`) the approval alert shown on a device.
    pub fn set_alert_shown(
        &mut self,
        device_id: &str,
        session_id: &str,
        n: Option<i64>,
    ) -> rusqlite::Result<()> {
        match n {
            Some(n) => self.conn.execute(
                "INSERT INTO alert_shown (device_id, session_id, n, at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(device_id, session_id) DO UPDATE SET n = ?3, at = ?4, withdrawn = 0",
                params![device_id, session_id, n, crate::util::now_ms()],
            )?,
            None => self.conn.execute(
                "DELETE FROM alert_shown WHERE device_id = ?1 AND session_id = ?2",
                params![device_id, session_id],
            )?,
        };
        Ok(())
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

    pub fn put_push_prefs(&mut self, device_id: &str, prefs: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO push_prefs (device_id, prefs, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(device_id) DO UPDATE SET prefs = ?2, updated_at = ?3",
            params![device_id, prefs, crate::util::now_ms()],
        )?;
        Ok(())
    }

    /// Keeps the result of a command from a sealed push for the device's next channel.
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

    /// The revocations still to be told to their devices.
    pub fn unpair_notices(&self) -> rusqlite::Result<Vec<UnpairNotice>> {
        let mut stmt = self.conn.prepare(
            "SELECT device_id, enrollment, box_key, address, expires, attempts, next_at, last_at
             FROM unpair_notices ORDER BY next_at, device_id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(UnpairNotice {
                device_id: r.get(0)?,
                enrollment: r.get(1)?,
                box_key: r.get(2)?,
                address: json_col(r, 3)?,
                expires: r.get::<_, i64>(4)?.max(0) as u64,
                attempts: r.get::<_, i64>(5)?.clamp(0, i64::from(u32::MAX)) as u32,
                next_at: r.get::<_, i64>(6)?.max(0) as u64,
                last_at: r.get::<_, i64>(7)?.max(0) as u64,
            })
        })?;
        rows.collect()
    }

    /// Records a try of the notice for `device_id`'s enrollment `enrollment`, if it is still
    /// kept.
    pub fn unpair_notice_tried(
        &mut self,
        device_id: &str,
        enrollment: i64,
        attempts: u32,
        next_at: u64,
        last_at: u64,
    ) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE unpair_notices SET attempts = ?3, next_at = ?4, last_at = ?5
             WHERE device_id = ?1 AND enrollment = ?2",
            params![
                device_id,
                enrollment,
                i64::from(attempts),
                next_at.min(i64::MAX as u64) as i64,
                last_at.min(i64::MAX as u64) as i64
            ],
        )?;
        Ok(())
    }

    /// Forgets the notice for `device_id`, only that of `enrollment` when given. True if one
    /// was kept.
    pub fn drop_unpair_notice(
        &mut self,
        device_id: &str,
        enrollment: Option<i64>,
    ) -> rusqlite::Result<bool> {
        let n = match enrollment {
            Some(e) => self.conn.execute(
                "DELETE FROM unpair_notices WHERE device_id = ?1 AND enrollment = ?2",
                params![device_id, e],
            )?,
            None => self.conn.execute(
                "DELETE FROM unpair_notices WHERE device_id = ?1",
                [device_id],
            )?,
        };
        Ok(n > 0)
    }

    /// Forgets the host's addresses for a device and the results kept for it, and marks the
    /// device's own addresses unusable (their generations stay).
    pub fn drop_addresses(&mut self, device_id: &str) -> rusqlite::Result<()> {
        let tx = self.conn.transaction()?;
        forget_push_state(&tx, device_id)?;
        tx.commit()
    }

    /// Every Live Activity kept.
    pub fn live_activities(&self) -> rusqlite::Result<Vec<LiveRec>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {LIVE_COLUMNS} FROM live_activities ORDER BY created_at, device_id, activity"
        ))?;
        let rows = stmt.query_map([], live_rec)?;
        rows.collect()
    }

    /// A device's Live Activities.
    pub fn live_activities_of(&self, device_id: &str) -> rusqlite::Result<Vec<LiveRec>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {LIVE_COLUMNS} FROM live_activities WHERE device_id = ?1
             ORDER BY created_at, activity"
        ))?;
        let rows = stmt.query_map([device_id], live_rec)?;
        rows.collect()
    }

    /// One Live Activity, if kept.
    pub fn live_activity(
        &self,
        device_id: &str,
        activity: &str,
    ) -> rusqlite::Result<Option<LiveRec>> {
        self.conn
            .query_row(
                &format!(
                    "SELECT {LIVE_COLUMNS} FROM live_activities
                     WHERE device_id = ?1 AND activity = ?2"
                ),
                [device_id, activity],
                live_rec,
            )
            .optional()
    }

    /// The newest `limit` events of a session that decide what its Live Activities show,
    /// newest first, with only the fields that matter.
    pub fn live_facts(&self, session: &str, limit: usize) -> rusqlite::Result<Vec<FactRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT seq, kind, json_extract(body_json, '$.at'), json_extract(body_json, '$.state'),
                    json_extract(body_json, '$.gen'), json_extract(body_json, '$.tool_use_id'),
                    json_extract(body_json, '$.name')
             FROM events
             WHERE session_id = ?1 AND kind IN ('turn.updated', 'approval.requested',
               'approval.resolved', 'session.connected', 'tool.started', 'tool.finished')
             ORDER BY seq DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![session, limit as i64], |r| {
            Ok(FactRow {
                seq: r.get(0)?,
                kind: r.get(1)?,
                at: r.get::<_, Option<i64>>(2)?.unwrap_or(0),
                state: r.get(3)?,
                generation: r.get(4)?,
                tool_use_id: r.get(5)?,
                name: r.get(6)?,
            })
        })?;
        rows.collect()
    }

    /// Keeps a Live Activity, marks the device's other activities for the same session
    /// replaced, and the push-to-start reference `start` (if any) taken by it, in one
    /// transaction.
    pub fn put_live_activity(&mut self, a: &LiveRec, start: Option<&str>) -> rusqlite::Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO live_activities
               (device_id, activity, session_id, address, gen, expires, replaced, sent_json,
                created_at, ended)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(device_id, activity) DO UPDATE SET session_id = ?3, address = ?4,
               gen = ?5, expires = ?6, replaced = ?7, sent_json = ?8, ended = ?10",
            params![
                a.device_id,
                a.activity,
                a.session_id,
                a.address.as_ref().map(to_json),
                a.generation as i64,
                a.expires as i64,
                a.replaced,
                a.sent,
                a.created_at as i64,
                a.ended
            ],
        )?;
        if !a.replaced && !a.ended {
            tx.execute(
                "UPDATE live_activities SET replaced = 1
                 WHERE device_id = ?1 AND session_id = ?2 AND activity != ?3 AND ended = 0",
                params![a.device_id, a.session_id, a.activity],
            )?;
        }
        if let Some(r) = start {
            tx.execute(
                "UPDATE live_activity_starts SET activity = ?3
                 WHERE device_id = ?1 AND ref_id = ?2 AND activity IS NULL",
                params![a.device_id, r, a.activity],
            )?;
        }
        tx.commit()
    }

    /// What was pushed to a Live Activity last, through its address `sig`: kept only
    /// while that is still its address.
    pub fn set_live_sent(
        &mut self,
        device_id: &str,
        activity: &str,
        sig: &str,
        sent: &str,
    ) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE live_activities SET sent_json = ?4
             WHERE device_id = ?1 AND activity = ?2 AND json_extract(address, '$.sig') = ?3",
            params![device_id, activity, sig, sent],
        )?;
        Ok(())
    }

    /// The gateway answered `410` for the activity's address `sig`: it isn't used again.
    pub fn live_address_gone(
        &mut self,
        device_id: &str,
        activity: &str,
        sig: &str,
    ) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE live_activities SET address = NULL
             WHERE device_id = ?1 AND activity = ?2 AND json_extract(address, '$.sig') = ?3",
            params![device_id, activity, sig],
        )?;
        Ok(())
    }

    /// An activity whose `end` went (through whichever of its addresses) becomes an end
    /// marker, like one the device ended.
    pub fn ended_live_activity(
        &mut self,
        device_id: &str,
        activity: &str,
        now: u64,
        keep: usize,
    ) -> rusqlite::Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE live_activities SET address = NULL, ended = 1, sent_json = NULL,
               ended_at = COALESCE(ended_at, ?3)
             WHERE device_id = ?1 AND activity = ?2",
            params![device_id, activity, now as i64],
        )?;
        keep_ended(&tx, device_id, activity, keep)?;
        tx.commit()
    }

    /// The device ended an activity: kept as ended, without its address, so that a late
    /// token doesn't bring it back; at most `keep` of those per device, the latest ended.
    pub fn end_live_activity(
        &mut self,
        device_id: &str,
        activity: &str,
        now: u64,
        keep: usize,
    ) -> rusqlite::Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO live_activities
               (device_id, activity, session_id, address, gen, expires, created_at, ended,
                ended_at)
             VALUES (?1, ?2, '', NULL, 0, 0, ?3, 1, ?3)
             ON CONFLICT(device_id, activity) DO UPDATE SET address = NULL, ended = 1,
               sent_json = NULL, ended_at = COALESCE(ended_at, ?3)",
            params![device_id, activity, now as i64],
        )?;
        keep_ended(&tx, device_id, activity, keep)?;
        tx.commit()
    }

    /// Records that a push-to-start reference was taken by `activity`, if no other took it.
    pub fn claim_live_start(
        &mut self,
        device_id: &str,
        ref_id: &str,
        activity: &str,
    ) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE live_activity_starts SET activity = ?3
             WHERE device_id = ?1 AND ref_id = ?2 AND activity IS NULL",
            params![device_id, ref_id, activity],
        )?;
        Ok(())
    }

    /// Drops the addresses of a device's Live Activities (it paired anew). What else is
    /// kept of them (end markers, generations, push-to-start references) stays until pruned.
    pub fn drop_device_live(&mut self, device_id: &str) -> rusqlite::Result<()> {
        drop_live_addresses(&self.conn, device_id)
    }

    /// The push-to-start references kept.
    pub fn live_starts(&self) -> rusqlite::Result<Vec<LiveStartRec>> {
        let mut stmt = self.conn.prepare(
            "SELECT device_id, ref_id, session_id, created_at, activity FROM live_activity_starts
             ORDER BY created_at",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(LiveStartRec {
                device_id: r.get(0)?,
                ref_id: r.get(1)?,
                session_id: r.get(2)?,
                created_at: r.get::<_, i64>(3)? as u64,
                activity: r.get(4)?,
            })
        })?;
        rows.collect()
    }

    pub fn put_live_start(&mut self, s: &LiveStartRec) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO live_activity_starts (device_id, ref_id, session_id, created_at, activity)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(device_id, ref_id) DO UPDATE SET activity = ?5",
            params![
                s.device_id,
                s.ref_id,
                s.session_id,
                s.created_at as i64,
                s.activity
            ],
        )?;
        Ok(())
    }

    pub fn drop_live_start(&mut self, device_id: &str, ref_id: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "DELETE FROM live_activity_starts WHERE device_id = ?1 AND ref_id = ?2",
            params![device_id, ref_id],
        )?;
        Ok(())
    }

    /// Forgets Live Activities learned of (end markers: ended) at or before
    /// `activities_before`, and push-to-start
    /// references made before `starts_before` (Unix seconds).
    pub fn prune_live(
        &mut self,
        activities_before: u64,
        starts_before: u64,
    ) -> rusqlite::Result<()> {
        self.conn.execute(
            "DELETE FROM live_activities
             WHERE (ended = 0 AND created_at <= ?1)
                OR (ended = 1 AND COALESCE(ended_at, created_at) <= ?1)",
            [activities_before as i64],
        )?;
        self.conn.execute(
            "DELETE FROM live_activity_starts WHERE created_at < ?1",
            [starts_before as i64],
        )?;
        Ok(())
    }

    /// Revokes a device: its record, the meta value replaced with it (the discovery key) and
    /// the end of its push state, in one transaction.
    /// Writes a revoked device with the `meta` values that change with it, and forgets its
    /// push state, in one transaction.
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
        tx.execute("DELETE FROM alert_shown WHERE session_id = ?1", [id])?;
        tx.execute("DELETE FROM handoffs WHERE session_id = ?1", [id])?;
        tx.execute("DELETE FROM stops WHERE session_id = ?1", [id])?;
        tx.execute("DELETE FROM events WHERE session_id = ?1", [id])?;
        tx.execute("DELETE FROM prompts WHERE session_id = ?1", [id])?;
        tx.execute("DELETE FROM approvals WHERE session_id = ?1", [id])?;
        tx.execute("DELETE FROM sessions WHERE id = ?1", [id])?;
        tx.commit()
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

/// Keeps the latest `keep` end markers of a device's Live Activities, `latest` (the one
/// just ended) always among them.
fn keep_ended(
    tx: &rusqlite::Transaction<'_>,
    device_id: &str,
    latest: &str,
    keep: usize,
) -> rusqlite::Result<()> {
    tx.execute(
        "DELETE FROM live_activities WHERE device_id = ?1 AND ended = 1 AND activity != ?3
           AND activity NOT IN
           (SELECT activity FROM live_activities
            WHERE device_id = ?1 AND ended = 1 AND activity != ?3
            ORDER BY COALESCE(ended_at, created_at) DESC, rowid DESC LIMIT ?2)",
        params![device_id, keep.saturating_sub(1) as i64, latest],
    )?;
    Ok(())
}

fn forget_push_state(tx: &rusqlite::Transaction<'_>, device_id: &str) -> rusqlite::Result<()> {
    tx.execute(
        "DELETE FROM host_addresses WHERE device_id = ?1",
        [device_id],
    )?;
    tx.execute(
        "UPDATE device_addresses SET gone = 1 WHERE device_id = ?1",
        [device_id],
    )?;
    tx.execute(
        "DELETE FROM sealed_results WHERE device_id = ?1",
        [device_id],
    )?;
    tx.execute("DELETE FROM alert_shown WHERE device_id = ?1", [device_id])?;
    // What else is kept of its Live Activities (end markers, generations) stays until
    // pruned, so that a late token can't bring one back.
    drop_live_addresses(tx, device_id)
}

fn put_unpair_notice(tx: &rusqlite::Transaction<'_>, n: &UnpairNotice) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO unpair_notices
           (device_id, enrollment, box_key, address, expires, attempts, next_at, last_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(device_id) DO UPDATE SET enrollment = ?2, box_key = ?3, address = ?4,
           expires = ?5, attempts = ?6, next_at = ?7, last_at = ?8",
        params![
            n.device_id,
            n.enrollment,
            n.box_key,
            to_json(&n.address),
            n.expires.min(i64::MAX as u64) as i64,
            i64::from(n.attempts),
            n.next_at.min(i64::MAX as u64) as i64,
            n.last_at.min(i64::MAX as u64) as i64
        ],
    )?;
    Ok(())
}

fn drop_live_addresses(conn: &Connection, device_id: &str) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE live_activities SET address = NULL WHERE device_id = ?1",
        [device_id],
    )?;
    Ok(())
}

const LIVE_COLUMNS: &str = "device_id, activity, session_id, address, gen, expires, replaced, \
                            sent_json, created_at, ended";

fn live_rec(r: &Row<'_>) -> rusqlite::Result<LiveRec> {
    let address: Option<String> = r.get(3)?;
    Ok(LiveRec {
        device_id: r.get(0)?,
        activity: r.get(1)?,
        session_id: r.get(2)?,
        address: address.and_then(|a| serde_json::from_str(&a).ok()),
        generation: r.get::<_, i64>(4)? as u64,
        expires: r.get::<_, i64>(5)? as u64,
        replaced: r.get(6)?,
        sent: r.get(7)?,
        created_at: r.get::<_, i64>(8)? as u64,
        ended: r.get(9)?,
    })
}

fn to_json<T: Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

fn json_col<T: DeserializeOwned>(r: &Row<'_>, i: usize) -> rusqlite::Result<T> {
    let text: String = r.get(i)?;
    serde_json::from_str(&text).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(i, rusqlite::types::Type::Text, Box::new(e))
    })
}

fn upsert_session(tx: &rusqlite::Transaction<'_>, s: &SessionRec) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO sessions (id, agent, agent_session_id, cwd, label, surface, status, rc, rc_epoch, rc_epoch_at,
           synced, turn_state, turn_gen, turn_origin, turn_prompt_id, delivery_command_id, stop_requested,
           approval_seq, created_by, created_at, last_active_at, closed_at, last_seq, transcript_path, transcript_offset,
           check_turn)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26)
         ON CONFLICT (id) DO UPDATE SET cwd = excluded.cwd, label = excluded.label, surface = excluded.surface,
           status = excluded.status, rc = excluded.rc, rc_epoch = excluded.rc_epoch, rc_epoch_at = excluded.rc_epoch_at,
           synced = excluded.synced, turn_state = excluded.turn_state, turn_gen = excluded.turn_gen,
           turn_origin = excluded.turn_origin, turn_prompt_id = excluded.turn_prompt_id,
           delivery_command_id = excluded.delivery_command_id, stop_requested = excluded.stop_requested,
           approval_seq = excluded.approval_seq, last_active_at = excluded.last_active_at,
           closed_at = excluded.closed_at, last_seq = excluded.last_seq,
           transcript_path = excluded.transcript_path, transcript_offset = excluded.transcript_offset,
           check_turn = excluded.check_turn",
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
            s.turn_prompt_id,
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
            s.check_turn,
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
        turn_prompt_id: r.get(14)?,
        delivery_command_id: r.get(15)?,
        stop_requested: r.get(16)?,
        approval_seq: r.get(17)?,
        created_by: enum_from(&r.get::<_, String>(18)?)?,
        created_at: r.get(19)?,
        last_active_at: r.get(20)?,
        closed_at: r.get(21)?,
        last_seq: r.get(22)?,
        transcript_path: r.get(23)?,
        transcript_offset: r.get::<_, i64>(24)?.max(0) as u64,
        check_turn: r.get(25)?,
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
            turn_prompt_id: Some("p".into()),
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
            check_turn: true,
        }
    }

    #[test]
    fn an_address_kept_before_discovery_epochs_reads_as_epoch_0() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("denrei.db");
        {
            let conn = Connection::open(&path).unwrap();
            for sql in &MIGRATIONS[..3] {
                conn.execute_batch(sql).unwrap();
            }
            conn.pragma_update(None, "user_version", 3).unwrap();
            conn.execute(
                "INSERT INTO host_addresses (device_id, address, gen, issued_at, expires,
                   binding_sig, discovery_key) VALUES ('d', '{\"body\":\"b\",\"sig\":\"s\"}',
                   4, 1, 2, 'bs', 'k')",
                [],
            )
            .unwrap();
        }
        let mut store = Store::open(&path).unwrap();
        let a = store.host_address("d").unwrap().unwrap();
        assert_eq!((a.generation, a.discovery_epoch), (4, 0));
        let a = HostAddressRec {
            discovery_epoch: 3,
            ..a
        };
        store.put_host_address(&a, "gen").unwrap();
        assert_eq!(store.host_address("d").unwrap().unwrap().discovery_epoch, 3);
    }

    /// A database a newer denrei migrated (the Mac app was downgraded) isn't opened, and is
    /// left as it was: nothing is read with the older schema, and nothing is migrated.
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
                "the database is from a newer denrei for Mac (schema {newer}, this one reads up to {}); update denrei for Mac",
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
            err.starts_with("the database is from a newer denrei for Mac"),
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
                StoreOp::Event(ev.clone()),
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
    fn finds_an_approvals_resolution_and_keeps_alerts_shown() {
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
        ops.extend((1..=150).map(|n| StoreOp::Event(resolved(n, n))));
        store.apply(&ops).unwrap();
        assert_eq!(
            store.approval_resolution("claude:1", 1).unwrap(),
            Some(resolved(1, 1)),
            "older than the latest 100 too"
        );
        assert_eq!(store.approval_resolution("claude:1", 151).unwrap(), None);
        let mut d = DeviceRec {
            id: "d".into(),
            name: "phone".into(),
            model: "test".into(),
            sign_key: vec![],
            box_key: vec![],
            added_at: 0,
            revoked_at: None,
            last_seen_at: None,
        };
        store.put_device(&d).unwrap();
        store.set_alert_shown("d", "claude:1", Some(4)).unwrap();
        store.set_alert_shown("d", "claude:1", Some(5)).unwrap();
        assert_eq!(
            store.alerts_shown().unwrap(),
            vec![("d".into(), "claude:1".into(), 5)]
        );
        // A withdrawal still owed keeps the session, unless it is old or the device revoked.
        assert!(store.owes_withdrawal("claude:1", 0).unwrap());
        assert!(!store.owes_withdrawal("claude:1", i64::MAX).unwrap());
        d.revoked_at = Some(1);
        store.put_device(&d).unwrap();
        assert!(!store.owes_withdrawal("claude:1", 0).unwrap());
        d.revoked_at = None;
        store.put_device(&d).unwrap();
        // Once withdrawn (saying a device decided), a correction may still be owed.
        store.set_alert_withdrawn("d", "claude:1", 5).unwrap();
        assert!(store.owes_withdrawal("claude:1", 0).unwrap());
        assert!(store.alerts_shown().unwrap().is_empty());
        assert_eq!(
            store.alerts_withdrawn().unwrap(),
            vec![("d".into(), "claude:1".into(), 5)]
        );
        store.set_alert_shown("d", "claude:1", Some(5)).unwrap();
        // A purge forgets them and raises where new sessions start.
        store.purge_session("claude:1").unwrap();
        assert!(store.alerts_shown().unwrap().is_empty());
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
    fn live_activities_of_schema_14_get_end_markers() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("denrei.db");
        {
            let conn = Connection::open(&path).unwrap();
            for sql in &MIGRATIONS[..14] {
                conn.execute_batch(sql).unwrap();
            }
            conn.pragma_update(None, "user_version", 14).unwrap();
            conn.execute_batch(
                "INSERT INTO live_activities (device_id, activity, session_id, address, gen,
                   expires, created_at) VALUES ('d', 'A', 'claude:s', NULL, 1, 0, 100);
                 INSERT INTO live_activity_starts (device_id, ref_id, session_id, created_at, used)
                   VALUES ('d', 'r1', 'claude:s', 100, 1), ('d', 'r2', 'claude:s', 100, 0);",
            )
            .unwrap();
        }
        let mut store = Store::open(&path).unwrap();
        let a = store.live_activities().unwrap();
        assert_eq!((a.len(), a[0].ended), (1, false));
        let starts = store.live_starts().unwrap();
        // A used reference counts as taken, by no activity known.
        assert_eq!(starts[0].activity.as_deref(), Some(""));
        assert_eq!(starts[1].activity, None);
        // Markers are kept by when they ended, the latest.
        store.end_live_activity("d", "A", 1_000, 2).unwrap();
        store.end_live_activity("d", "B", 900, 2).unwrap();
        store.end_live_activity("d", "C", 1_100, 2).unwrap();
        let kept: Vec<String> = store
            .live_activities()
            .unwrap()
            .into_iter()
            .map(|a| a.activity)
            .collect();
        assert_eq!(kept, ["A", "C"]);
        // Forgotten 8 hours after they ended, not after they were learned of.
        store.prune_live(999, 0).unwrap();
        assert_eq!(store.live_activities().unwrap().len(), 2);
        store.prune_live(1_000, 0).unwrap();
        assert_eq!(store.live_activities().unwrap().len(), 1);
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
}
