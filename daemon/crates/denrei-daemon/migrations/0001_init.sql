-- Schema version 1: sessions, instructions, approvals, the event log and processed commands.
-- Devices, attachments, launches and the push outbox are added by the milestones that use them.

CREATE TABLE sessions (
  id                  TEXT PRIMARY KEY,    -- 'claude:<session_id>' / 'codex:<thread id>'
  agent               TEXT NOT NULL,       -- claude | codex
  agent_session_id    TEXT NOT NULL,
  cwd                 TEXT NOT NULL,
  label               TEXT,
  surface             TEXT NOT NULL,       -- terminal | desktop | launched
  status              TEXT NOT NULL,       -- active | closed
  rc                  INTEGER NOT NULL,    -- 1 = on
  rc_epoch            INTEGER NOT NULL,    -- +1 on each rc on
  rc_epoch_at         INTEGER NOT NULL,    -- when the current epoch began
  synced              INTEGER NOT NULL,
  turn_state          TEXT NOT NULL,       -- idle | running | awaiting_approval | stopping
  turn_gen            INTEGER NOT NULL,
  turn_origin         TEXT,                -- pc | device
  turn_prompt_id      TEXT,
  delivery_command_id TEXT,                -- instruction acknowledged by the hook, no later hook seen yet
  stop_requested      INTEGER NOT NULL DEFAULT 0,
  approval_seq        INTEGER NOT NULL DEFAULT 0,
  created_by          TEXT NOT NULL,       -- pc | device
  created_at          INTEGER NOT NULL,
  last_active_at      INTEGER NOT NULL,
  closed_at           INTEGER,
  last_seq            INTEGER NOT NULL DEFAULT 0,
  transcript_path     TEXT,
  transcript_offset   INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE prompts (
  command_id    TEXT PRIMARY KEY,          -- device-generated, for idempotency
  session_id    TEXT NOT NULL,
  device_id     TEXT NOT NULL,
  text          TEXT NOT NULL,
  attachments   TEXT NOT NULL,             -- JSON list of attachment ids
  sent_at       INTEGER NOT NULL,
  received_at   INTEGER NOT NULL,
  state         TEXT NOT NULL              -- queued | delivered | discarded | rejected
);
CREATE INDEX prompts_session ON prompts (session_id, state);

CREATE TABLE approvals (
  session_id     TEXT NOT NULL,
  seq            INTEGER NOT NULL,
  turn_gen       INTEGER NOT NULL,
  tool_use_id    TEXT,
  tool_name      TEXT NOT NULL,
  input_json     TEXT NOT NULL,
  suggestions    TEXT,
  status         TEXT NOT NULL,            -- pending | allowed | denied | expired
  device_open    INTEGER NOT NULL,
  decided_by     TEXT,                     -- device id | pc
  decision       TEXT,                     -- allow | allow_session | deny
  reason         TEXT,
  expires_at     INTEGER NOT NULL,
  PRIMARY KEY (session_id, seq)
);

CREATE TABLE events (
  session_id    TEXT NOT NULL,             -- '' for host-wide events
  seq           INTEGER NOT NULL,
  kind          TEXT NOT NULL,
  body_json     TEXT NOT NULL,             -- the whole event, already masked
  created_at    INTEGER NOT NULL,
  PRIMARY KEY (session_id, seq)
);

CREATE TABLE commands_seen (
  command_id    TEXT PRIMARY KEY,
  device_id     TEXT NOT NULL,
  result_json   TEXT NOT NULL,
  seen_at       INTEGER NOT NULL
);
