-- Schema version 2: paired devices and small host-wide values.

CREATE TABLE devices (
  id          TEXT PRIMARY KEY,    -- base32 device id (from the signing key)
  name        TEXT NOT NULL,
  model       TEXT NOT NULL,
  sign_key    BLOB NOT NULL,       -- 65-byte uncompressed SEC1
  box_key     BLOB NOT NULL,       -- 65-byte uncompressed SEC1, for sealed pushes
  added_at    INTEGER NOT NULL,
  revoked_at  INTEGER,
  last_seen_at INTEGER
);

CREATE TABLE meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
