-- Schema version 24: the slash command an instruction runs (`prompt.send` with `command`),
-- as JSON (`{"name": "hello", "args": "Carol"}`), so a queued one is still shown as a
-- command after a restart of the daemon.
ALTER TABLE prompts ADD COLUMN command TEXT;

-- Why a launch is restarting (`settings` or `compact`), so a restart of the daemon in the
-- middle of one says which failed.
ALTER TABLE launches ADD COLUMN restart_reason TEXT;
