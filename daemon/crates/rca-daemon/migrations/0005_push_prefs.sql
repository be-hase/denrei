-- Schema version 5: each device's notification preferences
-- (docs/spec/08-notifications.md#quiet-hours-and-preferences), as JSON with every field.
CREATE TABLE push_prefs (
  device_id  TEXT PRIMARY KEY,
  prefs      TEXT NOT NULL,
  updated_at INTEGER NOT NULL
);
