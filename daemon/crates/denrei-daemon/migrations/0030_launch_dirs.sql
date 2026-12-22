-- The directory a Codex launch runs in, from when it was bound: its device and inode at the
-- canonical path `dir_path`. Every later open of the thread checks the directory there is
-- still that one (docs/spec/02-agent-adapters.md#codex-1).
ALTER TABLE launches ADD COLUMN dir_dev INTEGER;
ALTER TABLE launches ADD COLUMN dir_ino INTEGER;
ALTER TABLE launches ADD COLUMN dir_path TEXT;
