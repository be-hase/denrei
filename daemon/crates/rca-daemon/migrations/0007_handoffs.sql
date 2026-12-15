-- Schema version 7: device decisions recorded but not yet taken by the hook waiting for
-- them, so a restart in between reports them as no longer waiting rather than decided; and
-- when each device was sent the approval alert still to be withdrawn, so a closed session
-- isn't purged while a recent withdrawal is owed, and which withdrawals said a device decided,
-- so a correction still follows after a restart (docs/spec/08-notifications.md#push-kinds).
CREATE TABLE handoffs (
  session_id TEXT NOT NULL,
  seq        INTEGER NOT NULL,
  PRIMARY KEY (session_id, seq)
);
ALTER TABLE alert_shown ADD COLUMN at INTEGER NOT NULL DEFAULT 0;
ALTER TABLE alert_shown ADD COLUMN withdrawn INTEGER NOT NULL DEFAULT 0;
UPDATE alert_shown SET at = CAST(strftime('%s', 'now') AS INTEGER) * 1000;
