-- A Claude Code launch whose conversation the daemon runs in a process of its own
-- (docs/spec/02-agent-adapters.md#claude-code-1). Launches without it ran with `claude --bg`.
ALTER TABLE launches ADD COLUMN owned INTEGER NOT NULL DEFAULT 0;
