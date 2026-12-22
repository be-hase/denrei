-- A launch whose conversation Claude Code has begun: a later process resumes it
-- (`--resume`), however its transcript is found.
ALTER TABLE launches ADD COLUMN owned_started INTEGER NOT NULL DEFAULT 0;
