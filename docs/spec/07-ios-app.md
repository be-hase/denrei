# 07. iOS app

Related ADRs: [0002](../adr/0002-native-ios-app.md), [0006](../adr/0006-attachments-as-files.md), [0007](../adr/0007-on-device-speech.md)

## Targets

| Target | Kind | Purpose |
| --- | --- | --- |
| `Denrei` | App (SwiftUI) | Everything the user sees |
| `DenreiNotificationService` | Notification Service Extension | Decrypts push payloads and builds the notification |
| `DenreiNotificationContent` | Notification Content Extension | Expanded approval view: the full command, the diff, buttons |
| `DenreiShare` | Share Extension | Send text, URLs and images to a session. It leaves them in its own App Group, and the app takes and sends them |
| `DenreiWidgets` | Widget Extension | Live Activities, and a small "needs attention" widget |
| `DenreiKit` | Swift package (local) | Protocol, crypto, transport, pushes, the shared files and models, with the internet path from the `DenreiRtc` xcframework ([README](../../ios/DenreiKit/README.md)). Shared by all targets |
| `DenreiTests` | Unit tests | The app's own logic |
| `DenreiScreens` | UI tests, in a scheme of their own | Screenshots and accessibility audits of every screen, with made-up data |

Every target runs on iPhone and iPad, iOS 26. The Live Activity's attributes and its Stop intent (`ios/Shared/`) are compiled into both the app and the widget extension.

What the app shares with its extensions, and with which (`ios/DenreiKit/Sources/DenreiKit/Shared.swift`):

