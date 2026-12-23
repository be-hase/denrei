-- The instructions delivered to a session's agent that its transcript cursor may not have
-- passed yet, by the key of their text (a JSON list of numbers): a catch-up doesn't show
-- one of them as the PC's prompt (docs/spec/02-agent-adapters.md#mirroring).
ALTER TABLE sessions ADD COLUMN transcript_echoes TEXT;
