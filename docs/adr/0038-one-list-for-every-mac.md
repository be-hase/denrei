# ADR-0038: One list for every Mac, each connected to by itself

- Status: Accepted
- Date: 2026-12-31
- Amends: [ADR-0019](0019-letting-connections-go-in-the-background.md)

## Context

The apps showed the Macs first, then the sessions of the one opened. Someone with two Macs had to go back and pick the other to see what waits there, and a session that needed them on a Mac not opened stayed unseen. Which Macs the app connected to was the user's to keep in order, with Connect and Close Connection.

A Mac that is asleep or off costs something each time it is tried: over the internet, relay requests to the gateway, and sockets on the device.

## Decision

- **Three tabs: Sessions, Macs and Settings.** Sessions lists those of every Mac, by what they need, and each row says its Mac. A Mac can be picked above the list to see only its sessions. What is about a Mac itself is on its page in the Macs tab: its connection, its notifications, how much of it is in use (since 2027-01-01, in place of its recent directories), and removing it.
- **The app connects to every paired Mac** while it is in the foreground. Connect and Close Connection are gone.
- **It stops after three failed tries in a row**, and shows **Try Again**. It tries anew when the user asks, when the app comes to the foreground, when the network changes, and when something is to be sent to that Mac.

## Alternatives

- **Two tabs, with the settings behind a gear.** A tab bar of two looked empty, and the settings were hard to find.
- **The Macs as a menu over one list, without a tab.** What is about a Mac would have had no place of its own.
- **Trying on, less and less often.** A Mac that is off would be asked for as long as the app is open. The user knows best when it is on again.

## Consequences

- With one Mac, nothing of the others' shows: no names in the rows and nothing to pick.
- A paired Mac can't be kept from being connected to, short of forgetting it.
- A Mac that wakes up while the app stays open isn't noticed after the third try, until something in the list above happens.
- The gateway gets requests for every paired Mac whenever an app is opened, at most three tries each for one that doesn't answer.
- After the app was ended by the system, a Mac that isn't connected has no sessions in the list: they aren't stored on the device.
