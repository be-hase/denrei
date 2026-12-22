-- A Codex launch's turn as the daemon last knew it: Codex's id of the turn, the session's
-- turn generation it is, and whose it is (`ours`, `mac`, `unsure`, or `unknown`: not told
-- yet). After a restart, the turn found running keeps its generation only if Codex names it
-- by that id. `codex_sent`: the id of the instruction sent last, which the first message of
-- the turn it began names (`clientId`), so a turn not told yet can be told after a restart.
-- `turn_ran`: a turn has run in the launch's thread, so Codex has a rollout of it
-- (docs/spec/02-agent-adapters.md#codex-1).
ALTER TABLE launches ADD COLUMN codex_turn TEXT;
ALTER TABLE launches ADD COLUMN codex_turn_gen INTEGER;
ALTER TABLE launches ADD COLUMN codex_turn_owner TEXT;
ALTER TABLE launches ADD COLUMN codex_sent TEXT;
ALTER TABLE launches ADD COLUMN turn_ran INTEGER NOT NULL DEFAULT 0;
-- Launches from before are taken to have run: none of them is asked of Codex as a new
-- thread at a restart, and a rollout Codex can't find for one fails that open alone.
UPDATE launches SET turn_ran = 1;
