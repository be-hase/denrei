-- Schema version 13: who sent a command (`commands_seen.owner`: a paired device's id, or
-- `local:<name>` for a local client), so a `command_id` is one sender's alone; rows from
-- before have none. And the diffs a session's tools proposed, found without going through
-- all of its events (`vocab.get`, docs/spec/05-protocol.md#vocabulary).
ALTER TABLE commands_seen ADD COLUMN owner TEXT;
CREATE INDEX events_diffs ON events (session_id, seq)
  WHERE kind = 'tool.started' AND body_json LIKE '%"diff"%';
