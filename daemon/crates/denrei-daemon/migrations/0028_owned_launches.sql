-- A launch whose conversation the daemon runs itself
-- (docs/spec/02-agent-adapters.md#launching-sessions-from-a-device): Claude Code in a process
-- of its own, Codex as a client of its thread on the resident app-server. Codex rows use this
-- column and `owned_started` (0029) as Claude Code rows do. Launches without it ran with
-- `claude --bg` or `codex exec`.
ALTER TABLE launches ADD COLUMN owned INTEGER NOT NULL DEFAULT 0;
