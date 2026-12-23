-- The commands and subagents that ran beside a session's turns, running or ended, with the end
-- of what each wrote (masked), for a device to look at
-- (docs/spec/02-agent-adapters.md#subagents-and-background-tasks). The latest 50 that ended are
-- kept per session, and go with it.
CREATE TABLE tasks (
  session_id TEXT NOT NULL,
  id TEXT NOT NULL,
  kind TEXT NOT NULL,
  state TEXT NOT NULL,
  title TEXT NOT NULL,
  command TEXT,
  agent_type TEXT,
  by TEXT,
  started_at INTEGER,
  ended_at INTEGER,
  exit INTEGER,
  output TEXT,
  output_truncated INTEGER NOT NULL DEFAULT 0,
  output_binary INTEGER NOT NULL DEFAULT 0,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (session_id, id)
);
