-- The transcript file a session's offset is in, by identity (`dev:ino`): the daemon reads
-- what wasn't mirrored from that offset only while the file is still that one
-- (docs/spec/02-agent-adapters.md#mirroring).
ALTER TABLE sessions ADD COLUMN transcript_file TEXT;
