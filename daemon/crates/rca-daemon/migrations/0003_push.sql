-- Schema version 3: push addresses (docs/spec/04-transport.md#push-addresses).

-- The Mac app's push address for each paired device, and the newest generation the device
-- has acknowledged.
CREATE TABLE host_addresses (
  device_id      TEXT PRIMARY KEY,
  address        TEXT NOT NULL,     -- the signed address as sent, JSON {"body", "sig"}
  gen            INTEGER NOT NULL,
  issued_at      INTEGER NOT NULL,  -- Unix seconds
  expires        INTEGER NOT NULL,  -- Unix seconds
  binding_sig    TEXT NOT NULL,     -- the binding it was issued with
  discovery_key  TEXT NOT NULL,     -- the discovery key current when it was issued
  acked_gen      INTEGER NOT NULL DEFAULT 0
);

-- Each device's push addresses for this host, one per slot (the binding's app).
CREATE TABLE device_addresses (
  device_id   TEXT NOT NULL,
  slot        TEXT NOT NULL,        -- ios | ios-start
  gen         INTEGER NOT NULL,
  address     TEXT NOT NULL,        -- the signed address as received, JSON {"body", "sig"}
  expires     INTEGER NOT NULL,     -- Unix seconds
  gone        INTEGER NOT NULL DEFAULT 0, -- the gateway answered 410: wait for a newer one
  PRIMARY KEY (device_id, slot)
);

-- Results of commands that came as sealed pushes, until the device's next channel has them.
CREATE TABLE sealed_results (
  command_id   TEXT PRIMARY KEY,
  device_id    TEXT NOT NULL,
  result_json  TEXT NOT NULL,
  at           INTEGER NOT NULL      -- ms since the Unix epoch
);
