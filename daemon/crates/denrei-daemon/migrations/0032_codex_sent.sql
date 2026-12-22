-- A Codex launch's instruction sent last: its id, which the first message of the turn it
-- began names (`clientId`), so a turn not told yet can be told after a restart. The turn
-- stored in `codex_turn_owner` may also be `unknown`: Codex named it, but not yet whose it is
-- (docs/spec/02-agent-adapters.md#codex-1).
ALTER TABLE launches ADD COLUMN codex_sent TEXT;
