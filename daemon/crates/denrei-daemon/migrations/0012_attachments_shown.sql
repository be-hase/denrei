-- Schema version 12: whether a session's events name an attachment, so paired devices may
-- get it (docs/spec/05-protocol.md#attachments). The column may be there already (added
-- with schema 11 by a development build); the store then skips the ALTER, and fills it in
-- from the events either way.
ALTER TABLE attachments ADD COLUMN shown INTEGER NOT NULL DEFAULT 0;
