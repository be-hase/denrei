-- Schema version 12: whether a session's events name an attachment, so paired devices may
-- get it (docs/spec/05-protocol.md#attachments).
ALTER TABLE attachments ADD COLUMN shown INTEGER NOT NULL DEFAULT 0;
-- Agent images and attachments already in a delivered message were named when stored.
UPDATE attachments SET shown = 1 WHERE kind = 'agent' OR session_id IS NOT NULL;
