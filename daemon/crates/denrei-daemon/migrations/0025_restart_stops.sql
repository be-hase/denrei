-- Whether a launch's restart (new settings or `/compact`) was let stop its session's
-- process: a restart of the daemon before then leaves the session running. A restart
-- stored before this column existed may have stopped it already: it counts as let stop.
ALTER TABLE launches ADD COLUMN restart_stopping INTEGER NOT NULL DEFAULT 0;
UPDATE launches SET restart_stopping = 1 WHERE restarting = 1;
