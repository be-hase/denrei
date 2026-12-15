-- Schema version 15: end markers of Live Activities, and the activity a push-to-start
-- reference was taken by (docs/spec/05-protocol.md#live-activities).
ALTER TABLE live_activities ADD COLUMN ended INTEGER NOT NULL DEFAULT 0; -- ended: kept only so no token revives it
ALTER TABLE live_activities ADD COLUMN ended_at INTEGER;                -- when it ended (Unix s)
ALTER TABLE live_activity_starts ADD COLUMN activity TEXT;              -- the activity that took it
-- References already used: taken, by an activity no longer known.
UPDATE live_activity_starts SET activity = '' WHERE used = 1;
