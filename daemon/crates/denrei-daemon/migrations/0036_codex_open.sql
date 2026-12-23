-- A Codex launch's thread the daemon has open, or last had: something the session started may
-- run in it. Set as the thread is opened, and cleared once it was let go of with nothing
-- running, or its End was confirmed (docs/spec/02-agent-adapters.md#codex-1). One whose
-- session shows a turn has it open already.
ALTER TABLE launches ADD COLUMN codex_open INTEGER NOT NULL DEFAULT 0;
UPDATE launches SET codex_open = 1 WHERE agent = 'codex' AND state = 'bound'
  AND session_id IN (SELECT id FROM sessions WHERE turn_state <> 'idle');
