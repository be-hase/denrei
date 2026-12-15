-- Schema version 10: a launch's marker carries a secret, and its `exec` is known by its
-- start time and executable as well as its pid; a session keeps whether its current turn
-- is a launch's check turn.
ALTER TABLE launches ADD COLUMN secret TEXT NOT NULL DEFAULT '';
ALTER TABLE launches ADD COLUMN exec_start TEXT;
ALTER TABLE launches ADD COLUMN exec_path TEXT;
ALTER TABLE sessions ADD COLUMN check_turn INTEGER NOT NULL DEFAULT 0;
