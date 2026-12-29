-- 1 while no turn runs, and the one `turn_state` shows only stands for what background
-- subagents ask for (docs/spec/03-session-lifecycle.md#a-background-subagents-work).
ALTER TABLE sessions ADD COLUMN aside INTEGER NOT NULL DEFAULT 0;
