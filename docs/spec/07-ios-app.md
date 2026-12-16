# 07. iOS app

Related ADRs: [0002](../adr/0002-native-ios-app.md), [0006](../adr/0006-attachments-as-files.md), [0007](../adr/0007-on-device-speech.md)

## Targets

| Target | Kind | Purpose |
| --- | --- | --- |
| `RCA` | App (SwiftUI, iOS/iPadOS 26) | Everything the user sees |
| `RCANotificationService` | Notification Service Extension | Decrypts push payloads and builds the notification |
| `RCANotificationContent` | Notification Content Extension | Expanded approval view: the full command, the diff, buttons |
| `RCAShare` | Share Extension | Send text, URLs and images to a session. It leaves them in its own App Group, and the app takes and sends them |
| `RCAWidgets` | Widget Extension | Live Activities, and a small "needs attention" widget |
| `RCAKit` | Swift package (local) | Protocol, crypto, transport, the store and models. Shared by all targets |

Shared through an App Group with the notification extensions: the hosts, the device outbox, the verified alerts and settings. Shared through a keychain access group with them: the device keys. The widgets and the share extension each have an App Group of their own with the app, and no keychain group: the widgets get only the sessions that need you, and the share extension the sessions it may share to, how to prepare images, and the queue it leaves what was shared in. Neither can read keys, hosts, alerts or the outbox; what needs those (the outbox, signing) the app does when it takes a share.

The Xcode project is generated from `ios/project.yml` with XcodeGen, so its configuration stays reviewable in plain text.

## Screens

### Hosts

