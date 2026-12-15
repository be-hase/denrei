-- Schema version 13: who sent a command (`commands_seen.owner`: a paired device's id, or
-- `local:<name>` for a local client), so a `command_id` is one sender's alone. Rows from
-- before name their sender only by name: a name that is one paired device's is that device,
-- a name no device has is a local client's, and any other keeps no owner (such a result is
-- given to no one). Results kept for sealed commands are per device. And the diffs a
-- session's tools proposed, found without going through all of its events (`vocab.get`,
-- docs/spec/05-protocol.md#vocabulary).
ALTER TABLE commands_seen ADD COLUMN owner TEXT;
UPDATE commands_seen SET owner = CASE
    (SELECT COUNT(*) FROM devices d WHERE d.name = commands_seen.device_id)
  WHEN 1 THEN (SELECT d.id FROM devices d WHERE d.name = commands_seen.device_id)
  WHEN 0 THEN 'local:' || device_id
  END;

CREATE TABLE sealed_results_new (
  command_id   TEXT NOT NULL,
  device_id    TEXT NOT NULL,
  result_json  TEXT NOT NULL,
  at           INTEGER NOT NULL,     -- ms since the Unix epoch
  PRIMARY KEY (device_id, command_id)
);
INSERT INTO sealed_results_new (command_id, device_id, result_json, at)
  SELECT command_id, device_id, result_json, at FROM sealed_results;
DROP TABLE sealed_results;
ALTER TABLE sealed_results_new RENAME TO sealed_results;

CREATE INDEX events_diffs ON events (session_id, seq)
  WHERE kind = 'tool.started' AND body_json LIKE '%"diff"%';
