-- Schema version 16: the latest stop each device sent to a session, by the device's own
-- clock, so an instruction it sent before that stop and that arrives after it is refused
-- (docs/spec/03-session-lifecycle.md#ordering-and-freshness).
CREATE TABLE stops (
  session_id TEXT NOT NULL,
  owner      TEXT NOT NULL, -- a paired device's id, or local:<name>
  sent_at    INTEGER NOT NULL,
  PRIMARY KEY (session_id, owner)
);
