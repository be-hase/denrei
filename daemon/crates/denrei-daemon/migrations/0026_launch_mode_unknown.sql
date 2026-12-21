-- Codex: whether a launch's thread may run with a permission mode other than the one stored
-- as taken (`prev_mode`): an update was sent and its answer never came. Approvals then go
-- to the device until a later update is taken.
ALTER TABLE launches ADD COLUMN mode_unknown INTEGER NOT NULL DEFAULT 0;
