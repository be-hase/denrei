-- The agent's own title for a session (Claude Code's session title, or a launch's own),
-- shown when the user hasn't renamed it.
ALTER TABLE sessions ADD COLUMN title TEXT;

-- A launch that continues a conversation: the agent's id of it (a Claude Code session id,
-- a Codex thread id).
ALTER TABLE launches ADD COLUMN resume TEXT;
