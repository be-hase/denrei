-- The offset at which a reply at the Mac goes on whose prompt devices were shown: a catch-up
-- from there shows the rest of it (docs/spec/02-agent-adapters.md#mirroring).
ALTER TABLE sessions ADD COLUMN transcript_reply_at INTEGER;
