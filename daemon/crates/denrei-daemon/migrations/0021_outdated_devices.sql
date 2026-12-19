-- Schema version 21: paired devices refused for their protocol revisions
-- (docs/spec/05-protocol.md#when-the-two-dont-fit), until one of their channels is served.
-- Each names the enrollment it was refused in, so a device paired anew since isn't listed.
CREATE TABLE outdated_devices (
  device_id  TEXT PRIMARY KEY,
  enrollment INTEGER NOT NULL,  -- the refused enrollment's added_at
  too_old    TEXT NOT NULL      -- the side that was too old: 'device' or 'mac'
);