- The list of paired Macs, with their state (connected and over which path, or unreachable since … and why) and a badge for sessions that need attention. When a Mac is unreachable from this network, the host shows how to use Personal Hotspot instead.
- "Pair a Mac" opens the QR scanner. A link can also be pasted ([06-security](06-security.md#pairing)).

### Sessions (per host)

- Sections: **Needs you** (awaiting approval, or asking a question), **Running**, **Waiting for you** (idle, rc on), **Disconnected** (rc off), **Closed** (collapsed).
- Each row: the agent icon, the label (default: the directory's name), where it runs (terminal, desktop app, launched), the state and time, and the last line of the reply.
- Swipe actions: Stop, Disconnect (rc off), Rename. End, for launched sessions, after a confirmation; also after the launch ended, when a `launch.stop_failed` notice says what it started couldn't be stopped (End tries again), until a `launch.stopped` notice of that launch says a stop worked.
- Host-wide notices (a launch with no session that couldn't be stopped) are listed above the sections until dismissed, or until the Mac says the stop worked. One about a launch opens its page, which offers End again (after a confirmation).
- A "+" button opens New session.
- Launches still starting, from any device, are listed above the sections; each opens its "Starting…" view. A launch from this device that failed stays there until its reason was seen or it was dismissed.
- A "Launched" button, while any launched session runs, lists them with the launches still starting, to End several at once. The Ends go one at a time while the list is shown; if it closes, or the app leaves the screen, the rest aren't sent and are listed as not sent.

### Session

A chat timeline, newest at the bottom:

- **User messages**, marked "Mac" or "this iPhone". Attached images appear as thumbnails.
- **Assistant messages**, rendered as Markdown. Code blocks are scrollable, with a copy button. Intermediate text is shown lighter than the final reply.
- **Tool rows**, compact (`Bash: Run the tests`, `Edit src/foo.ts +12 −3`). Tapping one expands it to the full input, a diff view (unified on iPhone, side by side on a wide iPad) and the output excerpt.
- **Approval cards**, pinned above the composer while pending: the tool, the full command or diff, and **Allow**, **Allow for this session** (Claude only) and **Deny** (with an optional reason). A countdown shows when the request will go back to the Mac. Optionally, approvals require Face ID (Settings).
- **Notices**, small grey lines: connected, disconnected, queued, may not have arrived, and so on.
- The header shows the turn state and a **Stop** button while running, the directory, and for launched sessions an "Open on Mac" sheet with the command to copy (`attach_hint`: `claude attach <short id>`, or `codex resume <thread id>` with the advice to End the session first).

### Composer

- A multi-line text field with normal iOS text input, including the system dictation button.
- A row of buttons: **Photos**, **Camera**, **Paste** (a `PasteButton`, so no paste permission prompt), **Mic** (rca's own voice input, below), **Send**.
- Up to 6 images per message. They are shown as removable chips before sending.
- While a turn is running, Send says "Queue". The instruction is delivered when the turn ends, and its queue position is shown.
- Unsent text is saved per session.

### New session

- Pick Claude Code or Codex, then a directory from the recent candidates (searchable, newest first, with a git badge, paged; if the Mac's list changed so that a page's cursor is refused, the list loads again from the start). Optionally turn on Worktree. Write the first prompt with the same composer, images and voice included.
- When it launches, the app opens the new session. It shows "Starting…" until `launch.updated` says the launch is bound, then the session it names. A failed launch shows its reason, and End cancels one that is still starting. Launches are sent only over a channel.
- Candidates without a Git badge offer no Worktree.
- A refused launch or End says why in plain words (`not_found`: pick another directory, `limit`: end a launched session first, `stale`: try again). A launch that failed because Claude Code doesn't trust the directory yet says to accept the trust prompt on the Mac and launch again.
- A launch whose answer didn't come (a timeout, a dropped channel) is kept until answered, also across restarts of the app: Launch sends it again with the same `command_id`, so it starts once, unless the user changes the request. A `launch.updated` naming its `command_id` answers it too, and any launch naming one this device sent is this device's (its failure is shown until seen).
- A launch this device last saw active, which the next `welcome` no longer lists (as a launch, or as the launch of an open session) and whose end the replay doesn't show, is shown as ended (or failed, if it was still starting), until a later `welcome` or event says otherwise. Without a host cursor (a cold start), `hello` resumes host-wide events from 0, so launches that ended meanwhile show as ended even while their sessions are still listed. Of launches that have ended, the app keeps the latest 50 besides those still shown, and up to 20 unseen failures.

### Settings

- Hosts: rename, unpair, see paired devices (read-only), notification preferences per host.
- Notifications: per kind (approvals, turn finished, questions, connected/disconnected), quiet hours, the Live Activity detail level (off, minimal, standard), and whether the Mac may start a Live Activity for a session that needs you ([08-notifications](08-notifications.md#live-activities)).
- Security: app lock (Face ID on open and after N minutes in the background); Face ID for approvals.
- Voice: recognition language (automatic, Japanese, English), send right after dictation or review first, read replies aloud.
- Images: maximum size (default long edge 2048 px), format (automatic, JPEG, or PNG).
- Debug log: shareable in-memory log (no content, only events and ids).

## Images

- Sources: Photos (`PhotosPicker`), Camera, Paste, the share extension, drag and drop on iPad.
- Before upload: downscale to the configured long edge, apply the EXIF orientation, and strip location metadata. Screenshots and PNGs without transparency become JPEG (quality 0.85) unless that is larger; PNG is kept when the image has transparency. HEIC is always converted.
- Upload over the channel with `attach.begin`, `attach.chunk` (128 KiB at a time) and `attach.end` ([05-protocol](05-protocol.md#attachments)) before the instruction is sent. Progress is shown in the chip. An upload cut off by the connection is taken up again by itself once the channel is back: `attach.begin` again resumes from what the Mac has. An image removed from the composer, or a draft given up, before it was sent is discarded on the Mac with `attach.discard`, so it no longer counts against this device's share there. An image larger than 10 MiB after downscaling, or more than the Mac holds unused for this device (12 images, 64 MiB) or in all, can't be sent; the chip says so, and that the Mac lets unsent images go an hour after their upload. An instruction the Mac drops because an image is no longer kept (`prompt.state` `rejected` with `attachment_gone`) says so in the timeline, and its text goes back into the composer.
- At most two images are prepared at a time, off the main thread.
- Images in the timeline (a device's instruction in `message.user.attachments`, the agent's in `tool.finished.image`) show the daemon's preview (`thumb`) at once, and the full image, fetched with `attach.get` when opened (and kept in the app's cache), in a zoomable viewer. The device that sent an image shows its own copy. The cache is kept per Mac and limited to 200 MB; an image not shown for 7 days goes, as do the copies of an upload given up and the images of a session once it closes (opened again, they are fetched from the Mac while it keeps them).

## Voice input

On-device speech recognition with `SpeechAnalyzer` and `SpeechTranscriber` (iOS 26) ([ADR-0007](../adr/0007-on-device-speech.md)):

- The mic button starts recording. Text streams into a draft area above the composer. The user stops by tapping again, or by holding the button and releasing it.
- **Review first** (default): the draft goes into the composer for editing. **Send directly**: the draft is sent when recording stops, but only when the composer was empty when dictation started, recognition finished cleanly with no audio lost, and, at the moment it is handed to the channel, the app is in front, unlocked, with the session shown. Otherwise it stays in the composer, which says it wasn't sent by itself.
- An interruption (a call, the input route lost, a microphone connected or disconnected, the audio engine reconfigured) ends dictation: what was heard goes into the composer for review, and the reason is shown.
- An instruction whose result was lost (the channel dropped after it was handed over) is sent again, unchanged, with the same `command_id` and `sent_at`, so the Mac runs it once.
- Vocabulary: when a session is opened, the app asks the daemon for `vocab.get` ([05-protocol](05-protocol.md#vocabulary)); in the launch sheet, for the chosen directory (`path`), and dictation goes into the first prompt. The daemon returns up to 500 terms: file and directory names from `git ls-files`, identifiers from recently mirrored diffs, and branch names. The app passes them to the analyzer as contextual strings (`AnalysisContext`), which helps with mixed Japanese and code terms.
- The recognition language follows the setting. When it is automatic, the language of the keyboard last used in the app decides, and before one is used, the user's first preferred language.
- Audio never leaves the device.

## Reading replies aloud

When it is on, final replies are read with `AVSpeechSynthesizer` while the session is open. Code blocks are summarized ("code block, 12 lines") and Markdown symbols are removed. With **hands-free mode** (headphones connected and the setting on), the app starts listening after the reply has been read, and sends what was said once the speaker pauses for two seconds, so a whole exchange works without touching the phone. It sends by itself under the same conditions as **Send directly**, and the headset must still be the input. Reading and listening stop when the screen locks, the app goes to the background or the session closes. Reading on headphones stops when they are disconnected (it never moves to the speaker), and hands-free doesn't listen again after that.

## Live Activities and widgets

- The app starts a session's Live Activity ([08-notifications](08-notifications.md#live-activities)) when it sends an instruction to a session that is rc on (also one shared from another app), when a session launched from the device is bound (also while the device was away: once, when the channel catches up), and by hand (**Track on Lock Screen** in the session's menu, which also ends it). Nothing starts while the detail level is `off`, while Live Activities are off for the app in iOS Settings, or once the host has 16 of the device's activities. The first content comes from what the channel shows (the state, since when, the turn and, at `standard`, the tool running); the daemon's pushes take over once it has the activity's token.
- For each activity's update token the app asks the gateway for a child binding under its own binding (again once that binding is renewed, and not before a `Retry-After`), issues an address with a new generation (a new token always gets a higher one), and sends `liveactivity.token` over the channel, or sealed when there is none, with the same `command_id` until the host acknowledges that generation; once that command is 90 s old, a fresh generation and command replace it, so a retry never arrives too old for the host. The reference goes with the token until the host has acknowledged one (and not again after pairing again). Child bindings asked for under the same parent token, push-to-start's included, wait out one `Retry-After` together, kept across restarts of the app. Sealed `liveactivity.token` and `liveactivity.end` go as urgent pushes. The latest 8 token commands and ends are remembered, so a late result of any of them (`ended`, say) still reaches the activity. After pairing again with a host, which forgets the device's activities, each of its activities gets a new address and command. Work on one activity runs one step at a time, and a new token or the end waits for the step in progress. The push-to-start token gets its own child binding and the `ios-start` address, given at pairing and with `push.addresses`.
- An activity the Mac started is adopted only if Live Activities are on and **Started by the Mac** is on, its reference opens from the host named in its attributes, is less than an hour old and started no other activity (references used here are remembered for that hour, also once their activity is gone); otherwise the app ends it. It replaces the session's other activity only once the host has acknowledged its token, so a replayed reference the host refuses ends nothing else. A refusal of its token (`bad_ref`, `no_session`, `rc_off`, `ended`, `limit`, `bad_request`) ends it too, also one that comes as a sealed command's result after `caught_up`; other refusals are tried again. When the app starts it reads each activity's current token and state again, so a token rotated or an activity ended while it wasn't running is taken up. An activity that ends on the device (the user, iOS, the host's `end`, another one for its session, or the level set to `off`) is told to the host with `liveactivity.end`, sealed again from time to time until a channel's answer settles it, for at most 8 hours (as long as the host keeps its end marker). A level lowered to `minimal` takes the directory and the tool off the activities shown at once, also when the app starts.
- Its buttons: **Stop** runs in the app without opening it, and sends `turn.stop` to the host and session the app recorded. The content is the gateway's to change ([06-security](06-security.md#threats-and-mitigations)), so when the app knows the session's turn (its channel is up and caught up) it checks the content's `gen` against it: when nothing runs, or another turn runs than the one shown, it doesn't stop, and a notification says so (tapping it opens the session, to stop the turn there). Otherwise it sends the content's `gen`, and the host stops only that turn. The command goes into the outbox first, with the time of the tap, then over the channel (when the channel drops before it is written, sealed instead), or sealed and urgent for up to 10 seconds, or else on the next channel. When it can't be sent yet, or the host refuses it, a local notification says so and opens the session. Tapping the activity opens the session.
- A small widget (and Lock Screen accessories) shows how many sessions need you, from what the app last shared with it; the app shares that again, and so updates the widget, whenever a session starts or stops needing you. What a Mac not reached since the app started last showed stays. When the widget can't read it (before the phone is first unlocked, or before the app ran), it says it is unavailable and reads again later.

## Share extension

The user picks a Mac (one named like another shows the start of its id) and one of its sessions under remote control (the most recently active first), from the list the app last shared; the choice is of that Mac's session, and is checked again against the list when it is sent. The instruction is made of the shared text and links. Shared images (up to six) are read from their files, prepared as the composer prepares them and written to the queue one at a time, at most 40 MB in all, each given 20 seconds; text and links get 20 seconds too. What wasn't read, was too large or didn't fit is listed under **Not included** before Send. Cancel removes the images written.

The extension leaves the instruction in its own group's queue. The app takes it when it runs: one without images goes into the device outbox, as it was shared (its id as its `command_id`, its `sent_at` when it was shared), and waits there like a notification's action: once it is too old to send it shows as not sent, with **Send Again** and **Discard**. One with images, which go only over a channel, waits in the queue until the app has a channel to that Mac: it uploads the images, stores their ids with the instruction (under the queue's lock) and then sends `prompt.send` with the shared entry's id as its `command_id`, so sending it again, also after a restart, runs it once and with the same uploads. Its `sent_at` is when it was shared, so the Mac refuses it if the session's remote control was turned on again since; one shared more than 10 minutes before the app could send it isn't uploaded at all. One refused or too old, and one for a Mac no longer paired, stays as **Shared, not sent** with why (in the list of Macs, and in its Mac's sessions) until it is discarded; the session's timeline and a local notification say so too. Image files no instruction names (an extension that ended while it worked) go after an hour.

## Rendering

- Markdown: a native renderer for blocks (headings, lists, tables, code), with inline styles from `AttributedString`: a small in-house block parser, no third-party library ([Q9](../open-questions.md)).
- Diffs: a native view with line numbers, added and removed colors, and word-level highlighting for changed lines.
- Long outputs and diffs are collapsed after 30 lines, with "show all".

## Local storage

- (M3 keeps the timeline in memory and asks for recent history with `want.history` on each connection; the cache arrives later.) An event cache per host and session in SQLite, in the App Group container, so the app opens instantly and works offline (read-only). The cache follows the daemon's retention, and is also limited to 200 MB per host.
- The device outbox (commands not yet sent), in the same database. (Until the cache arrives, a JSON file in the App Group container, changed under a file lock by the app and its extensions.)
- The Notification Service Extension's verified alerts, one immutable file each in the App Group container, kept for two days, and the ids of the alerts it has seen ([08-notifications](08-notifications.md#actions)).
- Settings in `UserDefaults` (App Group suite).
- When a write fails (a full disk, Keychain trouble): a paired Mac that can't be saved isn't added, and pairing says so; the Mac then keeps a device entry the phone doesn't have, harmless (the phone discarded its keys), which the user removes from the Mac's device list. Host details that gate an acknowledgement (the Mac app's address, the discovery key) are rolled back, not acknowledged, and the channel reconnects so the next `welcome` brings them again. The last address is only a cache: a failure to save it is logged and nothing else. A discovery key that couldn't be saved, followed by an address change of a Mac that can't push, leaves the app unable to find that Mac until it is paired again.

## Lifecycle

- In the foreground: choose a path (local first, then internet), handshake, `hello` with resume cursors, then live ([04-transport](04-transport.md#choosing-a-path)).
- **Connection states.** Each host shows one of these, in the host list and above its sessions:
  - **Connecting…** While an internet attempt waits, a note says how far it got: "Asking the Mac over the internet…", then after 15 s without an answer "The Mac didn't answer yet. Its app may not be running, the Mac may be asleep or offline, or the push was delayed. Still trying…", and once the Mac answered "The Mac answered. Connecting directly…". A late answer is still used.
  - **Online · local network** or **Online · internet**: the path of the channel. It changes when the channel moves to another path (below).
  - **Not connected**, with the reason of the last try, while it waits to try again: the Mac wasn't found on this network (no internet path for it yet); the Mac didn't answer (the attempt expired without an answer); or "This network can't connect directly to the Mac. Try the iPhone's Personal Hotspot, or the same Wi-Fi as the Mac." (it answered, but the channel didn't open within 10 s).
  - **Offline**: the app is in the background, or the host isn't wanted.
  - A host the app can't look for (no discovery key, no last address, and no push address of the Mac's) asks to be paired again.
- **Retries** follow the backoff in [04-transport](04-transport.md#connection-lifecycle-device): 0.5 s to 30 s, or 5 s to 60 s after a try that sent an internet offer, with ±25 % jitter, and no sooner than a `Retry-After` the gateway gave for any offer to that Mac: the internet path keeps that time per host, across attempts, connections and restarts after a network change, and sends no offer before it. A POST that failed without the gateway refusing it is sent again no sooner than 1 s later, the wait doubling up to the attempt's resend interval, with jitter. An address of the Mac's that the gateway refused for good (`410`, or `403` for its binding) is marked gone, and the internet path isn't tried again until a newer one arrives. Browsing for the Mac's tags goes on while an internet attempt is under way, so both paths stay eligible until one finishes its handshake; in device mode the end of the handshake decides, and only the winner sends `hello`. `NWPathMonitor` runs while the app is active. It gives `rca-rtc` the interface names in the order it reports them. When the network changes, a host waiting to retry tries at once; when the list of interfaces changed, one online lets its transport go and resumes its channel (below), and one connecting starts over. An internet channel's address isn't kept as the host's last address.
- **Resumption.** A channel whose transport is lost (the connection broke or went silent, carried a record that can't be authenticated or one after a gap, or the network changed) is kept, with the records it sent and the messages it received, and the next try resumes it ([06-security](06-security.md#channel-resumption)): each candidate of the path race, local or internet, sends `r1` first, one resumption at a time, and the first to switch wins. A resumed channel goes on where it stopped, without `hello` or a replay; the app tells the Mac again whether it is in the foreground and sends the outbox. While a resumption is under way the host shows **Connecting…**. Only an `abort` answering `r1` or an authenticated error gives the channel up: then the same transport runs the handshake and `hello`, and commands still waiting for a result on the old channel fail. Without a transport the app sends nothing new on the channel; commands wait in the outbox as when offline.
- **Answers.** The Mac's `rtc.answer` and `rtc.reject` arrive as urgent sealed pushes: alerts with `content-available`, which iOS hands to the app's remote notification handler whether or not it may show notifications. In the foreground the app's `UNUserNotificationCenter` delegate also gets one in `willPresent`, hands it on as well, and presents nothing. When both deliveries come, the second finds the message's `id` in the replay guard and does nothing. The push service opens a push from a paired host with that host's key, and one from a host being paired over the internet with the key from the QR code, and hands the answer to the pending attempt it names in that mode. Other answers are dropped, and so are rejections with an unknown code or one that doesn't fit the attempt's mode (`revoked` for a device attempt, `pairing_closed` for a pairing one, `busy` for either). An offer's POST runs beside the wait for the answer: the answer may come before the gateway's response does, and a POST that failed without the gateway refusing it may have gone out, so the attempt waits on until its deadline.
- **Pairing over the internet.** Once a `pair.offer` has gone out, the Mac may hold the ticket for that attempt. A pairing given up then (the sheet closed, the app locked) leaves the attempt open until its deadline, and the next try with the same link sends the same attempt again, with the same `attempt` id and `ice`. One try per link runs at a time: a new one ends the last and waits until it has kept its attempt or given the link up, then resumes, starts or refuses. Once that deadline has passed, or an attempt has failed, the app asks for a new code from `rca pair`. A pairing given up after the Mac's answer was applied (the phone locked while the two sides were connecting) can't be resumed, since its connection is gone with the app's sockets: the app says "Pairing was interrupted; run rca pair again and scan the new code". When the local path takes the ticket, a kept attempt closes. Pairing starts the internet path when the tag hasn't shown up within 2 s ([06-security](06-security.md#pairing)), and only when the link has a pairing address and the app has a push address to give.
- The app registers for remote notifications at launch and binds its token at the gateway as `ios`, with the device signing key as owner: the challenge arrives as a quiet push, which the app confirms, and it renews the binding when fewer than 30 days remain ([04-transport](04-transport.md#bindings)). The gateway URL and the APNs environment are build settings (sandbox for Debug, production for Release). It then signs a push address for each host (sent in `pair`, then `push.addresses`) and issues new ones when the token or binding changes or a third of an address's lifetime is left; one the host hasn't acknowledged goes over the next channel, or as a quiet sealed push ([04-transport](04-transport.md#push-addresses), [05-protocol](05-protocol.md#signaling-messages)). The Mac app's address for the device (from the pairing answer, `welcome`, `host` and `host.address`) is kept with the host's locator, highest `gen` first, and acknowledged with `address.ack`. The discovery key those messages carry is kept by its epoch alone, highest first ([05-protocol](05-protocol.md#hello)). Pairing a host again keeps the stored key if its epoch is higher, and the stored Mac app address if its `gen` is. What quiet pushes need is readable after the first unlock.
- Going to the background: `beginBackgroundTask` to send the outbox, then let the transport go and keep the channel. Image uploads aren't waited for: one cut off goes on from what the Mac has once a channel is up again ([Images](#images)). Notifications and Live Activities take over.
- Coming back: resume the kept channel while the Mac still keeps it (10 minutes) and the app wasn't terminated; otherwise reconnect with `hello` and resume cursors, and show "Updated" when the gap was large.
- The app asks for permission to show notifications once, after the first pairing, with an explanation of what they are for; never at launch. Settings offers it again, or the system settings once it was refused.
- Notification actions and Live Activity buttons don't open the app. They send sealed messages ([05-protocol](05-protocol.md#sealed-one-shot-messages)). Every sealed message to a paired host, signaling included, names the device's enrollment (a `pair.offer`, sent before the enrollment exists, doesn't), kept with the host from `paired` and every `welcome`. A host stored without one (paired by an earlier version) gets no sealed message until a channel's `welcome` gives it: until then the internet path and the buttons wait for the local network.

## Accessibility and localization

- Dynamic Type everywhere. VoiceOver labels for tool rows and approval cards that read the full command.
- UI strings in English and Japanese (`Localizable.xcstrings`).
