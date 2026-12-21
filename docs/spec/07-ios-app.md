# 07. iOS app

Related ADRs: [0002](../adr/0002-native-ios-app.md), [0006](../adr/0006-attachments-as-files.md), [0007](../adr/0007-on-device-speech.md), [0019](../adr/0019-letting-connections-go-in-the-background.md), [0017](../adr/0017-signaling-through-a-relay.md), [0018](../adr/0018-reaching-a-mac-through-another-mac.md)

## Targets

| Target | Kind | Purpose |
| --- | --- | --- |
| `Denrei` | App (SwiftUI) | Everything the user sees |
| `DenreiShare` | Share Extension | Send text, URLs and images to a session. It leaves them in its own App Group, and the app takes and sends them |
| `DenreiWidgets` | Widget Extension | The attention widget ([Widget](#widget)) |
| `DenreiKit` | Swift package (local) | Protocol, crypto, transport, the relay client, the shared files and models, with the internet path from the `DenreiRtc` xcframework ([README](../../ios/DenreiKit/README.md)). Shared by all targets |
| `DenreiTests` | Unit tests | The app's own logic |
| `DenreiScreens` | UI tests, in a scheme of their own | Screenshots and accessibility audits of every screen, with made-up data |

Every target runs on iPhone and iPad, iOS 26.

What the app shares with its extensions, and with which (`ios/DenreiKit/Sources/DenreiKit/Shared.swift`):

| Shared through | With | What |
| --- | --- | --- |
| The App Group (`DENREI_APP_GROUP`) | No extension: the app's own | The hosts (`hosts.json`), the device outbox (`outbox.json`) and the settings (its `UserDefaults` suite) |
| The keychain access group (`DENREI_KEYCHAIN_GROUP`) | No extension: the app's own | The device keys: the signing key (in the Secure Enclave where there is one) and the box key that opens sealed replies |
| The widget group (`DENREI_WIDGET_GROUP`) | The widgets | The sessions that need you (`attention.json`) |
| The share group (`DENREI_SHARE_GROUP`) | The share extension | The sessions it may share to (`sessions.json`: per Mac the 50 most recently active that aren't closed, and every one that needs you), how to prepare images (its `UserDefaults` suite), and the queue it leaves what was shared in |

The widgets and the share extension have no keychain group and can't read the app's group, so neither can read keys, hosts or the outbox; what needs those (the outbox, signing) the app does when it takes a share.

The Xcode project is generated from `ios/project.yml` with XcodeGen, so its configuration stays reviewable in plain text.

## Screens

### Hosts

- The list of paired Macs, with their state ([connection states](#lifecycle): connected and over which path, or not connected and why) and a badge for sessions that need attention. A dot on the Mac's icon shows the state at a glance: green connected, orange and pulsing while connecting, red after a failed try, grey otherwise. Under the name, the state in the words the app uses everywhere: "Connected · Local Network", "Connected · Internet", "Connected · Through <hub>", "Connecting…" or "Not Connected", with what goes with it (how far connecting has got, why the last try failed, "You closed the connection", or for a Mac that uses the local network only and isn't connected, "Local network only") on one line, cut short: the Mac's screen has it whole. Which side to update gets two lines, since it is the user's to do. When a Mac can't be reached directly from this network, the reason says to try Personal Hotspot or the Mac's Wi-Fi.
- **Through a hub.** A Mac set to the local network only, linked to a hub on its network ([04-transport](04-transport.md#through-a-hub)), is reached through the hub away from that network. The app links the two by the Macs' own addresses from their latest `welcome` (`host.addrs`), or by a Mac's last address when it sends none, and keeps them with the last address; the hub forwards to the first of the Mac's addresses that shares a prefix with one of the hub's. Its row then says "Connected · Through <hub>". The row's menu has **Reach Through <hub>**, a check that is on while the link stands; turning it off keeps the app from using that hub for the Mac until it is turned on again. When the hub can't connect to the Mac, the row says "<hub> couldn't reach <Mac>. Connect to <Mac> on its network once, so the app learns its address." While the app connects through the hub, the steps and the row name the hub, which is the one asked and the one that answers; when the hub isn't reachable over the internet, doesn't answer in time, or has had too many requests, the row says so as for any Mac, with the hub's name, ahead of what the local network said. The hub is the first paired Mac in the list that fits. Turning the link off, or forgetting the hub, stops a try already under way: no more offers go, and an answer that comes back is not applied. When the hub is busy, the row names it.
- With one paired Mac, the app opens its sessions directly.
- **Connect** and **Close Connection**, a small button at the end of each row, a swipe from the leading edge, and in the row's menu: whether the app keeps the Mac connected while it is in the foreground ([Lifecycle](#lifecycle)). The button is a verb, never in a state's colour (the dot and the words say the state): **Connect** a small tinted capsule, **Close Connection** the same in grey. It offers what the user can change, not the state: **Close Connection** for a Mac the app connects to of the user's accord (even while it waits to try again), **Connect** for any other (even one connected only for something sent to it, which the row's button leaves out, so as not to offer to connect a Mac it says is connected).
- "Pair a Mac" opens the QR scanner. A link can also be pasted ([06-security](06-security.md#pairing)). Pairing asks for the device's name, which the Mac shows in its device list. A scanned link starts at once, and a pasted one when the user taps **Pair**.
- A pairing link opened from outside the app (the system camera, another app, a web page) opens the pairing screen at a step that asks whether to pair with the Mac that shows it, with the device's name and **Continue**, the step's one prominent button; **Cancel** is in the navigation bar, in place of **Close**, as it is while the words are compared and while the app waits for the Mac; the other steps (scanning, connecting, done, failed) have **Close**. Nothing is sent before **Continue**.
- While pairing, once the Mac shows the words too, the app shows the six words, numbered 1 to 6 as the Mac numbers them, under "Check the words of <Mac>", with **Words match**, the one prominent button, and **Cancel** in the navigation bar: "<Mac> shows six words. If they are the same, tap Words match, and confirm them on the Mac too. If not, tap Cancel: someone else may be pairing."
  - When the Mac's name reads as that of another Mac already paired, with another id (ignoring case, accents, width and spaces), the warning shows with the words, before **Words match**.
  - **Words match** tells the Mac, and the app waits with "Waiting for the Mac…" and "Confirm the same words on <Mac> too." until the Mac's user confirms (or already has). The Mac is added only then ([06-security](06-security.md#pairing)).
  - **Cancel**, or closing the screen, tells the Mac, and nothing is stored on either side; so does closing it while "Connecting to the Mac…" once the pairing request has gone out, as the Mac may show the words already. When the Mac's user cancels, the app says "Cancelled on the Mac."; when 5 minutes pass, that the pairing timed out.
  - A Mac paired as the user cancelled here, or one that couldn't be saved, is unpaired again at once (below), so the Mac drops the device too. A Mac paired again that couldn't be saved stays as it was in the list, and takes the Mac's new enrollment from its next `welcome` ([Local storage](#local-storage)).
- **Forget** (a swipe from the trailing edge, never a full swipe, or "Forget <Mac>") unpairs a Mac on both sides ([06-security](06-security.md#unpairing)), after "Forget <Mac>?": "This device stops connecting to <Mac>, and <Mac> is told to remove it. To use it again, pair again."
  - The app first stores a pending unpairing for the Mac in the Keychain, then the list without it; when either can't be saved, the Mac stays and the list says "<Mac> wasn't forgotten: the list of Macs couldn't be saved. Try again." Then the Mac goes from the list, and the app tells it with `unpaired`: on the channel if one is open, or else through the relay under the Mac's grant for the device, again after a minute, doubling up to 6 hours (or later, when the gateway asks), until the Mac takes it. The Mac then revokes the device, as its device list does.
  - While the app is in the foreground, it also looks for the Mac on the local network, and when it finds it, connects only to send `unpaired`: when the network changes, when the app comes to the foreground, and when Bonjour shows the Mac, and otherwise every 30 s, doubling up to 10 minutes. It keeps trying, both ways, until the Mac takes it, for 30 days at most; a Mac with neither a usable grant nor a way to be found on the network is given up at once ([06-security](06-security.md#unpairing)).
  - The list says "Removing from <Mac>… The Mac will be told when it is reachable." while it tries, with **Stop Trying**. Stopping (after "Stop trying to tell <Mac>?") deletes what was kept for that Mac, its grant, discovery key and last address included, and the list says "<Mac> wasn't told. To remove this device there too, choose Paired Devices… in the denrei menu on the Mac, and revoke it." until dismissed.
- **Removed at the Mac.** A Mac that revoked the device tells it the next time the device reaches it: a sealed `unpaired` in the relay's reply to a request, or `unpaired` on a channel just authenticated, each checked with the pinned host key and naming the enrollment the app holds (or none). It removes the Mac as **Forget** does, without an `unpaired` of the app's own. The list then says "<Mac> removed this device. To use it from here again, pair it again." until dismissed. An older enrollment's `unpaired`, or a replayed one, removes nothing. A Mac can't reach the device on its own, so a device that doesn't try to connect keeps the Mac in its list until it does.
- **A cleartext refusal** (such as "this device is not paired") removes nothing by itself, since anyone on the path can send one: the Mac's row shows the reason ([Lifecycle](#lifecycle)) with a **Forget <Mac>** button.
- Instructions shared from another app that couldn't be sent are listed under **Shared, not sent** ([Share extension](#share-extension)).
- With no notifications, what needs the user shows here when the app is open: the badge of each Mac, as the app last saw it, and the widget's count ([Widget](#widget)).

### Sessions (per host)

- Sections: **Needs you** (awaiting approval), **Running** (running or stopping), **Waiting for you** (idle, rc on), **Disconnected** (rc off, whatever its turn), **Closed** (collapsed). In each, the most recently active first; sessions with the same time keep a fixed order (by id).
- Above them, when there are any:
  - **Shared from other apps**: the instructions waiting in the device outbox ("Waiting to be sent", "Sent, not confirmed yet"), with **Send Again** and **Discard** once they are too old to send ("Not sent"; [Share extension](#share-extension)).
  - **Shared, not sent**.
  - **From the Mac**: the host-wide notices (below).
- Each row: the agent icon, the label (default: the directory's name), the time, the agent and where it runs ("Claude Code · Mac Terminal", "Mac desktop app", "Launched from the App"; the state is the section's, but for "Stopping…", added after them, as stopping sessions share the running ones' section), and the last line of the reply.
- Swipe actions, in this order from the edge: Disconnect (rc off, while rc is on), Rename, and End. A full swipe runs none of them, and a button that doesn't apply leaves the others in place. Stop is in the session's screen. Disconnect asks first, since a device can't connect a session again: that takes `/denrei:on` (Claude Code) or `$denrei:on` (Codex) in the session on the Mac, and the confirmation names the command for the session's agent. End is for launched sessions, after a confirmation; also after the launch ended, when a `launch.stop_failed` notice says what it started couldn't be stopped (End tries again), until a `launch.stopped` notice of that launch says a stop worked.
- Host-wide notices (a launch with no session that couldn't be stopped) are listed under **From the Mac** until dismissed (a swipe), or until the Mac says the stop worked. One about a launch opens its page, which offers End again (after a confirmation).
- **The connection.** Under the Mac's name, the state in the list's words ("Connected · Local Network", "Connecting…", "Not Connected"). The toolbar has a "…" menu and "+" (below); the menu has **Launched** (below), and a section headed by the state with **Connect** or **Close Connection** ([Hosts](#hosts)) and, for a Mac linked to a hub, **Reach Through <hub>**.
  - While the Mac isn't online, a card above the sections says how connecting goes. While connecting: for how long, and on the internet path three steps, **Ask the Mac**, **The Mac answers** and **Connect directly**, with the note of the step under way (the step turns orange once the Mac hasn't answered for 15 s, as a request comes back); before an internet attempt, "Looking for the Mac…". After a failed try: its reason, in full, with **Try Now** and **Close Connection**. When the user closed the connection: "You closed the connection to this Mac." and **Connect**. For a Mac whose latest `welcome` said it uses the local network only (`host.internet`, [05-protocol](05-protocol.md#hello)), the card also says "This Mac uses the local network only. Join its Wi-Fi, or share this iPhone's connection with it.", and the app never tries the internet path to it.
- A "+" button opens New session. It is disabled while the Mac isn't connected, unless a launch still waits for its answer or a refusal hasn't been read.
- Launches still starting, from any device, are listed above the sections; each opens its "Starting…" view. A launch from this device that failed stays there until its reason was seen or it was dismissed.
- **Launched**, in the "…" menu while there is something to End (a launch still starting or running, or an open launched session, one whose stop failed included), lists them, to End several at once. The Ends go one at a time while the list is shown; if it closes, or the app leaves the screen, the rest aren't sent and are listed as not sent.

### Session

A chat timeline, newest at the bottom, with what the session does now and the composer pinned below it:

- **User messages**, marked "Mac" when typed at the Mac (`origin` `pc`); others are unmarked, since nearly all are a device's. The app doesn't tell this device's from another's (it doesn't use `message.user`'s `device`). Attached images appear as thumbnails. A device's instruction (`message.user` with `command_id`) also shows how far it got, from its `prompt.state` events, with a small grey mark: "Delivered" (`delivered`) and "Sent to Codex" (`sent`) only under the latest instruction, where it confirms the last send; "May not have arrived" (`unknown`, in the warning colour) and "Not delivered" (red) under every one that has them. A message without `command_id` (from the Mac, or with no state in the history the app got) has no mark. VoiceOver reads each bubble's mark. An instruction that names a slash command (`message.user` `command`) shows it as typed, the name in a monospaced face: "/review-pr 42" (Codex: "$cgreet Frank").
- **Instructions on their way.** An instruction sent from this device shows at the end of the timeline from when it is handed to the channel until it is handed to the agent (`sent` or `delivered`; its `message.user` follows): "Sending…", then "Queued" (with its place) while the Mac keeps it queued. One whose answer was lost shows "May not have arrived" until it is sent again (with the same command). These are kept in memory for this run of the app only: after a restart, a queued instruction shows as the "Queued" notice, as another device's does.
- **Instructions not delivered.** One the Mac refuses in the command's result stays in the composer, which says why; nothing in the timeline shows it. One refused or discarded later (`prompt.state` `rejected` or `discarded`, while it shows as on its way) stays as a bubble where it was sent, marked "Not delivered", with **Why** (the reason, in a popover) and **Send Again**, which sends its text as a new instruction from an empty composer (not for one with images: those are added again in the composer). Refused again, its mark counts: "Not delivered · 2 times". One dropped because an image was gone (`attachment_gone`) goes back into the composer, and a notice says so.
- **Assistant messages**, rendered as Markdown. Code blocks are scrollable, with a copy button. Intermediate text is shown lighter than the final reply. A final reply that repeats the intermediate text right before it (read from the transcript before `Stop` came, [02](02-agent-adapters.md#mirroring)) replaces it, so it shows once.
- **Tool rows**, compact (`Bash: Run the tests`, `Edit src/foo.ts +12 −3`), with a mark for how it went: running, done, failed, or denied (its approval was denied, so it never ran). Tool calls next to each other share one outlined box, a line between them. For a tool whose summary is a file's path (Read, Write, Edit, MultiEdit, NotebookEdit), a path cleanly under the session's directory (no empty, `.` or `..` part) shows relative to it; any other summary, a search pattern or a command, stays as it came, and so does a path under `/`. VoiceOver and the expanded input keep the path whole. Tapping one expands it to its unified diff when there is one, otherwise its input as the daemon mirrored it (masked, long strings shortened), and the output excerpt. A diff also opens **Full Screen**, where long lines scroll or, with **Wrap Lines**, wrap.
- **A finished turn's tool calls fold** into one line: "5 tools · 1 file edited · 1 failed +2 −1", with how many were denied too. The fold runs from the turn's first tool call to its last, with the intermediate text between them; the final reply never folds, nor does a turn with fewer than 3 tool calls, one with a warning or an error between them, or the turn that runs. Tapping the line shows them. A turn starts at each user message.
- **What a command said.** A `command.output` event (`/context`, `/usage`) is a card: the command's name, then its text as Markdown. A long one shows its first part, faded out, with **Show all**. How a command run by the daemon went otherwise comes as a notice (`command.compacted`, `command.failed`).
- **Approval cards**, pinned above the composer while pending: the tool, the full command or diff, and the buttons **Deny** (outlined, with an optional reason), **Allow for this session** (Claude only, outlined) and **Allow** (prominent). What Allow covers (Claude's session rules, or Codex's note that it applies to this request only) is above the buttons. In its last hour, a countdown ("8:52 left") shows when the request will go back to the Mac. Optionally, approvals require Face ID (Settings).
- **Notices**, small grey lines, centred: connected, disconnected, queued (another device's instruction), and so on. Colour is only on the mark of a warning (orange) or an error (red). The same notice said again in a row shows once, with a count: "Connected from a device (3 times)". A state the instruction's own row shows (above) isn't repeated as a notice. A notice the user can act on (`claude_not_resumed`, `claude_resume_stopped`, `claude_settings_stopped`) is a card instead: what happened in a few words, what to do next, **Copy Command** for its `hint` (`claude attach …`), and the Mac's whole text under **Details**.
- **The status line**, between the approval card and the composer, says in one line what the session does now, the first of these that holds:
  - The Mac isn't connected: which side to update, or why, or how far connecting has got (a red, orange or grey dot, as in the Mac's row).
  - The session has ended, or remote control is off ("Turn it on at the Mac").
  - "Restarting with the new settings…" while the summary says `launch.restarting`, or "Compacting the conversation…" while its `restart_reason` is `compact`.
  - While its turn runs: an indicator, what the turn does, and the time since it started. "Thinking… 12 s" while no tool runs; "Running Bash" for the tool that started last and hasn't finished (its row says what it is about; a tool whose approval was denied no longer counts); "Waiting for your approval" while the turn awaits one, shown only when something else runs too, since the card says it; "Stopping…" while a stop is under way. The time counts from the `at` of the turn's `turn.updated` that started it (the Mac's clock, so a clock difference between the two shifts it; it never goes below 0). When that event isn't in what the app got (a turn that started before the history it fetched), it counts from when the app first saw the turn run, from the welcome or a `session.updated`.
  - Between turns, while something runs in the background: "2 running in the background".
  - Otherwise there is no status line.
  - **What runs besides the turn** (rc on): the session's subagents and the background tasks its turn left running (`subagents`, `background`) add "· 2 more" to the line, and tapping it opens the **Running** sheet, one line each with an icon: "Subagent (Explore)", "In the background: npm run dev". A subagent listed among the background tasks isn't listed again. While a background subagent runs between turns, the sheet says that the agent goes on when its subagents finish and that what is sent is delivered after that. A background task's result, when the agent takes it up, comes as a notice ("A background task finished: …"), and its turn shows in the status line like any other.
  - Calm: small, secondary text. With Reduce Motion the indicator is still (no animated dots). VoiceOver reads the state, with the tool's path whole, not the dots, and the time only in whole minutes, so nothing is announced every second.
- The header shows the session's name and, under it, the agent, where it runs for one started at the Mac ("Mac Terminal", "Mac desktop app"), and the directory, with the home directory as `~` (`/Users/<name>`): "Claude Code · Mac Terminal · ~/src/infra". While the Mac isn't connected, it says that instead, in the warning colour. Its menu has **Copy Path**, **End Session** for launched sessions, and for those an "Open on Mac" sheet with the command to copy (`attach_hint`: `claude attach <short id>`, or `codex resume <thread id>` with the advice to End the session first).
- Launched sessions also have **Settings…** in the menu, and the composer's model chip opens it too. Its sheet shows the model, effort and (Claude Code) permission mode the session runs with, from the summary's `launch.settings`, with the same pickers as New session (from `launch.models`, asked for as the sheet opens). **Apply** sends `launch.settings` with all of them; it is disabled, with the reason below the pickers, while the Mac isn't connected, rc is off, a turn runs or an approval is open, the session is restarting, or nothing changed.
  - Claude Code restarts to take new settings. While the summary says `launch.restarting`, the status line says "Restarting with the new settings…" and the model chip shows a spinner. Codex takes them from its next turn.
  - For Codex, a model or effort that is set has no Default to go back to: the Mac refuses one left out, so the sheet offers Default only while it is the default, and says why.
  - The result's message ("restarting", "applies from the next turn", "unchanged") is shown as a notice, and how it went comes as the `launch.settings_changed` or `launch.settings_failed` notice. A refusal (`bad_setting`, `busy`, `not_launched`, and the session's usual codes) is shown like any other command error.
- An empty timeline says that instructions and replies show there.

### Composer

- Dragging the timeline down closes the keyboard with it, and a tap on the timeline closes it.
- One rounded box with a soft fill, on the page's own colour (in light mode with a faint edge too); the timeline fades out above it, and below it is only the home indicator's margin. In the box: the images as removable chips, a multi-line text field with normal iOS text input (including the system dictation button), then a row with **+**, the model chip, **Mic** (denrei's own voice input, below) and the send button. **+** and **Mic** are plain glyphs in the secondary colour; only the send button is a filled circle, in the accent colour while there is something to send or a turn to stop, and quiet grey while the field is empty. What went wrong with a send, or why dictation wasn't sent by itself, is a line at the top of the box. The slash command palette opens above the box.
- **+** is a menu with **Commands** (while the field is empty: it types `/` and opens the palette), **Photos** and **Camera**; with 6 images, the most a message takes, they are disabled and the menu says so. **Paste** shows beside the image chips only while the pasteboard holds an image (asked without reading it); it is a `PasteButton`, so there is no paste permission prompt. Images can be dropped on the box too.
- **The model chip**, for a launched session only, as secondary text with a small chevron: its model (the catalog's name, or the id until the catalog is loaded; when none is set, the name of the model `launch.models` marks as the default (`default`), with its default effort when the catalog gives one; without a mark, for Codex the catalog's first model, which Codex runs unless its configuration on the Mac says otherwise, and otherwise "Default"), its effort in secondary text, and Claude Code's Plan or Don't Ask mode ("Opus 5.5 High", "Opus 5.5 · Plan"). Tapping it opens Settings. At the largest text sizes it takes a line of its own.
- The send button: **Send** (an arrow in a circle). While the session's turn runs or awaits an approval, it is **Stop** (a square in the accent circle) while nothing is written (it stops the turn, `turn.stop`), and **Add to Queue**, with the word, once something is; the field says "Instruction to queue". The instruction is delivered when the turn ends, and its queue position is shown. While a stop is under way it is a spinner.
- The field says "Type an instruction", or why nothing can be sent: "Not Connected", "Remote Control Off", "Closed".
- Unsent text is kept per session while the app runs (not across a restart).
- **Slash commands.** While the field holds only a command's name being typed, `/` and what follows it (for Codex, `$` too), a palette opens above the box with the session's commands that match, in three sections: **Commands** (the agent's custom commands), **Skills** (for Codex, all of its own) and **Built-in**. Names that start with what is typed come first, then those that contain it, with the typed part in the accent color; descriptions aren't searched. Each row has the name as written (`/review-pr`, a Codex skill `$cgreet`), where it comes from at the right (Project, User, a plugin's name, and for Codex Repository, System or Admin), and a line under it: the command's description, or what the app does with it. A command the session can't run (`run: none`) is listed greyed out, with why: "Only in sessions started from the app" (`launched_only`), "Can be run only at the Mac" (`user_only`). About four and a half rows show; the rest scroll. VoiceOver reads "slash review-pr, Project", then the line.
  - The list is `commands.list`, asked for when the palette opens and kept per session for 10 minutes, the daemon's own time for it. Meanwhile the palette says "Loading commands…"; without a connection, "Connect to the Mac to see commands"; if it can't be loaded, why. An older Mac that doesn't know `commands.list` (`unsupported`) gets `/model` for a launched session, and nothing for another.
  - Choosing a command doesn't send it. One the agent runs (`run: agent`) is written into the field with a space after it, `/review-pr `, and its argument hint shows above the field (`[number]`). `/model` and `/effort` (`settings`) open Settings…. `/context` and `/usage` (`daemon`) are sent as `session.command`: a notice says it runs, and what it says comes as a card. `/compact` asks first ("Compact the conversation?"), then is sent the same way, with what follows its name as the instructions for the summary. `/clear` and Codex's `/new` (`new_session`) ask "End this session and start a new one here?", then end the session (`session.end`) and launch a new one in its directory with its settings; the app goes to the new launch.
  - Sending an instruction that starts with a command the list has, `/review-pr 42`, sends it with `command` (`name`, `args`) and the text written for the agent: `/review-pr 42`, or `$cgreet Frank` for Codex. A typed built-in the app runs itself (`daemon`, `settings`, `new_session`) is run as when chosen, not sent. Any other text, an unknown command included, is sent as it is.

### New session

- Pick Claude Code or Codex, then a directory from the recent candidates (searchable, newest first, with a git badge, paged; if the Mac's list changed so that a page's cursor is refused, the list loads again from the start). Optionally turn on Worktree. Write the first prompt with the same composer, images and voice included.
- Once the Mac accepts the launch, the app opens it. It shows "Starting…" until `launch.updated` says the launch is bound, then the session it names. A failed launch shows its reason, and End cancels one that is still starting. Launches are sent only over a channel.
- Candidates without a Git badge offer no Worktree.
- A **Model and Permissions** row (for Codex, **Model and Effort**), collapsed, shows "Default" until something is changed. Opened, it has:

  | Setting | Options |
  | --- | --- |
  | AI Model | Default; the models of the agent's catalog by their names, with the version (`launch.models`), in its order: for Claude Code, the models it lists on the Mac (or the Mac's own list, Opus 5.5, Fable 5.2, Sonnet 5.5, Haiku 5.5, when they can't be read; its config may say otherwise), for Codex, its own catalog; Other…, a name to type in, checked as the Mac checks it (1 to 64 letters, digits and `.-_:[]`, not starting with `-`) |
  | Effort | Default; for Claude Code, the levels of the model picked (low, medium, high, extra high or max). For Codex, the levels the catalog has for the model picked (or typed in), its default marked "(model default)" only where Default isn't offered (a running session's Settings…), so that the picker says "default" one way; for Default, those of the catalog's first model, unmarked, since Codex's configuration on the Mac may choose the model and effort; for a model the catalog doesn't have, or without a catalog, minimal, low, medium, high or extra high |
  | Permission mode (Claude Code only) | Default, Manual, Accept Edits, Auto, Plan or Don't Ask, each with what it does in a line. `bypassPermissions` is never offered. |

  The app asks for `launch.models` when the form opens or the agent is picked, and again once connected, and keeps the models it has meanwhile. Until the first answer, or when the Mac has no models for the agent (an older Mac answers with an error), the agent has Default and Other… only, and its fixed effort levels. A model the form began with (remembered, or the session's) that the catalog has is then picked by its name; one being typed in stays in its field. A model is shown by its catalog name ("Opus 5.5") wherever the app shows it, the Settings… sheet and a launch's summary included; one the catalog doesn't have, by its id as it is. A level the app has no name for is shown as the Mac gave it. Picking another model, or Default, sets an effort it doesn't take back to Default (in Settings…, where Codex has no Default to go back to, to the model's default, or its first level when the catalog gives none). Other… keeps the effort, as no model is typed in yet. An effort set that the model doesn't list is still shown.

  Each one left at Default is left out of `launch.start`, so the agent's own default applies. What was launched with is remembered per agent on this device, and the next New session for that agent starts from it.
- A refused launch or End says why in plain words (`not_found`: pick another directory, `limit`: end a launched session first, `stale`: try again). A launch that failed because Claude Code doesn't trust the directory yet says to accept the trust prompt on the Mac and launch again.
- A launch whose answer didn't come (a timeout, a dropped channel) is kept until answered, also across restarts of the app: Launch sends it again with the same `command_id`, so it starts once, unless the user changes the request. A `launch.updated` naming its `command_id` answers it too, and any launch naming one this device sent is this device's (its failure is shown until seen).
- A launch this device last saw active, which the next `welcome` no longer lists (as a launch, or as the launch of an open session) and whose end the replay doesn't show, is shown as ended (or failed, if it was still starting), until a later `welcome` or event says otherwise. Without a host cursor (a cold start), `hello` resumes host-wide events from 0, so launches that ended meanwhile show as ended even while their sessions are still listed.
- Of launches that have ended, the app keeps the latest 50 besides those still shown, and up to 20 unseen failures.

### Settings

Settings are stored in the App Group's `UserDefaults` suite (`ios/Denrei/Sources/App/Settings.swift`), and stay on the device.

| Group | Setting | Default | Options |
| --- | --- | --- | --- |
| Security | Lock the app: Face ID (or the passcode) on open and after some time in the background | Off | Lock after: immediately, 1, 5 (default) or 15 minutes |
| | Face ID for approvals | Off | On or off |
| Voice | Language | Automatic | Automatic, Japanese, English |
| | After dictation | Review first | Review first, Send directly ([Voice input](#voice-input)) |
| | Read replies aloud | Off | On or off |
| | Hands-free with headphones | Off | On or off; shown only with Read replies aloud |
| Images | Maximum size (long edge) | 2048 px | 1024, 2048 or 4096 px |
| | Format | Automatic | Automatic, JPEG, PNG ([Images](#images)) |

Besides the table, Settings covers these:

- **Turning a protection off** (the app lock, a longer lock time, Face ID for approvals) asks for Face ID or the passcode first. Both protections need a device passcode.
- **About**, the last section, holds what isn't a setting:
  - the version;
  - **Internet**: how this build reaches Macs away from their network, "Through the gateway", or "Off in this build" for a build without a gateway URL ([08-setup-and-operations](08-setup-and-operations.md#building-it-yourself)); the section's footer says that the gateway's relay forwards only encrypted messages;
  - **Acknowledgements**: the licenses of denrei and of the code the app is built from;
  - **Debug log**: the app's in-memory log. It holds no content, only events and ids, and can be shared.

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

## Widget

- **The attention widget** (a small Home Screen widget, and circular and rectangular Lock Screen accessories, "Needs You") shows how many sessions need you, from what the app last shared with it, and when the app saw that. Tapping it opens the first session that needs you.
- **Updates.** The app shares that again, and so updates the widget, whenever a session of a connected Mac starts or stops needing you. What a Mac not connected to since the app started last showed stays. Nothing else updates it: no push reaches the device.
- **Unavailable.** When the widget can't read it (before the phone is first unlocked, or before the app ran), it says it is unavailable and reads again 15 minutes later.

## Share extension

The user picks a Mac (one named like another shows the start of its id) and one of its sessions under remote control (the most recently active first), from the list the app last shared; the choice is of that Mac's session, and is checked again against the list when it is sent.

- **What it takes.** The extension takes text, at most one web link and up to six images. The instruction is made of the shared text and link.
- **Images.** Shared images are read from their files, prepared as the composer prepares them and written to the queue one at a time, at most 40 MiB in all, each given 20 seconds. Text and links get 20 seconds too.
- **Not included.** What wasn't read, was too large or didn't fit is listed under **Not included** before Send.
- **Cancel** removes the images written.

The extension leaves the instruction in its own group's queue, which holds at most 20. The app takes it when it runs:

- **Without images**, it goes into the device outbox, as it was shared (its id as its `command_id`, its `sent_at` when it was shared), and goes on the Mac's next channel: once it is too old to send it shows as not sent, with **Send Again** and **Discard** (under **Shared from other apps** in the Mac's sessions).
- **With images**, which go only over a channel, it waits in the queue until the app has a channel to that Mac. Then the app uploads the images, stores their ids with the instruction (under the queue's lock) and after that sends `prompt.send` with the shared entry's id as its `command_id`. So sending it again, also after a restart, runs it once and with the same uploads. Its `sent_at` is when it was shared, so the Mac refuses it if the session's remote control was turned on again since. One shared more than 10 minutes before the app could send it isn't uploaded at all.

One refused or too old, and one for a Mac no longer paired, stays as **Shared, not sent** with why (in the list of Macs, and in its Mac's sessions) until it is discarded; the session's timeline says so too. Image files no instruction names (an extension that ended while it worked) go after an hour.

## Rendering

- Markdown: a native renderer for blocks (headings, lists, tables, code), with inline styles from `AttributedString`: a small in-house block parser, no third-party library ([Q9](../open-questions.md)).
- Diffs: a native unified view with line numbers, and colors for added and removed lines.
- Long outputs and diffs are collapsed after 30 lines, with "show all".

## Local storage

- The timeline is kept in memory. On each connection `hello` resumes from its cursors, and asks for the latest 300 events of each session it has no cursor for (`want.history`, [05-protocol](05-protocol.md#hello)).
- The app keeps no event cache. One is designed but not built: an event cache per host and session in SQLite, in the App Group container, so that a session shows its last events at once and the app works offline (read-only), following the daemon's retention and limited to 200 MB per host.
- The device outbox (shared instructions not yet sent, or sent and not confirmed): a JSON file in the App Group container (`outbox.json`), changed under a file lock. It holds at most 200 commands and 2 MiB.
- The image cache, in the app's Caches directory ([Images](#images)).
- Settings in `UserDefaults` (App Group suite).
- When a write fails (a full disk, Keychain trouble):
  - **A paired Mac** that can't be saved isn't added (the app goes back to its previous list of Macs), and pairing says so. The device keys are the device's own, used with every Mac, so they stay. The app unpairs the Mac again, so it drops the device entry too. When that Mac is still in the list from an earlier pairing, it isn't unpaired: the Mac's new enrollment replaced the earlier one there, so the Mac in the list takes it, and a new grant, from its next `welcome`.
  - **A pending unpairing** that can't be saved (the Keychain locked before the first unlock) is kept in memory and saved once it can be; a failed save is tried again.
  - **Host details from a `welcome`** (the discovery key, the grant, the enrollment) that can't be saved are rolled back, and the channel reconnects so the next `welcome` brings them again.
  - **The last address** is only a cache: a failure to save it is logged and nothing else.
  - **A discovery key** that couldn't be saved, followed by an address change of the Mac, leaves the app unable to find that Mac on the local network until a channel over the internet path brings it again, or it is paired again.

## Lifecycle

- In the foreground: choose a path (local first, then internet), handshake, `hello` with resume cursors, then live ([04-transport](04-transport.md#choosing-a-path)).
- **Which Macs.** In the foreground the app connects only to the Macs it needs. Each internet attempt costs relay requests and a gathering of candidates, and holds sockets, on the device and on the Mac. The app connects to:
  - the only paired Mac, and a Mac just paired;
  - the Mac whose screens are open (its sessions, a session, a launch);
  - every Mac the user opened, or connected to with **Connect** ([Hosts](#hosts)), until they close its connection with **Close Connection**. A Mac whose connection was closed isn't connected for being shown or the only one either, until the user opens it again or connects to it;
  - a Mac the user sent something that waits for a channel: a shared instruction in the outbox that may still be sent, or a share with images, also after its connection was closed.

  The app keeps these connections until it goes to the background, and connects again to those still needed when it comes back. A try that failed is made again only while the Mac is still needed. A kept channel stays to be resumed when the Mac is next needed. The other Macs show **Not Connected**. The host list shows how many of their sessions needed the user at their last connection since the app started, and nothing after a launch. The widget shows what they had at their last connection.
- **Connection states.** Each host shows one of these, in the host list and above its sessions:
  - **Connecting…** While an internet attempt waits, a note says how far it got: "Asking the Mac over the internet…", then, once 15 s have passed without an answer, "The Mac didn't answer yet. It may be busy finding a way to connect. Still trying…", and once the Mac answered "The Mac answered. Connecting directly…".
  - **Connected · Local Network**, **Connected · Internet** or **Connected · Through <hub>**: the path of the channel. It changes when the channel moves to another path (below).
  - **Not Connected**, with the reason of the last try, while it waits to try again or after the app stopped trying: the Mac wasn't found on this network (no internet path for it yet); "The Mac isn't reachable over the internet. Is it awake, with denrei for Mac running?" (the relay answered at once that the Mac isn't connected to the gateway); the Mac didn't answer over the internet in time (the attempt expired without an answer); too many requests to the Mac over the internet for now (the gateway's rate limit); or "This network can't connect directly to the Mac. Try the iPhone's Personal Hotspot, or the same Wi-Fi as the Mac." (it answered, but the channel didn't open in time: within 10 s of the answer, and before the attempt expires).
  - **Not Connected**, with "You closed the connection" when the user closed it, "Local network only" for a Mac that uses the local network only, and no reason otherwise: the app is in the background, or it isn't connecting to this Mac (above).
  - A host the app can't look for (no discovery key, no last address, and no usable grant, or a build without a gateway) asks to be paired again.
- **Refusals.** A handshake or resumption `abort` is cleartext, so anyone on the network can send one. The app shows its reason only when it is one the Mac gives: the device was removed at the Mac, it isn't paired, no pairing is waiting, another device is pairing, or the handshake version is too new or too old for the Mac (shown as the update text below). Any other reason gets a generic text instead ("The connection was refused.", or for a resumption "The Mac didn't take the connection up again."), with the advice that fits the screen. The text that came goes only to the debug log, quoted and marked as unauthenticated. None of them removes the Mac: only an authenticated `unpaired` does ([Hosts](#hosts)).
- **Versions.** When the Mac and the app speak no protocol revision in common ([05-protocol](05-protocol.md#versions-and-compatibility)), the Mac's row and its session screen say which to update: "Update denrei on this iPhone." or "Update denrei for Mac on <Mac>." The app tries again every 5 minutes, and when it comes to the foreground. A Mac that doesn't know a command the app sends answers `unsupported`, and the app says "Update denrei for Mac to do this from this device." Pairing with such a Mac fails with the same texts; when it is the Mac's `pair.host` that doesn't fit, the app's cancel names the side that is too old, so the Mac's pairing window says which to update (an older denrei for Mac says only that the device cancelled; [05-protocol](05-protocol.md#pairing-messages)).
- **Retries** follow the backoff in [04-transport](04-transport.md#connection-lifecycle-device): 0.5 s to 30 s, or 5 s to 60 s after a try that sent an internet offer, with ±25 % jitter, and no sooner than a `retry_after` the gateway gave.
  - **Relay requests.** Within an attempt, a relay request that failed on the way is sent again after 1 s, the wait doubling up to 8 s; a reply without an answer (the Mac still gathering) is followed by the same offer again after 0.5 s. A request the gateway refused for good (a bad grant, a request too large) ends the attempt ([04-transport](04-transport.md#relay)).
- **Both paths.** Browsing for the Mac's tags goes on while an internet attempt is under way, so both paths stay eligible until one finishes its handshake. In device mode the end of the handshake decides, and only the winner sends `hello`.
- **Network changes.** `NWPathMonitor` runs while the app is active. It gives `denrei-rtc` the interface names in the order it reports them. When the network changes, a host waiting to retry tries at once. When the list of interfaces changed, one online lets its transport go and resumes its channel (below), and one connecting starts over.
- An internet channel's address isn't kept as the host's last address. The local network only mode of a Mac (`host.internet` false in its `welcome`) keeps the app off the internet path to it.
- **Resumption.** A channel whose transport is lost (the connection broke or went silent, carried a record that can't be authenticated or one after a gap, or the network changed) is kept, with the records it sent and the messages it received, and the next try resumes it ([06-security](06-security.md#channel-resumption)).
  - Each candidate of the path race, local or internet, sends `r1` first, one resumption at a time, and the first to switch wins.
  - A resumed channel goes on where it stopped, without `hello` or a replay. The app sends the outbox.
  - While a resumption is under way the host shows **Connecting…**.
  - Only an `abort` answering `r1` or an authenticated error gives the channel up. Then the same transport runs the handshake and `hello`, and commands still waiting for a result on the old channel fail.
  - Without a transport the app sends nothing new on the channel; commands wait in the outbox as when offline.
- **Answers.** The Mac's `rtc.answer`, or its `rtc.reject`, comes back as the relay's reply to the request that carried the offer, sealed to the device's box key ([04-transport](04-transport.md#signaling)).
  - **Opening.** A reply from a paired host is opened with that host's key, and one from a host being paired over the internet with the key from the QR code. Through a hub, the reply is the hub's, opened with the hub's key; the channel's handshake still pins the Mac behind it.
  - **Dropped.** A reply that doesn't open, a rejection with an unknown code, and one that doesn't fit the attempt's mode (`busy` fits either, `revoked` a device attempt, `pairing_closed` a pairing one, `unreachable` only a device attempt through a hub) are dropped, and the attempt goes on until its deadline.
  - **Spent tickets.** A pairing request that may have reached the Mac (it replied, timed out, or failed on the way after it was sent) keeps its ticket as spent for that attempt; one the gateway answered at once that it couldn't forward (`503`, the Mac not connected) leaves the link usable.
- **Pairing over the internet.** Once a `pair.offer` has gone out, the Mac may hold the ticket for that attempt.
  - **Given up.** A pairing given up then (the sheet closed, the app locked) leaves the attempt open until its deadline, and the next try with the same link sends the same attempt again, with the same `attempt` id and `ice`.
  - **One try per link** runs at a time: a new one ends the last and waits until it has kept its attempt or given the link up, then resumes, starts or refuses.
  - **New code.** Once that deadline has passed, or an attempt has failed, the app asks for a new pairing code.
  - **Interrupted.** A pairing given up after the Mac's answer was applied (the phone locked while the two sides were connecting) can't be resumed, since its connection is gone with the app's sockets. The app says "Not paired: pairing was interrupted; start pairing again on the Mac and scan the new code".
  - **Local path.** When the local path takes the ticket, a kept attempt closes.
  - **Start.** Pairing starts the internet path when the tag hasn't shown up within 2 s ([06-security](06-security.md#pairing)), and only when the link carries a grant (`g`) and the build has a gateway. The request is signed with the pairing relay key, derived from the ticket.
- **Grants.** The Mac's grant for the device comes with `paired` and every `welcome`, which renews it (it lasts 90 days). The app keeps it with the host, and uses it for every relay request to that Mac. A host stored without one gets no relay request until a channel's `welcome` gives one: until then the internet path and unpairing through the relay wait for the local network.
- Going to the background, for each Mac: `beginBackgroundTask` to send the outbox, then let the transport go and keep the channel ([ADR-0019](../adr/0019-letting-connections-go-in-the-background.md)). Image uploads aren't waited for: one cut off goes on from what the Mac has once a channel is up again ([Images](#images)). Nothing reaches the device until it connects again. The Macs the user opened or connected to stay kept: the app connects to them again when it comes back.
  - **Kept.** With one paired Mac, opening the app opens it, which keeps it as opening it from the list does.
- Coming back: resume the kept channel while the Mac still keeps it (10 minutes) and the app wasn't terminated; otherwise reconnect with `hello` and resume cursors. When the Mac no longer has the events since the cursor, the timeline says "Earlier history is no longer available." (or "The Mac's history was reset.").
- **Enrollment.** Every sealed message to a paired host names the device's enrollment (a `pair.offer`, sent before the enrollment exists, doesn't), kept with the host from `paired` and every `welcome`.

## Accessibility and localization

- Dynamic Type everywhere, up to the largest accessibility sizes. An approval card with almost no room left (the keyboard open at a large text size) becomes a button that opens the whole request, with its actions, in a sheet.
- VoiceOver labels for tool rows and approval cards that read the full command. A diff reads its added and removed lines as such. Nothing behind the app lock can be reached.
- An approval whose diff is incomplete (`diff_partial`) says so and shows its full input from the start. It can still be allowed, since all of the input is on the screen.
- UI strings in English (the source) and Japanese, in a string catalog (`Localizable.xcstrings`) for each target and for `DenreiKit`, and the app's Info.plist texts in `InfoPlist.xcstrings`. [ios/GLOSSARY.md](../../ios/GLOSSARY.md) holds the Japanese terms.
  - **Checks.** `LocalizationTests` in DenreiKit checks every catalog:
    - each must exist;
    - each string must have a finished Japanese translation, well-formed plural and device variants, and the same format specifiers in both languages;
    - one English text must have one Japanese text across all catalogs.
  - **Updating.** `ios/scripts/sync-strings.sh <derived data>` updates the `Localizable` catalogs from a Debug build (`--check` only reports whether they are up to date).
  - **The Mac app.** denrei for Mac has its catalogs, and shares the glossary, the test and the script (`--mac`; [mac/README.md](../../mac/README.md#text)).
- The session and directory lists show an elapsed time in one unit, rounded down ("15 min", "3 hr"), and "now" under a minute; VoiceOver reads it as "15 minutes ago".
- What agents write, commands, paths and code are never translated. An error has an English `description` for the log and a localized text for the screen. Text the Mac writes for the user (results, reasons, notices, a diff it can't show, how a pairing ended) is shown by its code, with its values, in the app's language ([05-protocol](05-protocol.md#text-codes)); a code the app doesn't know is shown in the Mac's English, as it came. Only an abort's reason (cleartext, so only the few the Mac gives are shown at all) and the errors of `denrei` commands and the daemon's start on the Mac, which have no code, are matched word for word.
