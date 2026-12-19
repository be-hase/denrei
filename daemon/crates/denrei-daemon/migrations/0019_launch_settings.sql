-- Schema version 19: the settings a device chose for a launched session, or changed to since
-- (docs/spec/02-agent-adapters.md#settings): each one NULL for the agent's default. Claude
-- Code: whether the session is restarting with new settings. Codex: whether the next wake
-- switches the thread to them, and the settings it had before (put back if that fails).
ALTER TABLE launches ADD COLUMN model TEXT;
ALTER TABLE launches ADD COLUMN effort TEXT;
ALTER TABLE launches ADD COLUMN mode TEXT;
ALTER TABLE launches ADD COLUMN restarting INTEGER NOT NULL DEFAULT 0;
ALTER TABLE launches ADD COLUMN settings_pending INTEGER NOT NULL DEFAULT 0;
ALTER TABLE launches ADD COLUMN prev_model TEXT;
ALTER TABLE launches ADD COLUMN prev_effort TEXT;
ALTER TABLE launches ADD COLUMN prev_mode TEXT;
