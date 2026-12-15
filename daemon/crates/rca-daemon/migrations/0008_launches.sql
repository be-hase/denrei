-- Schema version 8: sessions launched from devices (docs/spec/02-agent-adapters.md#launching-sessions-from-a-device).
CREATE TABLE launches (
  id           TEXT PRIMARY KEY,          -- 8 characters, in the marker [rca <id>]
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
  stop_pending INTEGER NOT NULL DEFAULT 0, -- what was started is to be stopped (retried after a restart)
  created_at   INTEGER NOT NULL,
  updated_at   INTEGER NOT NULL
);
CREATE INDEX launches_session ON launches (session_id);
