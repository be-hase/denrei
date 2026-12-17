-- Schema version 6: the approval whose alert each device was last sent, per session, until
-- its withdrawal is sent (docs/spec/08-notifications.md#push-kinds, Withdrawal), so the withdrawal
-- still follows after a restart.
CREATE TABLE alert_shown (
  device_id  TEXT NOT NULL,
  session_id TEXT NOT NULL,
  n          INTEGER NOT NULL,
  PRIMARY KEY (device_id, session_id)
);