| Shared through | With | What |
| --- | --- | --- |
| The App Group (`DENREI_APP_GROUP`) | Both notification extensions | The hosts (`hosts.json`), the device outbox (`outbox.json`), the verified alerts (`alerts/`) and the ids of alerts already seen (`alerts-seen.json`), the extensions' debug log, and the settings (its `UserDefaults` suite) |
| The keychain access group (`DENREI_KEYCHAIN_GROUP`) | The Notification Service Extension | The device keys: the signing key (in the Secure Enclave where there is one) and the box key that opens sealed pushes |
| The widget group (`DENREI_WIDGET_GROUP`) | The widgets | The sessions that need you (`attention.json`) |
| The share group (`DENREI_SHARE_GROUP`) | The share extension | The sessions it may share to (`sessions.json`: per Mac the 50 most recently active that aren't closed, and every one that needs you), how to prepare images (its `UserDefaults` suite), and the queue it leaves what was shared in |

The widgets and the share extension have no keychain group and can't read the app's group, so neither can read keys, hosts, alerts or the outbox; what needs those (the outbox, signing) the app does when it takes a share. The Notification Content Extension reads only the App Group: it draws from verified records and signs nothing.

The Xcode project is generated from `ios/project.yml` with XcodeGen, so its configuration stays reviewable in plain text.

## Screens

### Hosts

- The list of paired Macs, with their state ([connection states](#lifecycle): connected and over which path, or not connected and why) and a badge for sessions that need attention. A dot on the Mac's icon shows the state at a glance: green online, orange and pulsing while connecting, red after a failed try, grey otherwise. When a Mac can't be reached directly from this network, the reason says to try Personal Hotspot or the Mac's Wi-Fi.
- With one paired Mac, the app opens its sessions directly.
- **Connect** and **Close Connection**, a small button at the end of each row and in the row's menu: whether the app keeps the Mac connected, in the background too ([Lifecycle](#lifecycle)). The button offers what the user can change, not the state: **Close Connection** for a Mac the app connects to of the user's accord (even while it waits to try again), **Connect** for any other (even one connected only for something sent to it).
- "Pair a Mac" opens the QR scanner. A link can also be pasted ([06-security](06-security.md#pairing)). Pairing asks for the device's name, which the Mac shows in its device list. A scanned link starts at once, and a pasted one when the user taps **Pair**.
- A pairing link opened from outside the app (the system camera, another app, a web page) opens the pairing screen at a step that asks whether to pair with the Mac that shows it, with the device's name and **Continue** or **Cancel**. Nothing is sent before **Continue**.
- While pairing, once the Mac shows the words too, the app shows the six words under the Mac's name, with **Words match** and **Cancel**: "<Mac> shows six words. If they are the same, tap Words match, and confirm them on the Mac too. If not, tap Cancel: someone else may be pairing."
  - When the Mac's name reads as that of another Mac already paired, with another id (ignoring case, accents, width and spaces), the warning shows with the words, before **Words match**.
  - **Words match** tells the Mac, and the app waits with "Waiting for the Mac…" and "Confirm the same words on <Mac> too." until the Mac's user confirms (or already has). The Mac is added only then ([06-security](06-security.md#pairing)).
  - **Cancel**, or closing the screen, tells the Mac, and nothing is stored on either side; so does closing it while "Connecting to the Mac…" once the pairing request has gone out, as the Mac may show the words already. When the Mac's user cancels, the app says "Cancelled on the Mac."; when 5 minutes pass, that the pairing timed out.
  - A Mac paired as the user cancelled here, or one that couldn't be saved, is unpaired again at once (below), so the Mac drops the device too. A Mac paired again that couldn't be saved stays as it was in the list, and takes the Mac's new enrollment from its next `welcome` ([Local storage](#local-storage)).
- **Forget** (a swipe, "Forget <Mac>") unpairs a Mac on both sides ([06-security](06-security.md#unpairing)).
  - The Mac goes from the list at once. The app keeps a pending unpairing for it in the Keychain, and tells the Mac with `unpaired`: on the channel if one is open, or else as a sealed push, again with backoff until the Mac acknowledges it or the Mac app's address for the device expires. The Mac then revokes the device, as its device list does.
  - While the app is in the foreground, it also looks for the Mac on the local network, and when it finds it, connects only to send `unpaired`: for a Mac no push reaches (its app gave no address, the address expired, or the app isn't running), and when the network changes, when the app comes to the foreground, and when Bonjour shows the Mac, and otherwise every 30 s, doubling up to 10 minutes. It keeps trying until the Mac acknowledges it, or for 30 days ([06-security](06-security.md#unpairing)).
  - The list says "Removing from <Mac>… The Mac will be told when it is reachable." while it tries, with **Stop Trying**. Stopping (after "Stop trying to tell <Mac>?") deletes what was kept for that Mac, its discovery key and last address included, and the list says "<Mac> wasn't told. To remove this device there too, choose Devices… in the denrei menu on the Mac, and revoke it." until dismissed.
  - The app stops renewing the push addresses it gave that Mac at once.
  - Until the Mac has revoked the device, each address that Mac received stays valid at the gateway until its own expiry, at most 30 days. Whoever holds that Mac's host key and such an address can use it to send this device generic alerts, background pushes and Live Activity starts, which the app ends ([06-security](06-security.md#threats-and-mitigations), T14).
  - Revoking the device on the Mac stops that Mac's pushes at once, whatever address it holds ([04-transport](04-transport.md#push-addresses)).
- **Removed at the Mac.** An `unpaired` from a paired Mac, on a channel or as a sealed push, checked with the pinned host key and naming the enrollment the app holds, removes the Mac as **Forget** does (without an `unpaired` of the app's own) and is acknowledged. The list then says "<Mac> removed this device. To use it from here again, pair it again." until dismissed. An older enrollment's `unpaired`, or a replayed one, removes nothing.
- **A cleartext refusal** (such as "this device is not paired") removes nothing by itself, since anyone on the path can send one: the Mac's row shows the reason ([Lifecycle](#lifecycle)) with a **Forget <Mac>** button.
- Instructions shared from another app that couldn't be sent are listed under **Shared, not sent** ([Share extension](#share-extension)).

### Sessions (per host)

- Sections: **Needs you** (awaiting approval), **Running** (running or stopping), **Waiting for you** (idle, rc on), **Disconnected** (rc off, whatever its turn), **Closed** (collapsed).
- Above them, when there are any:
  - **From the notification**: what a tapped notification showed (from its verified record) until the Mac lists the session.
  - **From notifications and shares**: the commands waiting in the device outbox, with **Send Again** and **Discard** once they can't be sent ([08-notifications](08-notifications.md#actions)).
  - **Shared, not sent**.
  - **From the Mac**: the host-wide notices (below).
- Each row: the agent icon, the label (default: the directory's name), where it runs (terminal, desktop app, launched), the state and time, and the last line of the reply.
- Swipe actions, in this order from the edge: Disconnect (rc off, while rc is on), Rename, and End. A full swipe runs none of them, and a button that doesn't apply leaves the others in place. Stop is in the session's screen. Disconnect asks first, since a device can't connect a session again: that takes `/denrei:on` (Claude Code) or `$denrei:on` (Codex) in the session on the Mac, and the confirmation names the command for the session's agent. End is for launched sessions, after a confirmation; also after the launch ended, when a `launch.stop_failed` notice says what it started couldn't be stopped (End tries again), until a `launch.stopped` notice of that launch says a stop worked.
- Host-wide notices (a launch with no session that couldn't be stopped) are listed under **From the Mac** until dismissed (a swipe), or until the Mac says the stop worked. One about a launch opens its page, which offers End again (after a confirmation).
- **The connection.** Under the Mac's name, a dot in the state's colour and the state, short ("Online · local network", "Connecting…", "Not connected"). A toolbar button shows it by its symbol (a check online, turning arrows while connecting, a warning after a failed try, a bolt otherwise), and opens a menu with the state and **Connect** or **Close Connection** ([Hosts](#hosts)).
  - While the Mac isn't online, a card above the sections says how connecting goes. While connecting: for how long, and on the internet path three steps, **Ask the Mac**, **The Mac answers** and **Connect directly**, with the note of the step under way (the step turns orange when the Mac hasn't answered after 15 s); before an internet attempt, "Looking for the Mac…". After a failed try: its reason, with **Try Now** and **Close Connection**. When the user closed the connection: "You closed the connection to this Mac." and **Connect**. For a Mac whose latest `welcome` said it uses the local network only (`host.internet`, [05-protocol](05-protocol.md#handshake)), the card also says "This Mac uses the local network only. Join its Wi-Fi, or share this iPhone's connection with it.", and the app never tries the internet path to it.
- A "+" button opens New session. It is disabled while the Mac isn't connected, unless a launch still waits for its answer or a refusal hasn't been read.
- Launches still starting, from any device, are listed above the sections; each opens its "Starting…" view. A launch from this device that failed stays there until its reason was seen or it was dismissed.
- A "Launched" button, while any launched session runs, lists them with the launches still starting, to End several at once. The Ends go one at a time while the list is shown; if it closes, or the app leaves the screen, the rest aren't sent and are listed as not sent.

### Session

A chat timeline, newest at the bottom:

- **User messages**, marked "Mac" or "This device". Attached images appear as thumbnails. A device's instruction (`message.user` with `command_id`) also shows how far it got, from its `prompt.state` events, with a small mark: "Sent to Codex" (`sent`), "Delivered" (`delivered`), "May not have arrived" (`unknown`), "Not delivered" (`discarded` after it was handed over). A message without `command_id` (from the Mac, or with no state in the history the app got) has no mark.
- **Instructions on their way.** An instruction sent from this device shows at the end of the timeline from when it is handed to the channel until it is handed to the agent (`sent` or `delivered`; its `message.user` follows): "Sending…", then "Queued" (with its place) while the Mac keeps it queued. One refused, discarded or dropped goes away, and the notice says why; one whose answer was lost shows "May not have arrived" until it is sent again (with the same command). These are kept in memory for this run of the app only: after a restart, a queued instruction shows as the "Queued" notice, as another device's does.
- **The status row**, at the very end while the session's turn runs (rc on): an indicator and what the turn does, with the time since it started. "Thinking… 12 s" while no tool runs; the tool that started last and hasn't finished, as its row names it ("Running Bash: npm test"; a tool whose approval was denied no longer counts, and its card stops showing it running); "Waiting for your approval" while the turn awaits one; "Stopping…" while a stop is under way. It goes when the turn ends. The time counts from the `at` of the turn's `turn.updated` that started it (the Mac's clock, so a clock difference between the two shifts it; it never goes below 0). When that event isn't in what the app got (a turn that started before the history it fetched), it counts from when the app first saw the turn run, from the welcome or a `session.updated`.
- **What runs besides the turn**, below the status row (rc on): the session's subagents and the background tasks its turn left running (`subagents`, `background`), one line each with an icon: "Subagent (Explore): Look for the config loader", "In the background: npm run dev". A subagent listed among the background tasks isn't listed again. While a background subagent runs between turns, a line says that the agent goes on when its subagents finish and that what is sent is delivered after that. A background task's result, when the agent takes it up, comes as a notice ("A background task finished: …"), and its turn shows in the status row like any other.
  - Calm: small, secondary text, like the notices. With Reduce Motion the indicator is still (no animated dots).
  - VoiceOver reads the state, not the dots, and the time only in whole minutes, so nothing is announced every second.
- **Assistant messages**, rendered as Markdown. Code blocks are scrollable, with a copy button. Intermediate text is shown lighter than the final reply. A final reply that repeats the intermediate text right before it (read from the transcript before `Stop` came, [02](02-agent-adapters.md#mirroring)) replaces it, so it shows once.
- **Tool rows**, compact (`Bash: Run the tests`, `Edit src/foo.ts +12 −3`). Tapping one expands it to its unified diff when there is one, otherwise its input as the daemon mirrored it (masked, long strings shortened), and the output excerpt.
- **Approval cards**, pinned above the composer while pending: the tool, the full command or diff, and **Allow**, **Allow for this session** (Claude only) and **Deny** (with an optional reason). In its last hour, a countdown shows when the request will go back to the Mac. Optionally, approvals require Face ID (Settings).
- **Notices**, small grey lines: connected, disconnected, queued (another device's instruction), discarded and why, and so on. A state the instruction's own row shows (above) isn't repeated as a notice.
- The header shows the turn state and a **Stop** button while running, and the directory. Its menu has **Track on Lock Screen** (or **Stop Tracking on Lock Screen**), **End Session** for launched sessions, and for those an "Open on Mac" sheet with the command to copy (`attach_hint`: `claude attach <short id>`, or `codex resume <thread id>` with the advice to End the session first).
- Launched sessions also have **Settings…** in the menu. Its sheet shows the model, effort and (Claude Code) permission mode the session runs with, from the summary's `launch.settings`, with the same pickers as New session (from `launch.models`, asked for as the sheet opens). **Apply** sends `launch.settings` with all of them; it is disabled, with the reason below the pickers, while the Mac isn't connected, rc is off, a turn runs or an approval is open, the session is restarting, or nothing changed.
  - Claude Code restarts to take new settings. While the summary says `launch.restarting`, the session shows "Restarting with the new settings…" above the composer. Codex takes them from its next turn.
  - For Codex, a model or effort that is set has no Default to go back to: the Mac refuses one left out, so the sheet offers Default only while it is the default, and says why.
  - The result's message ("restarting", "applies from the next turn", "unchanged") is shown as a notice, and how it went comes as the `launch.settings_changed` or `launch.settings_failed` notice. A refusal (`bad_setting`, `busy`, `not_launched`, and the session's usual codes) is shown like any other command error.

### Composer

- A multi-line text field with normal iOS text input, including the system dictation button.
- A row of buttons: **Photos**, **Camera**, **Paste** (a `PasteButton`, so no paste permission prompt), **Mic** (denrei's own voice input, below), **Send**.
- Up to 6 images per message. They are shown as removable chips before sending.
- While a turn is running, Send says "Queue". The instruction is delivered when the turn ends, and its queue position is shown.
- Unsent text is kept per session while the app runs (not across a restart).

### New session

- Pick Claude Code or Codex, then a directory from the recent candidates (searchable, newest first, with a git badge, paged; if the Mac's list changed so that a page's cursor is refused, the list loads again from the start). Optionally turn on Worktree. Write the first prompt with the same composer, images and voice included.
- Once the Mac accepts the launch, the app opens it. It shows "Starting…" until `launch.updated` says the launch is bound, then the session it names. A failed launch shows its reason, and End cancels one that is still starting. Launches are sent only over a channel.
- Candidates without a Git badge offer no Worktree.
- A **Settings** row, collapsed, shows "Default" until something is changed. Opened, it has:

  | Setting | Options |
  | --- | --- |
  | AI Model | Default; the models of the agent's catalog by their names, with the version (`launch.models`), in its order: for Claude Code, the Mac's list (Opus 5.5, Fable 5.2, Sonnet 5.5, Haiku 5.5 unless its config says otherwise), for Codex, its own catalog; Other…, a name to type in, checked as the Mac checks it (1 to 64 letters, digits and `.-_:[]`, not starting with `-`) |
  | Effort | Default; for Claude Code, the levels of the model picked (low, medium, high, extra high or max). For Codex, the levels the catalog has for the model picked (or typed in), its default marked "(model default)"; for Default, those of the catalog's first model, unmarked, since Codex's configuration on the Mac may choose the model and effort; for a model the catalog doesn't have, or without a catalog, minimal, low, medium, high or extra high |
  | Permission mode (Claude Code only) | Default, Manual, Accept Edits, Auto, Plan or Don't Ask, each with what it does in a line. `bypassPermissions` is never offered. |

  The app asks for `launch.models` when the form opens or the agent is picked, and again once connected, and keeps the models it has meanwhile. Until the first answer, or when the Mac has no models for the agent (an older Mac answers with an error), the agent has Default and Other… only, and its fixed effort levels. A model the form began with (remembered, or the session's) that the catalog has is then picked by its name; one being typed in stays in its field. A model is shown by its catalog name ("Opus 5.5") wherever the app shows it, the Settings… sheet and a launch's summary included; one the catalog doesn't have, by its id as it is. A level the app has no name for is shown as the Mac gave it. Picking another model, or Default, sets an effort it doesn't take back to Default (in Settings…, where Codex has no Default to go back to, to the model's default, or its first level when the catalog gives none). Other… keeps the effort, as no model is typed in yet. An effort set that the model doesn't list is still shown.

  Each one left at Default is left out of `launch.start`, so the agent's own default applies. What was launched with is remembered per agent on this device, and the next New session for that agent starts from it.
- A refused launch or End says why in plain words (`not_found`: pick another directory, `limit`: end a launched session first, `stale`: try again). A launch that failed because Claude Code doesn't trust the directory yet says to accept the trust prompt on the Mac and launch again.
- A launch whose answer didn't come (a timeout, a dropped channel) is kept until answered, also across restarts of the app: Launch sends it again with the same `command_id`, so it starts once, unless the user changes the request. A `launch.updated` naming its `command_id` answers it too, and any launch naming one this device sent is this device's (its failure is shown until seen).
- A launch this device last saw active, which the next `welcome` no longer lists (as a launch, or as the launch of an open session) and whose end the replay doesn't show, is shown as ended (or failed, if it was still starting), until a later `welcome` or event says otherwise. Without a host cursor (a cold start), `hello` resumes host-wide events from 0, so launches that ended meanwhile show as ended even while their sessions are still listed.
- Of launches that have ended, the app keeps the latest 50 besides those still shown, and up to 20 unseen failures.

### Settings

Settings are stored in the App Group's `UserDefaults` suite (`ios/Denrei/Sources/App/Settings.swift`). The notification preferences apply to every paired Mac: the app sends them to each over its next channel ([08-notifications](08-notifications.md#quiet-hours-and-preferences)).

| Group | Setting | Default | Options |
| --- | --- | --- | --- |
| Notifications | Approvals, Questions, Connected and disconnected, Problems | On, on, off, on | On or off |
| | Finished turns | Started from a device | Off, Started from a device, All |
| | Quiet hours | Off | A start and an end time (22:00 to 07:00 when first turned on) |
| | Live Activities | Minimal | Off, Minimal, Standard ([08-notifications](08-notifications.md#content)) |
| | Started by the Mac: the Mac may start a Live Activity for a session that needs you | Off | On or off; unavailable while Live Activities are off ([08-notifications](08-notifications.md#lifecycle)) |
| Security | Lock the app: Face ID (or the passcode) on open and after some time in the background | Off | Lock after: immediately, 1, 5 (default) or 15 minutes |
| | Face ID for approvals | Off | On or off |
| Voice | Language | Automatic | Automatic, Japanese, English |
| | After dictation | Review first | Review first, Send directly ([Voice input](#voice-input)) |
| | Read replies aloud | Off | On or off |
| | Hands-free with headphones | Off | On or off; only with Read replies aloud |
| Images | Maximum size (long edge) | 2048 px | 1024, 2048 or 4096 px |
| | Format | Automatic | Automatic, JPEG, PNG ([Images](#images)) |

Besides the table, Settings covers these:

- **Turning a protection off** (the app lock, a longer lock time, Face ID for approvals) asks for Face ID or the passcode first. Both protections need a device passcode.
- **Push state, version and Acknowledgements.** Settings also shows the push state, the version and **Acknowledgements**: the licenses of denrei and of the code the app is built from.
- **Background App Refresh.** Below the push state, when the build has a gateway and Background App Refresh is off or unavailable for the app, it says: "Background App Refresh is off for denrei. Notifications from your Mac may stop if you don't open the app for about 20 days." Without it the app renews its push addresses only when it runs ([04-transport](04-transport.md#push-addresses)).
- **Notification permission.** Settings also offers notification permission (**Allow Notifications**, or the system settings once it was refused).
- **Debug log.** It shows the app's in-memory log together with the extensions' log file in the App Group. It holds no content, only events and ids, and can be shared.

## Images

- Sources: Photos (`PhotosPicker`), Camera, Paste, the share extension, drag and drop on iPad.
- Before upload: downscale to the configured long edge, apply the EXIF orientation, and strip location metadata. Screenshots and PNGs without transparency become JPEG (quality 0.85) unless that is larger; PNG is kept when the image has transparency. HEIC is always converted.
- Upload over the channel with `attach.begin`, `attach.chunk` (128 KiB at a time) and `attach.end` ([05-protocol](05-protocol.md#attachments)) before the instruction is sent. Progress is shown in the chip.
  - **Resuming.** An upload cut off by the connection is taken up again by itself once the channel is back: `attach.begin` again resumes from what the Mac has.
  - **Discarding.** An image removed from the composer, or a draft given up, before it was sent is discarded on the Mac with `attach.discard`, so it no longer counts against this device's share there.
  - **Limits.** An image larger than 10 MiB or 8192 px on a side after downscaling, or more than the Mac holds unused for this device (12 images, 64 MiB) or in all, can't be sent. The chip says so, and that the Mac lets unsent images go an hour after their upload.
  - **Images no longer kept.** An instruction the Mac drops because an image is no longer kept (`prompt.state` `rejected` with `attachment_gone`) says so in the timeline, and its text goes back into the composer.
- At most two images are prepared at a time, off the main thread.
- Images in the timeline (a device's instruction in `message.user.attachments`, the agent's in `tool.finished.image`) show the daemon's preview (`thumb`) at once, and the full image, fetched with `attach.get` when opened (and kept in the app's cache), in a zoomable viewer. The device that sent an image shows its own copy.
  - **Cache.** The cache is in the app's Caches directory, one folder per Mac, and limited to 200 MiB in all. An image not shown or sent for 7 days goes, as do the copies of an upload given up and the images of a session once it closes (opened again, they are fetched from the Mac while it keeps them).

## Voice input

On-device speech recognition with `SpeechAnalyzer` and `SpeechTranscriber` (iOS 26) ([ADR-0007](../adr/0007-on-device-speech.md)):

- The mic button starts recording. Text streams into a draft area above the composer. The user stops by tapping again, or by holding the button and releasing it.
- **Review first** (default): the draft goes into the composer for editing.
- **Send directly**: the draft is sent when recording stops, but only when all of these hold:
  - the composer was empty when dictation started;
  - recognition finished cleanly with no audio lost;
  - at the moment it is handed to the channel, the app is in front, unlocked, with the session shown.

  Otherwise it stays in the composer, which says it wasn't sent by itself.
- An interruption (a call, the input route lost, a microphone connected or disconnected, the audio engine reconfigured) ends dictation: what was heard goes into the composer for review, and the reason is shown.
- An instruction whose result was lost (the channel dropped after it was handed over) is sent again, unchanged, with the same `command_id` and `sent_at`, so the Mac runs it once.
- Vocabulary: when a session is opened, the app asks the daemon for `vocab.get` ([05-protocol](05-protocol.md#vocabulary)); in the launch sheet, for the chosen directory (`path`), and dictation goes into the first prompt. The daemon returns up to 500 terms: file and directory names from `git ls-files`, identifiers from recently mirrored diffs, and branch names. The app passes them to the analyzer as contextual strings (`AnalysisContext`), for prompts that mix Japanese and code terms.
- The recognition language follows the setting. When it is automatic, the language of the keyboard last used in the app decides, and before one is used, the user's first preferred language.
- Audio never leaves the device.

## Reading replies aloud

When it is on, final replies are read with `AVSpeechSynthesizer` while the session is open.

- **What is read.** Code blocks are summarized ("code block, 12 lines") and Markdown symbols are removed.
- **Hands-free mode** (headphones connected and the setting on). The app starts listening after the reply has been read, and sends what was said once the speaker pauses for two seconds. It sends by itself under the same conditions as **Send directly**, and the headset must still be the input.
- **Stopping.** Reading and listening stop when the screen locks, the app goes to the background or the session closes. Reading on headphones stops when they are disconnected (it never moves to the speaker), and hands-free doesn't listen again after that.

## Live Activities and widgets

- **Starting.** The app starts a session's Live Activity ([08-notifications](08-notifications.md#live-activities)):
  - when it sends an instruction to a session that is rc on (also one shared from another app);
  - when a session launched from the device is bound (also while the device was away: once, when the channel catches up);
  - by hand (**Track on Lock Screen** in the session's menu, which also ends it).

  Nothing starts while the detail level is `off`, while Live Activities are off for the app in iOS Settings, or once the host has 16 of the device's activities. The first content comes from what the channel shows (the state, since when, the turn and, at `standard`, the tool running); the daemon's pushes take over once it has the activity's token.
- **Update tokens.** For each activity's update token the app:
  1. asks the gateway for a child binding under its own binding (again once that binding is renewed, and not before a `Retry-After`);
  2. issues an address with a new generation (a new token always gets a higher one);
  3. sends `liveactivity.token` over the channel, or sealed when there is none, with the same `command_id` until the host acknowledges that generation. Once that command is 90 s old, a fresh generation and command replace it, so a retry never arrives too old for the host.

  The reference goes with the token until the host has acknowledged one (and not again after pairing again).
- **Token rules.**
  - Child bindings asked for under the same parent token, push-to-start's included, wait out one `Retry-After` together, kept across restarts of the app.
  - Sealed `liveactivity.token` and `liveactivity.end` go as urgent pushes.
  - The latest 8 token commands and ends are remembered, so a late result of any of them (`ended`, say) still reaches the activity.
  - After pairing again with a host, which forgets the device's activities, each of its activities gets a new address and command.
  - Work on one activity runs one step at a time, and a new token or the end waits for the step in progress.
  - The push-to-start token gets its own child binding and the `ios-start` address, given at pairing and with `push.addresses`.
- **Activities the Mac started.** One is adopted only if Live Activities are on and **Started by the Mac** is on, its reference opens from the host named in its attributes, is less than an hour old and started no other activity (references used here are remembered for that hour, also once their activity is gone); otherwise the app ends it.
  - It replaces the session's other activity only once the host has acknowledged its token, so a replayed reference the host refuses ends nothing else.
  - A refusal of its token (`bad_ref`, `no_session`, `rc_off`, `ended`, `limit`, `bad_request`) ends it too, also one that comes as a sealed command's result after `caught_up`; other refusals are tried again.
- **When the app starts** it reads each activity's current token and state again, so a token rotated or an activity ended while it wasn't running is taken up.
- **Ending.** An activity that ends on the device (the user, iOS, the host's `end`, another one for its session, or the level set to `off`) is told to the host with `liveactivity.end`. That `liveactivity.end` is sealed again from time to time until a channel's answer settles it, for at most 8 hours (as long as the host keeps its end marker).
- **Lowering the level.** A level lowered to `minimal` takes the directory and the tool off the activities shown at once, also when the app starts.
- **The activity's buttons.** **Stop** runs in the app without opening it, and sends `turn.stop` to the host and session the app recorded.
  - **Unlocking.** On a locked phone iOS first asks the user to unlock it (the intent's `authenticationPolicy` is `.requiresAuthentication`).
  - **Checking the turn.** The content is the gateway's to change ([06-security](06-security.md#threats-and-mitigations)), so when the app knows the session's turn (its channel is up and caught up) it checks the content's `gen` against it: when nothing runs, or another turn runs than the one shown, it doesn't stop, and a notification says so (tapping it opens the session, to stop the turn there). Otherwise it sends the content's `gen`, and the host stops only that turn.
  - **Sending.** The command goes into the outbox first, with the time of the tap, then over the channel (when the channel drops before it is written, sealed instead), or sealed and urgent for up to 10 seconds, or else on the next channel. When it can't be sent yet, or the host refuses it, a local notification says so and opens the session.
  - **Tapping the activity** opens the session.
- A small widget (and circular and rectangular Lock Screen accessories) shows how many sessions need you, from what the app last shared with it; the app shares that again, and so updates the widget, whenever a session of a connected Mac starts or stops needing you. What a Mac not connected to since the app started last showed stays. When the widget can't read it (before the phone is first unlocked, or before the app ran), it says it is unavailable and reads again 15 minutes later. No push updates it.

## Share extension

The user picks a Mac (one named like another shows the start of its id) and one of its sessions under remote control (the most recently active first), from the list the app last shared; the choice is of that Mac's session, and is checked again against the list when it is sent.

- **What it takes.** The extension takes text, at most one web link and up to six images. The instruction is made of the shared text and link.
- **Images.** Shared images are read from their files, prepared as the composer prepares them and written to the queue one at a time, at most 40 MiB in all, each given 20 seconds. Text and links get 20 seconds too.
- **Not included.** What wasn't read, was too large or didn't fit is listed under **Not included** before Send.
- **Cancel** removes the images written.

The extension leaves the instruction in its own group's queue, which holds at most 20. The app takes it when it runs:

- **Without images**, it goes into the device outbox, as it was shared (its id as its `command_id`, its `sent_at` when it was shared), and waits there like a notification's action: once it is too old to send it shows as not sent, with **Send Again** and **Discard**.
- **With images**, which go only over a channel, it waits in the queue until the app has a channel to that Mac. Then the app uploads the images, stores their ids with the instruction (under the queue's lock) and after that sends `prompt.send` with the shared entry's id as its `command_id`. So sending it again, also after a restart, runs it once and with the same uploads. Its `sent_at` is when it was shared, so the Mac refuses it if the session's remote control was turned on again since. One shared more than 10 minutes before the app could send it isn't uploaded at all.

One refused or too old, and one for a Mac no longer paired, stays as **Shared, not sent** with why (in the list of Macs, and in its Mac's sessions) until it is discarded; the session's timeline and a local notification say so too. Image files no instruction names (an extension that ended while it worked) go after an hour.

## Rendering

- Markdown: a native renderer for blocks (headings, lists, tables, code), with inline styles from `AttributedString`: a small in-house block parser, no third-party library ([Q9](../open-questions.md)).
- Diffs: a native unified view with line numbers, and colors for added and removed lines.
- Long outputs and diffs are collapsed after 30 lines, with "show all".

## Local storage

- The timeline is kept in memory. On each connection `hello` resumes from its cursors, and asks for the latest 300 events of each session it has no cursor for (`want.history`, [05-protocol](05-protocol.md#hello)).
- The app keeps no event cache. One is designed but not built: an event cache per host and session in SQLite, in the App Group container, so that a session shows its last events at once and the app works offline (read-only), following the daemon's retention and limited to 200 MB per host.
- The device outbox (commands not yet sent, or sent as a push and not confirmed): a JSON file in the App Group container (`outbox.json`), changed under a file lock by the app and its extensions. It holds at most 200 commands and 2 MiB.
- The Notification Service Extension's verified alerts, one immutable file each in the App Group container, kept for two days, and the ids of the alerts it has seen, kept for a day ([08-notifications](08-notifications.md#actions)).
- The image cache, in the app's Caches directory ([Images](#images)).
- Settings in `UserDefaults` (App Group suite).
- When a write fails (a full disk, Keychain trouble):
  - **A paired Mac** that can't be saved isn't added (the app goes back to its previous list of Macs), and pairing says so. The device keys are the device's own, used with every Mac, so they stay. The app unpairs the Mac again, so it drops the device entry too. When that Mac is still in the list from an earlier pairing, it isn't unpaired: the Mac's new enrollment replaced the earlier one there, so the Mac in the list takes it from its next `welcome`, and gives the Mac its push addresses and Live Activities again, as after pairing again.
  - **A pending unpairing** that can't be saved (the Keychain locked before the first unlock) is kept in memory and saved once it can be; a failed save is tried again.
  - **Host details that gate an acknowledgement** (the Mac app's address, the discovery key) are rolled back, not acknowledged, and the channel reconnects so the next `welcome` brings them again.
  - **The last address** is only a cache: a failure to save it is logged and nothing else.
  - **A discovery key** that couldn't be saved, followed by an address change of a Mac that can't push, leaves the app unable to find that Mac until it is paired again.

## Lifecycle

- In the foreground: choose a path (local first, then internet), handshake, `hello` with resume cursors, then live ([04-transport](04-transport.md#choosing-a-path)).
- **Which Macs.** In the foreground the app connects only to the Macs it needs. Each internet attempt costs pushes and holds sockets, on the device and on the Mac. The app connects to:
  - the only paired Mac, and a Mac just paired;
  - the Mac whose screens are open (its sessions, a session, a launch);
  - every Mac the user opened, or connected to with **Connect** ([Hosts](#hosts)), until they close its connection with **Close Connection**. A Mac whose connection was closed isn't connected for being shown or the only one either, until the user opens it again or connects to it;
  - a Mac the user sent something that waits for a channel: an outbox command that may still be sent (a notification action, a shared instruction, a Live Activity's Stop), or a share with images, also after its connection was closed.

  What else waits for a Mac goes on its next channel: notification preferences, and a Live Activity's end (which is also sealed from time to time). The Macs the user opened or connected to stay connected in the background too (**Staying connected**, below); the app keeps the others' connections until it goes to the background. A try that failed is made again only while the Mac is still needed. A kept channel stays to be resumed when the Mac is next needed. The other Macs show **Not connected**. The host list shows how many of their sessions needed the user at their last connection since the app started, and nothing after a launch. The widget shows what they had at their last connection.
- **Connection states.** Each host shows one of these, in the host list and above its sessions:
  - **Connecting…** While an internet attempt waits, a note says how far it got: "Asking the Mac over the internet…", then after 15 s without an answer "The Mac didn't answer yet. Its app may not be running, the Mac may be asleep or offline, or the push was delayed. Still trying…", and once the Mac answered "The Mac answered. Connecting directly…". A late answer is still used.
  - **Online · local network** or **Online · internet**: the path of the channel. It changes when the channel moves to another path (below).
  - **Not connected**, with the reason of the last try, while it waits to try again or after the app stopped trying: the Mac wasn't found on this network (no internet path for it yet); the Mac didn't answer (the attempt expired without an answer); or "This network can't connect directly to the Mac. Try the iPhone's Personal Hotspot, or the same Wi-Fi as the Mac." (it answered, but the channel didn't open in time: within 10 s of the answer, and before the attempt expires).
  - **Not connected**, with no reason: the app is in the background and doesn't keep this Mac connected, or it isn't connecting to this Mac (above).
  - A host the app can't look for (no discovery key, no last address, and no push address of the Mac's) asks to be paired again.
- **Refusals.** A handshake or resumption `abort` is cleartext, so anyone on the network can send one. The app shows its reason only when it is one the Mac gives: the device was removed at the Mac, it isn't paired, no pairing is waiting, another device is pairing, or the handshake version is too new or too old for the Mac (shown as the update text below). Any other reason gets a generic text instead ("The connection was refused.", or for a resumption "The Mac didn't take the connection up again."), with the advice that fits the screen. The text that came goes only to the debug log, quoted and marked as unauthenticated. None of them removes the Mac: only an authenticated `unpaired` does ([Hosts](#hosts)).
- **Versions.** When the Mac and the app speak no protocol revision in common ([05-protocol](05-protocol.md#versions-and-compatibility)), the Mac's row and its session screen say which to update: "Update denrei on this iPhone." or "Update denrei for Mac on <Mac>." The app tries again every 5 minutes, and when it comes to the foreground. A Mac that doesn't know a command the app sends answers `unsupported`, and the app says "Update denrei for Mac to do this from this device." Pairing with such a Mac fails with the same texts; when it is the Mac's `pair.host` that doesn't fit, the app's cancel names the side that is too old, so the Mac's pairing window says which to update (an older denrei for Mac says only that the device cancelled; [05-protocol](05-protocol.md#pairing-messages)).
- **Retries** follow the backoff in [04-transport](04-transport.md#connection-lifecycle-device): 0.5 s to 30 s, or 5 s to 60 s after a try that sent an internet offer, with ±25 % jitter, and no sooner than a `Retry-After` the gateway gave for any offer to that Mac.
  - **`Retry-After`.** The internet path keeps that time per host, across attempts, connections and restarts after a network change, and sends no offer before it. A device attempt doesn't begin when that time is more than 15 s away: the try fails with the wait, and the next one comes after it.
  - **Failed POSTs.** A POST that failed without the gateway refusing it is sent again after 2 s (±25 % jitter, never under 1 s), the wait doubling up to the attempt's resend interval.
  - **Refused addresses.** An address of the Mac's that the gateway refused for good (`410`, or `403` for its binding) is marked gone, and the internet path isn't tried again until a newer one arrives.
- **Both paths.** Browsing for the Mac's tags goes on while an internet attempt is under way, so both paths stay eligible until one finishes its handshake. In device mode the end of the handshake decides, and only the winner sends `hello`.
- **Network changes.** `NWPathMonitor` runs while the app is active, and in the background while Macs are kept connected (below). It gives `denrei-rtc` the interface names in the order it reports them. When the network changes, a host waiting to retry tries at once. When the list of interfaces changed, one online lets its transport go and resumes its channel (below), and one connecting starts over.
- An internet channel's address isn't kept as the host's last address.
- **Resumption.** A channel whose transport is lost (the connection broke or went silent, carried a record that can't be authenticated or one after a gap, or the network changed) is kept, with the records it sent and the messages it received, and the next try resumes it ([06-security](06-security.md#channel-resumption)).
  - Each candidate of the path race, local or internet, sends `r1` first, one resumption at a time, and the first to switch wins.
  - A resumed channel goes on where it stopped, without `hello` or a replay. The app tells the Mac again whether it is in the foreground and sends the outbox.
  - While a resumption is under way the host shows **Connecting…**.
  - Only an `abort` answering `r1` or an authenticated error gives the channel up. Then the same transport runs the handshake and `hello`, and commands still waiting for a result on the old channel fail.
  - Without a transport the app sends nothing new on the channel; commands wait in the outbox as when offline.
- **Answers.** The Mac's `rtc.answer` and `rtc.reject` arrive as urgent sealed pushes: alerts with `content-available`, which iOS hands to the app's remote notification handler whether or not it may show notifications.
  - **In the foreground** the app's `UNUserNotificationCenter` delegate also gets one in `willPresent`, hands it on as well, and presents nothing. When both deliveries come, the second finds the message's `id` in the replay guard and does nothing.
  - **Opening.** The push service opens a push from a paired host with that host's key, and one from a host being paired over the internet with the key from the QR code. It hands the answer to the pending attempt it names in that mode.
  - **Dropped.** Other answers are dropped, and so are rejections with an unknown code or one that doesn't fit the attempt's mode (`revoked` for a device attempt, `pairing_closed` for a pairing one, `busy` for either).
  - **Waiting.** An offer's POST runs beside the wait for the answer: the answer may come before the gateway's response does, and a POST that failed without the gateway refusing it may have gone out, so the attempt waits on until its deadline.
- **Pairing over the internet.** Once a `pair.offer` has gone out, the Mac may hold the ticket for that attempt.
  - **Given up.** A pairing given up then (the sheet closed, the app locked) leaves the attempt open until its deadline, and the next try with the same link sends the same attempt again, with the same `attempt` id and `ice`.
  - **One try per link** runs at a time: a new one ends the last and waits until it has kept its attempt or given the link up, then resumes, starts or refuses.
  - **New code.** Once that deadline has passed, or an attempt has failed, the app asks for a new pairing code.
  - **Interrupted.** A pairing given up after the Mac's answer was applied (the phone locked while the two sides were connecting) can't be resumed, since its connection is gone with the app's sockets. The app says "Not paired: pairing was interrupted; start pairing again on the Mac and scan the new code".
  - **Local path.** When the local path takes the ticket, a kept attempt closes.
  - **Start.** Pairing starts the internet path when the tag hasn't shown up within 2 s ([06-security](06-security.md#pairing)), and only when the link has a pairing address and the app has a binding for its token. The offer's `reply` is an address of the app's issued for 10 minutes, for the Mac's answer only.
- **Push registration.** The app registers for remote notifications at launch and binds its token at the gateway as `ios`, with the device signing key as owner: the challenge arrives as a quiet push, which the app confirms, and it renews the binding when fewer than 30 days remain ([04-transport](04-transport.md#bindings)). The gateway URL and the APNs environment are build settings (sandbox for Debug, production for Release).
- **Push addresses.** It then signs a push address for each host (sent with `push.addresses`, first right after pairing), valid for 30 days.
  - It issues new ones when the token or binding changes, a third of an address's lifetime is left, or it would expire before the Mac app's address for the device; one the host hasn't acknowledged goes over the next channel, or as a quiet sealed push ([04-transport](04-transport.md#push-addresses), [05-protocol](05-protocol.md#signaling-messages)).
  - It does this in the foreground, at launch, after a quiet sealed push from that host, and in a background app refresh (`BGAppRefreshTask`, identifier `<bundle ID>.push-refresh`), which it asks for whenever it goes to the background and after each run. iOS decides when that runs.
- **The Mac app's address and the discovery key.** The Mac app's address for the device (from the pairing answer, `welcome`, `host` and `host.address`) is kept with the host's locator, highest `gen` first, and acknowledged with `address.ack`. The discovery key those messages carry is kept by its epoch alone, highest first ([05-protocol](05-protocol.md#hello)). Pairing a host again keeps the stored key if its epoch is higher, and the stored Mac app address if its `gen` is.
- **After the first unlock**, what quiet pushes need is readable.
- Going to the background, for each Mac not kept connected (below): `beginBackgroundTask` to send the outbox, then let the transport go and keep the channel. Image uploads aren't waited for: one cut off goes on from what the Mac has once a channel is up again ([Images](#images)). Notifications and Live Activities take over.
- **Staying connected.** The Macs the user opened or connected to stay connected in the background, as long as iOS lets the app run.
  - **Kept.** With one paired Mac, opening the app opens it, which keeps it as opening it from the list does.
  - **The task.** While any Mac is kept, the app holds one continued processing task (`BGContinuedProcessingTask`, identifier `<bundle ID>.connection.<UUID>`, registered just before it is submitted, to run at once or not at all). It asks for one when the user opens or connects to a Mac, and when it comes to the foreground with Macs kept. A short `beginBackgroundTask` covers the wait for it to start.
  - **What iOS shows.** iOS shows the task while the app is in the background, titled denrei: "Keeping your Macs connected". The text doesn't change once submitted, since iOS shows the banner again when it does; the user can swipe the banner into the Dynamic Island. The task's progress moves every 5 s, which iOS requires of a task that isn't stalled.
  - **In the background.** On going to the background, a kept Mac's channel tells the host the app left the foreground (`app.state`) and sends the outbox, and stays live; alerts reach the device again ([08-notifications](08-notifications.md#push-kinds)). Its connection retries and moves between paths as in the foreground. When one connects there, the app posts a local notification: "Connected to <Mac>".
  - **The end.** The task ends when no Mac is kept. When iOS or the user stops it, or it doesn't start within 3 s, the kept Macs go as the others did on going to the background. One stopped isn't asked for again until the user opens or connects to a Mac.
- Coming back: resume the kept channel while the Mac still keeps it (10 minutes) and the app wasn't terminated; otherwise reconnect with `hello` and resume cursors. When the Mac no longer has the events since the cursor, the timeline says "Earlier history is no longer available." (or "The Mac's history was reset.").
- The app asks for permission to show notifications once, after the first pairing, with an explanation of what they are for; never at launch. Settings offers it again, or the system settings once it was refused.
- Notification actions and the Live Activity's Stop don't open the app. Notification actions send sealed messages ([05-protocol](05-protocol.md#sealed-one-shot-messages)); Stop uses the channel first and a sealed message otherwise ([Live Activities and widgets](#live-activities-and-widgets)).
  - **Enrollment.** Every sealed message to a paired host, signaling included, names the device's enrollment (a `pair.offer`, sent before the enrollment exists, doesn't), kept with the host from `paired` and every `welcome`. A host stored without one (paired by an earlier version) gets no sealed message until a channel's `welcome` gives it: until then the internet path and the buttons wait for the local network.

## Accessibility and localization

- Dynamic Type everywhere, up to the largest accessibility sizes. An approval card with almost no room left (the keyboard open at a large text size) becomes a button that opens the whole request, with its actions, in a sheet.
- VoiceOver labels for tool rows and approval cards that read the full command. A diff reads its added and removed lines as such. Nothing behind the app lock can be reached.
- An approval whose diff is incomplete (`diff_partial`) says so and shows its full input from the start. It can still be allowed in the app, where all of the input is on the screen; only a notification withholds Allow for it ([08-notifications](08-notifications.md)).
- UI strings in English (the source) and Japanese, in a string catalog (`Localizable.xcstrings`) for each target and for `DenreiKit`, and the app's Info.plist texts in `InfoPlist.xcstrings`. [ios/GLOSSARY.md](../../ios/GLOSSARY.md) holds the Japanese terms.
  - **Checks.** `LocalizationTests` in DenreiKit checks every catalog:
    - each must exist;
    - each string must have a finished Japanese translation, well-formed plural and device variants, and the same format specifiers in both languages;
    - one English text must have one Japanese text across all catalogs.
  - **Updating.** `ios/scripts/sync-strings.sh <derived data>` updates the `Localizable` catalogs from a Debug build (`--check` only reports whether they are up to date).
  - **The Mac app.** denrei for Mac has its catalogs, and shares the glossary, the test and the script (`--mac`; [mac/README.md](../../mac/README.md#text)).
- The session and directory lists show an elapsed time in one unit, rounded down ("15 min", "3 hr"), and "now" under a minute; VoiceOver reads it as "15 minutes ago".
- What agents write, commands, paths and code are never translated. An error has an English `description` for the log and a localized text for the screen. Text the Mac writes for the user (results, reasons, notices, a diff it can't show, how a pairing ended) is shown by its code, with its values, in the app's language ([05-protocol](05-protocol.md#text-codes)); a code the app doesn't know is shown in the Mac's English, as it came. Only an alert's title, an abort's reason (cleartext, so only the few the Mac gives are shown at all) and the errors of `denrei` commands and the daemon's start on the Mac, which have no code, are matched word for word.
