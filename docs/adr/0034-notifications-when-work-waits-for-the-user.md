# ADR-0034: Notifications when work waits for the user

- Status: Accepted. Amended by [ADR-0039](0039-one-choice-of-notifications.md) on 2026-12-31: the two groups are turned on and off for all Macs at once
- Date: 2026-12-28
- Amends: [ADR-0011](0011-official-builds-and-push-gateway.md) and [ADR-0017](0017-signaling-through-a-relay.md) (the gateway sends one kind of push again, to devices only), [ADR-0015](0015-local-network-only.md) (a Mac set to the local network only can have a hub send its notifications) and [ADR-0018](0018-reaching-a-mac-through-another-mac.md) (what a hub does)

## Context

An app in the background has no connection ([ADR-0019](0019-letting-connections-go-in-the-background.md)), so the user learns that an agent finished, or waits for an approval, only by opening the app. iOS lets nothing but a push through APNs reach an app that isn't running.

ADR-0017 removed pushes for two reasons. Pushes to the Mac app were slow, which doesn't touch pushes to a device: signaling stays on the relay. And the machinery was large: bindings, address generations, notification actions with their records, withdrawals, Live Activities. Most of that served acting from a notification, not telling the user.

## Decision

**What is told.** One rule: a notification goes out when the work stands still until the user does something. There are five kinds, in two groups the user turns on and off for each Mac:

| Group | Kind | When |
| --- | --- | --- |
| Needs an answer | `approval` | An approval waits for a device |
| | `question` | The turn ended with a question of the agent's (`AskUserQuestion`, or Codex's `requestUserInput`), whose answer is the next instruction |
| | `failed` | The turn ended by an error: a usage limit, the network, the agent's process |
| | `undelivered` | An instruction the Mac had taken from this device was discarded, and not by the user |
| Finished | `done` | The turn ended, and no instruction waits in the queue |

