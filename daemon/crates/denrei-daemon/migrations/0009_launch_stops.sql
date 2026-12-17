-- Schema version 9: a launch's stop is kept until the runner has done it, and done again
-- after a restart.
ALTER TABLE launches ADD COLUMN stop_pending INTEGER NOT NULL DEFAULT 0;
