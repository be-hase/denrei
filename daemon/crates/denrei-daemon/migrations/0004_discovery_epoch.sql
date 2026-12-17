-- Schema version 4: the epoch of the discovery key an address was issued with
-- (docs/spec/05-protocol.md#hostaddress). An address from before has epoch 0, so it is
-- issued anew with the current one.
ALTER TABLE host_addresses ADD COLUMN discovery_epoch INTEGER NOT NULL DEFAULT 0;
