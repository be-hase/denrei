-- Schema version 14: the Live Activities the daemon updates, and the ones it started by
-- push-to-start until their tokens arrive (docs/spec/08-notifications.md#live-activities).
CREATE TABLE live_activities (
  device_id   TEXT NOT NULL,
  activity    TEXT NOT NULL,              -- the ActivityKit activity id
  session_id  TEXT NOT NULL,
  address     TEXT,                       -- the signed push address; NULL after a 410
  gen         INTEGER NOT NULL,           -- its generation (slot liveactivity:<activity>)
  expires     INTEGER NOT NULL,           -- when the address or its binding ends (Unix s)
  replaced    INTEGER NOT NULL DEFAULT 0, -- another activity of the device shows the session
  ended       INTEGER NOT NULL DEFAULT 0, -- the device ended it: kept only so it isn't revived
  sent_json   TEXT,                       -- what was pushed last, and when
  created_at  INTEGER NOT NULL,           -- when the daemon learned of it (Unix s)
  PRIMARY KEY (device_id, activity)
);

CREATE TABLE live_activity_starts (
  device_id   TEXT NOT NULL,
  ref_id      TEXT NOT NULL,              -- the id in the sealed reference
  session_id  TEXT NOT NULL,
  created_at  INTEGER NOT NULL,           -- Unix s; kept an hour, for the hourly limits too
  activity    TEXT,                       -- the activity that took it, once its token arrived
  PRIMARY KEY (device_id, ref_id)
);
