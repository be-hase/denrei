-- Schema version 18: revocations at the Mac still to be told to the device they revoke
-- (docs/spec/06-security.md#revocation). Each keeps what a sealed `unpaired` to the device
-- needs, taken before the revocation dropped the device's push state, until the device
-- acknowledges it or the address expires.
CREATE TABLE unpair_notices (
  device_id  TEXT PRIMARY KEY,
  enrollment INTEGER NOT NULL,           -- the revoked enrollment's added_at
  box_key    BLOB NOT NULL,              -- the device's box key
  address    TEXT NOT NULL,              -- the device's app address (JSON)
  expires    INTEGER NOT NULL,           -- when that address expires, Unix s
  attempts   INTEGER NOT NULL DEFAULT 0,
  next_at    INTEGER NOT NULL DEFAULT 0, -- when the next push is due, Unix s
  last_at    INTEGER NOT NULL DEFAULT 0  -- when the last push was tried, Unix s (0: never)
);
