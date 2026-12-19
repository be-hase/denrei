-- Schema version 20: what a launch's `reason` says, by code (docs/spec/05-protocol.md#text-codes),
-- as JSON; NULL for a reason that has none.
ALTER TABLE launches ADD COLUMN reason_detail TEXT;
