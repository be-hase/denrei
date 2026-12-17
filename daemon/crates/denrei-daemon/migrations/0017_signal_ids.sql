-- Schema version 17: the ids of the signaling messages taken, until they can't be taken
-- again anyway, so a replay is refused after a restart too
-- (docs/spec/05-protocol.md#signaling-messages).
CREATE TABLE signal_ids (
  id    BLOB PRIMARY KEY, -- 16 bytes
  until INTEGER NOT NULL  -- Unix s
);
