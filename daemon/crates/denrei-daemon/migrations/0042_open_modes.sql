-- A Claude Code launch with no permission mode chosen starts in the terminal's own mode, which
-- may be one that rarely asks. Those that ran so far asked: they keep that.
UPDATE launches SET mode = 'manual' WHERE agent = 'claude' AND mode IS NULL AND state = 'bound'
  AND owned_started = 1;
