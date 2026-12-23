-- What the turns of a Codex launch's thread started that may outlive them (commands and
-- subagents), each with its turn and whose that is, as a JSON array: Codex doesn't say, so it
-- is known only from when each started (docs/spec/02-agent-adapters.md#what-outlives-a-turn).
ALTER TABLE launches ADD COLUMN codex_work TEXT NOT NULL DEFAULT '[]';
-- A thread opened by a daemon that let go of it without looking at what it ran: End asks Codex
-- once, as for one the daemon has open.
ALTER TABLE launches ADD COLUMN codex_check INTEGER NOT NULL DEFAULT 0;
UPDATE launches SET codex_check = 1
  WHERE agent = 'codex' AND state = 'bound' AND owned = 1 AND owned_started = 1;
