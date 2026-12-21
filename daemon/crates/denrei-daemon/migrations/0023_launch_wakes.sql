-- Schema version 23: Claude Code: a wake (docs/spec/02-agent-adapters.md#waking-a-claude-session)
-- has stopped, or is stopping, the session's process to resume it. A restart of the daemon
-- meanwhile keeps the session connected: the old process's end doesn't close it, and the
-- resumed session's marked prompt still binds it back.
ALTER TABLE launches ADD COLUMN waking INTEGER NOT NULL DEFAULT 0;