- Only sessions the daemon runs, and only for a turn known to be a device's: one its instruction started, or one the agent began by itself after such a turn, for its background work. In the latter, an approval, a question or a failure leaves the work standing still as well, so it is told. Its normal end isn't: the turn before was told as done. A turn that began at the Mac, or became the Mac's, tells nothing. A kind goes to every paired device that has its group on.
- `question`, `failed` and `done` come from what the engine records of the turn: that it told the agent to have a question answered by the next instruction, and how the turn ended. A normal end with such a question is `question`. An end by an error is `failed`, and so is the unexpected end of the process that ran the turn, but only while that turn has no result yet. An end the user asked for, or one whose outcome isn't known, tells nothing.
- `undelivered` goes by the instruction, whoever started a turn: one the Mac took and then discarded without the user's doing, because a turn at the Mac began, another program has the conversation, the agent didn't start or refused it, or the daemon restarted. It goes to the device that sent it, once for all that were discarded together. A stop, a cancel, a revoked device and an outcome that isn't known tell nothing.
- Each is tied to its turn, approval or instruction. The daemon waits 3 s after the event and then sends only what still holds, and it looks again before every further try. A new turn ends what waited for the earlier one, but not an `undelivered`.
- The device decides what to hold back while it is used: an app in the foreground shows no notification for the session on its screen. The daemon can't know that: an open channel doesn't say it.
- Not told: what goes on by itself (a turn's start, tools, background tasks, whose end the agent takes up in a turn), and connections.

**On from the start.** Both groups are on for each Mac until the user turns one off, since a notification that nobody turned on helps nobody. iOS still asks the user, once, when the app first connects to a Mac that can notify the device.

**What a notification shows.** The session's title and one fixed text for its kind, in the app's language. Never the reply, a command or a path. With the app's lock on, the title is left out, since it can hold words of the conversation. It has no actions: a tap opens the session, where the app shows the whole request. A later notification of a session replaces its earlier one. An `undelivered` stands apart: it replaces only an earlier `undelivered`, so that it never takes the place of an open approval. Opening the session removes them.

**The path.** The daemon sends the notification to the gateway, which hands it to APNs.

- **The device gives each Mac a notification address**: an object signed by the device's key, with its APNs token sealed to the gateway's public key, the app and the APNs environment, the one host key that may use it, the pairing it belongs to, the hubs that may pass it on, each with its pairing, and an expiry 30 days on. The device's key is part of what the token is sealed under, so a token copied into an address of someone else's doesn't open. It sends it on the channel at every connection, with the groups the user has on. Without one the Mac sends nothing. A Mac drops it, and every try that waits, when the device is revoked or paired again.
- **Only the gateway can read the token.** No Mac, hub or listener on the network learns it, so none can make an address of its own to that device. This stands in for the proof of ownership that the bindings of ADR-0011 were: someone who has a token already can only have got it from the device or from Apple.
- **The host signs each request**: an id, a time, the hash of the address, an opaque id for what it replaces, and the sealed content. APNs takes 4,096 bytes, so the Mac cuts the title before it seals. The content is sealed to a key pair of the device that is only for notifications, under a label of its own, and names inside both ends, the pairing, and what happened and when. Each try is a new request with an id and a time of its own; what it says stays the same, so the device knows one it has shown.
- **The gateway checks** both signatures, that the request is by the host the address names and less than 5 minutes old, and its limits for each host, token and network address. It builds the payload itself and sends it. APNs keeps it for a day, so a phone that was off learns of it too. The gateway stores nothing. Only the Mac and its hub ever hold a request, so only they could play one again within those minutes; the Mac signs each further try anew. When APNs says that a token is no longer good, the answer says so and the Mac drops the address.
- **The Notification Service Extension** has what it needs and no more, in a Keychain group shared with the app: the notification key, and for each pairing the host's public key, its name and its number. It opens the content, checks the signature, and writes the text. Before the first unlock, or when anything doesn't open, a fixed "Something needs you in Denrei" stays. The app checks again what a tap opens.

**A Mac set to the local network only** still opens no connection to the internet. It hands its notification to a hub.

- The device links such a Mac to hubs already. With its address it gives the Mac, for each hub it is paired with there, the hub's id, box key and local addresses. A user who turned off reaching the Mac through hubs gives none.
- The Mac connects only to private addresses of networks it is on itself, over that network's interface, and to few for each notification, with the checks a hub makes before it forwards. It sends the hub's local listener one frame instead of a handshake: the gateway request, whole, sealed to the hub's box key. The hub's answer is sealed with a key both derive from the same exchange and names the request, so nobody else can pose as the hub or tell the Mac to drop an address.
- The hub takes such a frame only while it has that role, from the networks its listener accepts, one for each connection, with limits on its size, on how many are open and on how long they take, before it opens anything. It passes it on only when a device paired with the hub itself signed the address, the address names the hub and that pairing, and the request is by the host the address names. It can't read or change the content.
- With no hub reachable, the Mac tries again for 5 minutes, only while the notification still holds, and then lets it go.

**Older versions.** A Mac says in its `welcome` that it takes notification addresses, and a hub that it takes notifications for others. The app sends an address or names a hub only then, and says at the switch when a Mac is too old.

**Android** takes the same path with Firebase Cloud Messaging (FCM) in the place of APNs, since Android wakes an app that isn't running for nothing else that works without an app of someone else's. The address names the service.

- The token is the app's Firebase installation id, which FCM sends to. The app registers only while notifications are allowed and a Mac's switch is on, and has no Analytics.
- The gateway hands FCM data alone. The app opens it with the key that an extension has on iOS, and shows the text itself: Google sees the host's id and the sealed content, as Apple does.
- A phone without Google Play services gets none. UnifiedPush would do without Google, but needs a second app that the user picks and installs.
- What each Mac is to be told, and what a notification says, is decided in `denrei-device`, the Rust core of both apps' device side.

## Consequences

- The gateway holds an APNs key again. Who has it and a token can show any text on that device; the app acts on nothing in a notification but the session a verified one names. The gateway has a second key, which opens tokens. Losing that one means a new key in an app version, and no notifications until it is installed.
- The gateway and Apple learn when a Mac tells which token something. ADR-0011 says what else they see.
- A Mac set to the local network only has words about its work, sealed, leave its network through the hub, as its channel does. That is the choice of the owner of both, made by the hub's setting and the app's for each Mac.
- A switch turned off while the Mac can't be reached takes effect there at the next connection. Until then the extension can't hold a notification back, only show the fixed text without a sound; the app says that it is waiting for the Mac. A Mac that keeps an address it should have dropped can make the fixed text appear until the address expires. Ending that sooner needs a list at the gateway, which this leaves out.
- A hub that is asleep or away delivers nothing. The app says so where notifications are turned on.
- Delivery is best effort. What needs the user still shows in the app and is never only in a notification.
- The privacy answers, the manifests, the website's policy and "no push service" in the documents change with the release that has this.
- Acting from a notification, withdrawing one that was answered elsewhere, and quiet hours stay out. iOS's own Focus covers the last.
