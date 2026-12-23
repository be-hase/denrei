-- The database of a denrei 0.1.4 daemon that was killed: sessions of terminals attached with
-- the agent plugins, each connected but the one turned off (a turn running, one waiting for an
-- approval, one idle, and Codex's). Dumped with sqlite3; paths replaced.
PRAGMA user_version = 26;
BEGIN TRANSACTION;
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
INSERT INTO "approvals" VALUES('claude:approval',1,1,'t2','Bash','{"command":"ls"}',NULL,'pending',1,NULL,NULL,NULL,1798625087489);
CREATE TABLE attachments (
  id            TEXT PRIMARY KEY,
  kind          TEXT NOT NULL,           -- upload | agent
  device_id     TEXT,                    -- the uploading device (uploads)
  session_id    TEXT,                    -- once used by a session, or the agent's session
  launch_id     TEXT,                    -- used by a launch.start
  file          TEXT NOT NULL,           -- name in the attachments directory
  mime          TEXT NOT NULL,
  bytes         INTEGER NOT NULL,
  sha256        TEXT NOT NULL,           -- hex
  received      INTEGER NOT NULL,        -- bytes written so far
  state         TEXT NOT NULL,           -- uploading | ready
  width         INTEGER,
  height        INTEGER,
  thumb         TEXT,                    -- base64 JPEG preview
  source_sha256 TEXT,                    -- agent images: the content they were made from
  created_at    INTEGER NOT NULL,
  touched_at    INTEGER NOT NULL         -- last upload step or use
, shown INTEGER NOT NULL DEFAULT 0);
CREATE TABLE commands_seen (
  command_id    TEXT PRIMARY KEY,
  device_id     TEXT NOT NULL,
  result_json   TEXT NOT NULL,
  seen_at       INTEGER NOT NULL
, owner TEXT);
CREATE TABLE devices (
  id          TEXT PRIMARY KEY,    -- base32 device id (from the signing key)
  name        TEXT NOT NULL,
  model       TEXT NOT NULL,
  sign_key    BLOB NOT NULL,       -- 65-byte uncompressed SEC1
  box_key     BLOB NOT NULL,       -- 65-byte uncompressed SEC1, for sealed pushes
  added_at    INTEGER NOT NULL,
  revoked_at  INTEGER,
  last_seen_at INTEGER
);
CREATE TABLE events (
  session_id    TEXT NOT NULL,             -- '' for host-wide events
  seq           INTEGER NOT NULL,
  kind          TEXT NOT NULL,
  body_json     TEXT NOT NULL,             -- the whole event, already masked
  created_at    INTEGER NOT NULL,
  PRIMARY KEY (session_id, seq)
);
INSERT INTO "events" VALUES('claude:idle',1,'session.connected','{"s":"claude:idle","seq":1,"at":1798020287412,"kind":"session.connected","by":"pc"}',1798020287412);
INSERT INTO "events" VALUES('claude:idle',2,'turn.updated','{"s":"claude:idle","seq":2,"at":1798020287412,"kind":"turn.updated","state":"running","gen":1,"origin":"pc"}',1798020287412);
INSERT INTO "events" VALUES('claude:idle',3,'session.updated','{"s":"claude:idle","seq":3,"at":1798020287412,"kind":"session.updated","id":"claude:idle","agent":"claude","cwd":"/Users/u/app","surface":"terminal","rc":true,"status":"active","turn":"running","synced":true,"queue":0,"last_seq":2}',1798020287412);
INSERT INTO "events" VALUES('claude:running',1,'session.connected','{"s":"claude:running","seq":1,"at":1798020287424,"kind":"session.connected","by":"pc"}',1798020287424);
INSERT INTO "events" VALUES('claude:running',2,'turn.updated','{"s":"claude:running","seq":2,"at":1798020287424,"kind":"turn.updated","state":"running","gen":1,"origin":"pc"}',1798020287424);
INSERT INTO "events" VALUES('claude:running',3,'session.updated','{"s":"claude:running","seq":3,"at":1798020287424,"kind":"session.updated","id":"claude:running","agent":"claude","cwd":"/Users/u/app","surface":"terminal","rc":true,"status":"active","turn":"running","synced":true,"queue":0,"last_seq":2}',1798020287424);
INSERT INTO "events" VALUES('claude:off',1,'session.connected','{"s":"claude:off","seq":1,"at":1798020287436,"kind":"session.connected","by":"pc"}',1798020287436);
INSERT INTO "events" VALUES('claude:off',2,'turn.updated','{"s":"claude:off","seq":2,"at":1798020287436,"kind":"turn.updated","state":"running","gen":1,"origin":"pc"}',1798020287436);
INSERT INTO "events" VALUES('claude:off',3,'session.updated','{"s":"claude:off","seq":3,"at":1798020287436,"kind":"session.updated","id":"claude:off","agent":"claude","cwd":"/Users/u/app","surface":"terminal","rc":true,"status":"active","turn":"running","synced":true,"queue":0,"last_seq":2}',1798020287436);
INSERT INTO "events" VALUES('claude:approval',1,'session.connected','{"s":"claude:approval","seq":1,"at":1798020287447,"kind":"session.connected","by":"pc"}',1798020287447);
INSERT INTO "events" VALUES('claude:approval',2,'turn.updated','{"s":"claude:approval","seq":2,"at":1798020287447,"kind":"turn.updated","state":"running","gen":1,"origin":"pc"}',1798020287447);
INSERT INTO "events" VALUES('claude:approval',3,'session.updated','{"s":"claude:approval","seq":3,"at":1798020287447,"kind":"session.updated","id":"claude:approval","agent":"claude","cwd":"/Users/u/app","surface":"terminal","rc":true,"status":"active","turn":"running","synced":true,"queue":0,"last_seq":2}',1798020287447);
INSERT INTO "events" VALUES('codex:cx',1,'session.connected','{"s":"codex:cx","seq":1,"at":1798020287460,"kind":"session.connected","by":"pc"}',1798020287460);
INSERT INTO "events" VALUES('codex:cx',2,'turn.updated','{"s":"codex:cx","seq":2,"at":1798020287460,"kind":"turn.updated","state":"running","gen":1,"origin":"pc"}',1798020287460);
INSERT INTO "events" VALUES('codex:cx',3,'session.updated','{"s":"codex:cx","seq":3,"at":1798020287460,"kind":"session.updated","id":"codex:cx","agent":"codex","cwd":"/Users/u/app","surface":"terminal","rc":true,"status":"active","turn":"running","synced":true,"queue":0,"last_seq":2}',1798020287460);
INSERT INTO "events" VALUES('claude:idle',4,'turn.updated','{"s":"claude:idle","seq":4,"at":1798020287471,"kind":"turn.updated","state":"idle","gen":1,"origin":"pc"}',1798020287471);
INSERT INTO "events" VALUES('claude:idle',5,'session.updated','{"s":"claude:idle","seq":5,"at":1798020287471,"kind":"session.updated","id":"claude:idle","agent":"claude","cwd":"/Users/u/app","surface":"terminal","rc":true,"status":"active","turn":"idle","synced":true,"queue":0,"last_seq":4}',1798020287471);
INSERT INTO "events" VALUES('claude:running',4,'tool.started','{"s":"claude:running","seq":4,"at":1798020287471,"kind":"tool.started","tool_use_id":"t1","name":"Bash","summary":"Bash: ls","input":{"command":"ls"}}',1798020287471);
INSERT INTO "events" VALUES('claude:approval',4,'tool.started','{"s":"claude:approval","seq":4,"at":1798020287478,"kind":"tool.started","tool_use_id":"t2","name":"Bash","summary":"Bash: ls","input":{"command":"ls"}}',1798020287478);
INSERT INTO "events" VALUES('claude:approval',5,'approval.requested','{"s":"claude:approval","seq":5,"at":1798020287489,"kind":"approval.requested","n":1,"tool":"Bash","summary":"Bash: ls","input":{"command":"ls"},"command":"ls","cwd":"/Users/u/app","options":["allow","allow_session","deny"],"wait_until":1798625087489,"displayable":true,"digest":"TPKWEaZpNIYvKaz8yBfjC5BcGrc9XmWDFBPra0VNSds"}',1798020287489);
INSERT INTO "events" VALUES('claude:approval',6,'turn.updated','{"s":"claude:approval","seq":6,"at":1798020287489,"kind":"turn.updated","state":"awaiting_approval","gen":1,"origin":"pc"}',1798020287489);
INSERT INTO "events" VALUES('claude:approval',7,'session.updated','{"s":"claude:approval","seq":7,"at":1798020287489,"kind":"session.updated","id":"claude:approval","agent":"claude","cwd":"/Users/u/app","surface":"terminal","rc":true,"status":"active","turn":"awaiting_approval","synced":true,"queue":0,"last_seq":6}',1798020287489);
INSERT INTO "events" VALUES('claude:off',4,'session.disconnected','{"s":"claude:off","seq":4,"at":1798020287489,"kind":"session.disconnected","by":"pc","reason":"turned off at the PC","detail":{"code":"turned_off_at_pc"}}',1798020287489);
INSERT INTO "events" VALUES('claude:off',5,'turn.updated','{"s":"claude:off","seq":5,"at":1798020287489,"kind":"turn.updated","state":"idle","gen":1,"origin":"pc"}',1798020287489);
INSERT INTO "events" VALUES('claude:off',6,'session.updated','{"s":"claude:off","seq":6,"at":1798020287489,"kind":"session.updated","id":"claude:off","agent":"claude","cwd":"/Users/u/app","surface":"terminal","rc":false,"status":"active","turn":"idle","synced":true,"queue":0,"last_seq":5}',1798020287489);
CREATE TABLE handoffs (
  session_id TEXT NOT NULL,
  seq        INTEGER NOT NULL,
  PRIMARY KEY (session_id, seq)
);
CREATE TABLE launches (
  id           TEXT PRIMARY KEY,          -- 8 characters, in the marker [denrei <id>]
  device_id    TEXT NOT NULL,
  device_name  TEXT NOT NULL,
  command_id   TEXT NOT NULL UNIQUE,      -- of launch.start; the prompt's command_id too
  agent        TEXT NOT NULL,             -- claude | codex
  path         TEXT NOT NULL,             -- the candidate the device named
  cwd          TEXT NOT NULL,             -- where the agent was started (resolved)
  worktree     INTEGER NOT NULL,
  prompt       TEXT NOT NULL,
  sent_at      INTEGER NOT NULL,
  state        TEXT NOT NULL,             -- starting | bound | failed | cancelled | ended
  reason       TEXT,
  short_id     TEXT,                      -- claude --bg short id
  session_id   TEXT,                      -- once bound
  exec_pid     INTEGER,                   -- Codex: the exec process while it runs
  created_at   INTEGER NOT NULL,
  updated_at   INTEGER NOT NULL
, stop_pending INTEGER NOT NULL DEFAULT 0, secret TEXT NOT NULL DEFAULT '', exec_start TEXT, exec_path TEXT, attachments TEXT NOT NULL DEFAULT '[]', model TEXT, effort TEXT, mode TEXT, restarting INTEGER NOT NULL DEFAULT 0, settings_pending INTEGER NOT NULL DEFAULT 0, prev_model TEXT, prev_effort TEXT, prev_mode TEXT, reason_detail TEXT, waking INTEGER NOT NULL DEFAULT 0, restart_reason TEXT, restart_stopping INTEGER NOT NULL DEFAULT 0, mode_unknown INTEGER NOT NULL DEFAULT 0);
CREATE TABLE meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
INSERT INTO "meta" VALUES('local_port','53548');
CREATE TABLE outdated_devices (
  device_id  TEXT PRIMARY KEY,
  enrollment INTEGER NOT NULL,  -- the refused enrollment's added_at
  too_old    TEXT NOT NULL      -- the side that was too old: 'device' or 'mac'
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
, command TEXT);
CREATE TABLE "sealed_results" (
  command_id   TEXT NOT NULL,
  device_id    TEXT NOT NULL,
  result_json  TEXT NOT NULL,
  at           INTEGER NOT NULL,     -- ms since the Unix epoch
  PRIMARY KEY (device_id, command_id)
);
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
, check_turn INTEGER NOT NULL DEFAULT 0);
INSERT INTO "sessions" VALUES('claude:idle','claude','idle','/Users/u/app',NULL,'terminal','active',1,1,1798020287412,1,'idle',1,'pc','p0',NULL,0,0,'pc',1798020287412,1798020287471,NULL,5,NULL,9223372036854775807,0);
INSERT INTO "sessions" VALUES('claude:running','claude','running','/Users/u/app',NULL,'terminal','active',1,1,1798020287424,1,'running',1,'pc','p0',NULL,0,0,'pc',1798020287424,1798020287471,NULL,4,NULL,9223372036854775807,0);
INSERT INTO "sessions" VALUES('claude:off','claude','off','/Users/u/app',NULL,'terminal','active',0,1,1798020287435,1,'idle',1,'pc','p0',NULL,0,0,'pc',1798020287435,1798020287489,NULL,6,NULL,9223372036854775807,0);
INSERT INTO "sessions" VALUES('claude:approval','claude','approval','/Users/u/app',NULL,'terminal','active',1,1,1798020287447,1,'awaiting_approval',1,'pc','p0',NULL,0,1,'pc',1798020287447,1798020287489,NULL,7,NULL,9223372036854775807,0);
INSERT INTO "sessions" VALUES('codex:cx','codex','cx','/Users/u/app',NULL,'terminal','active',1,1,1798020287460,1,'running',1,'pc','p0',NULL,0,0,'pc',1798020287460,1798020287460,NULL,3,NULL,9223372036854775807,0);
CREATE TABLE signal_ids (
  id    BLOB PRIMARY KEY, -- 16 bytes
  until INTEGER NOT NULL  -- Unix s
);
CREATE TABLE stops (
  session_id TEXT NOT NULL,
  owner      TEXT NOT NULL, -- a paired device's id, or local:<name>
  sent_at    INTEGER NOT NULL,
  PRIMARY KEY (session_id, owner)
);
CREATE INDEX prompts_session ON prompts (session_id, state);
CREATE INDEX launches_session ON launches (session_id);
CREATE INDEX attachments_session ON attachments (session_id);
CREATE INDEX events_diffs ON events (session_id, seq)
  WHERE kind = 'tool.started' AND body_json LIKE '%"diff"%';
COMMIT;
