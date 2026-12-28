-- What each device said of its notifications (docs/spec/05-protocol.md#notifyset), as JSON, for
-- the enrollment it said it in.
CREATE TABLE notify_settings (
  device_id  TEXT PRIMARY KEY,
  enrollment INTEGER NOT NULL,
  settings   TEXT NOT NULL
);

-- Who sent the instruction: a paired device's id, or `local:<name>`. One that waits outlives its
-- command's record (`commands_seen`). NULL in the rows from before.
ALTER TABLE prompts ADD COLUMN owner TEXT;
