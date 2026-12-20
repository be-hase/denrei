-- Devices reach the Mac through the relay (docs/spec/04-transport.md#relay): no pushes go
-- to them, so their push addresses, the Mac app's, notification preferences, alerts, Live
-- Activities and the notices of revocations to push are gone.
DROP TABLE IF EXISTS host_addresses;
DROP TABLE IF EXISTS device_addresses;
DROP TABLE IF EXISTS push_prefs;
DROP TABLE IF EXISTS alert_shown;
DROP TABLE IF EXISTS live_activities;
DROP TABLE IF EXISTS live_activity_starts;
DROP TABLE IF EXISTS unpair_notices;
DELETE FROM meta WHERE key IN ('push_token', 'push_binding', 'push_gen');
