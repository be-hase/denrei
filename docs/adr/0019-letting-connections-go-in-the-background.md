# ADR-0019: Letting connections go in the background

- Status: Accepted, amended by [ADR-0038](0038-one-list-for-every-mac.md)
- Date: 2026-12-21
- Supersedes: [ADR-0014](0014-staying-connected-in-the-background.md)

## Context

ADR-0014 kept the Macs the user connected to running in the background with a continued processing task, because connecting again over the internet could take minutes while signaling went by push. Signaling now goes through a relay the Mac stays connected to ([ADR-0017](0017-signaling-through-a-relay.md)), and the device starts its internet attempt at once on a cellular network.

Measured on 2026-12-21 ([Q18](../open-questions.md#q18-staying-connected-in-the-background)): coming back to a Mac over cellular, the channel was open again about 1.9 s after the app let the old connection go, and about 1.5 s from the offer reaching the hub when the Mac is reached through a hub ([ADR-0018](0018-reaching-a-mac-through-another-mac.md)).

The task costs the user a large banner that iOS shows at the top of the screen while it runs, and keeps the app and the radio running. Whether App Review accepts it for an open-ended connection was also open.

## Decision

- **No continued processing task.** In the background every channel lets its transport go, as for any Mac, and is resumed when the app comes back ([07-ios-app](../spec/07-ios-app.md#lifecycle)).
- **Connect and Close Connection stay.** They decide which Macs the app connects to while it is in the foreground.

## Consequences

- Coming back to the app costs a new attempt for each Mac reached over the internet, about 2 s on the networks measured.
- No banner, no background running for connections, and no local notification when a Mac connects in the background.
- Work the app has to finish when it leaves the foreground still gets the short time iOS gives a suspending app.
