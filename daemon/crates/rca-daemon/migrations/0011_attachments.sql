-- Schema version 11: images a device uploads and images the agents read
-- (docs/spec/05-protocol.md#attachments), and the attachments of a launch's prompt.
CREATE TABLE attachments (
  id            TEXT PRIMARY KEY,
  kind          TEXT NOT NULL,           -- upload | agent
  device_id     TEXT,                    -- the uploading device (uploads)
  session_id    TEXT,                    -- once used by a session, or the agent's session
  launch_id     TEXT,                    -- used by a launch.start
  file          TEXT NOT NULL,           -- name in the attachments directory
  mime          TEXT NOT NULL,
  bytes         INTEGER NOT NULL,
  sha256        TEXT NOT NULL,           -- hex
  received      INTEGER NOT NULL,        -- bytes written so far
  state         TEXT NOT NULL,           -- uploading | ready
  width         INTEGER,
  height        INTEGER,
  thumb         TEXT,                    -- base64 JPEG preview
  source_sha256 TEXT,                    -- agent images: the content they were made from
  created_at    INTEGER NOT NULL,
  touched_at    INTEGER NOT NULL,        -- last upload step or use
  shown         INTEGER NOT NULL DEFAULT 0 -- a session's events name it
);
CREATE INDEX attachments_session ON attachments (session_id);
ALTER TABLE launches ADD COLUMN attachments TEXT NOT NULL DEFAULT '[]';
