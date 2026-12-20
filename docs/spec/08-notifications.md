# 08. Notifications and Live Activities

Related ADRs: [0005](../adr/0005-p256-identities-and-e2e.md), [0008](../adr/0008-minimal-live-activity-content.md), [0011](../adr/0011-official-builds-and-push-gateway.md)

## Path

```
daemon PushSender ──(HTTPS, signed request)──▶ push gateway ──(HTTP/2, token auth)──▶ APNs ──▶ device
      sealed payload, device's push address      checks signatures, builds the request        NSE decrypts
```

- The daemon sends each push with the device's push address and a request signed by the host key ([04-transport](04-transport.md#push-gateway)).
- The gateway signs its APNs requests with the APNs key (ES256 JWT, cached for 50 minutes), and uses the endpoint of its deployment's APNs environment ([04-transport](04-transport.md#push-gateway)). It never sees plaintext content, except in Live Activity updates (below).
- A Mac configured for the local network only (`transport.internet = false`, [09-setup-and-operations](09-setup-and-operations.md#connecting)) sends no pushes at all: no alerts, no Live Activity updates. Its devices learn of its events only on an open channel.

## Push kinds

| Kind | When | APNs type | Priority | Interruption level | Collapse id |
| --- | --- | --- | --- | --- | --- |
| Approval | `approval.requested` on a session that is rc on | `alert` | 10 | `time-sensitive` | `appr:<s>` |
| Withdrawal | The approval was resolved (**Withdrawal** below) | `alert` | 5 | `passive` | `appr:<s>` |
| Question | The final reply ends with a question, or Claude's `Notification` reports that it is waiting for input | `alert` | 10 | `active` | `turn:<s>` |
| Turn finished | `Stop` in a turn started from a device, or (if enabled) any turn | `alert` | 5 | `active` | `turn:<s>` |
| Connected / disconnected | rc on / rc off / closed (off by default) | `alert` | 5 | `active` | `conn:<s>` |
| Problem | Unknown delivery, unsafe mode turned rc off | `alert` | 10 | `active` | `warn:<s>` |
| Live Activity | State changes of a tracked session ([below](#live-activities)) | `liveactivity` | 5 (10 for "needs you" and for push-to-start) | — | — |

`<s>` is the first 16 bytes of SHA-256 over the host id (its lowercase base32 text, [06-security](06-security.md)) followed by the session id (UTF-8), in base32 (RFC 4648 alphabet, lowercase, no padding: 26 characters), so collapse ids stay short and don't reveal the session. It is also the alert's `thread-id`. During quiet hours, alerts use the interruption level `passive`; their priority stays.

The gateway also takes `background` pushes (`content-available` only, priority 5) for the iOS app ([04-transport](04-transport.md#requests)), but the daemon sends none: the app updates its widget itself ([07-ios-app](07-ios-app.md#live-activities-and-widgets)).

What produces each kind, from the session's events. Approvals, questions and finished turns alert only while the session is rc on; withdrawals, connection changes and problems alert whatever its state.

- **Approval**: each `approval.requested`.
- **Question**: a final `message.assistant` whose text, trimmed, ends with `?` or `？`; or a `notice` `agent.idle_prompt` (Claude Code waits for input), unless the turn already made a question alert. After a turn-finished alert it goes only to devices whose preferences didn't want that alert. Neither alerts while the daemon doesn't know the session's turn generation (it missed the turn's events).
- **Turn finished**: `turn.updated` to `idle` ending a turn that had a final reply that wasn't a question, if the turn was started from a device (`origin: device`), or any such turn when the preference is `all`. A turn alerts at most once, and not after it made a question alert. The one-line turn that answers `on` has no mirrored reply, so it never alerts.
- **Connected / disconnected**: `session.connected`, `session.disconnected`.
- **Problem**: `prompt.state` `unknown` (also those reported after a daemon restart), and the `notice` `session.unsafe_mode`.

Alerts go to every paired device that:

- has an `ios` push address,
- has the kind on ([preferences](#quiet-hours-and-preferences)), and
- has no channel open in the foreground: with one, the app shows the event itself.

**Foreground.** A channel counts as in the foreground while it has a transport (one kept for [resumption](06-security.md#channel-resumption) without one doesn't count). It counts from when its `caught_up` has been written to the connection (before that the app may not have the event yet). It stops counting when the app sends `app.state` with `foreground: false` (when it moves to the background, and keeps the channel only to finish its work or stays connected there, [07-ios-app](07-ios-app.md#lifecycle)) or the channel closes ([05-protocol](05-protocol.md#commands-device--daemon)).

**Shown in the app.** Whether a device was shown an event there is judged as the alert leaves:

- It was if it had a channel in the foreground for 3 s or more after the event (or after it came to the foreground, if that was later), as the daemon learns of it.
- A shorter time doesn't count: leaving the foreground reaches the daemon a moment late, and the app ignores events while it closes.
- While a device has been in the foreground for less than that, its alert waits until it is known. This is checked again right before each alert leaves.

**Withdrawal.** When an approval that was alerted is resolved (decided on a device, answered at the PC, expired or handed back), the daemon replaces that notification with an `approval.resolved` alert.

- **Push.** It goes to the same collapse id, with priority 5 and `passive`, so it makes no sound.
- **Recipients.** It goes to each device that was sent the approval's alert, whatever its preferences. It goes also while the device has a channel in the foreground, since it corrects a notification already shown.
- **Text.** Its title is the agent and the directory. Its text says what happened: "Allowed from iPhone" or "Denied from iPhone" (the deciding device's name), "Answered at the Mac", "Answer it at the Mac" (handed back) or "No longer waiting". This also confirms a decision sent from a notification.
- **Resolved early.** An approval resolved before its alert left is not alerted at all.
- **Retries and restarts.** A withdrawal that can't reach the gateway is tried again. Which approval each device was sent is kept across daemon restarts, so its withdrawal still follows. A closed session owing a device such a withdrawal, or possibly a correction of one (below), for an alert sent within the last 7 days to a device not revoked, isn't purged until then.
- **Unknown delivery.** An approval alert whose delivery is unknown (the gateway failed or didn't answer) counts as sent, so its withdrawal follows too. If it had replaced the withdrawal of an earlier approval, that withdrawal is still sent, and the approval alert again after it, unless it has been resolved by then.
- **Correction.** A decision from a device that never reaches the agent (its hook went away as the decision came, because the request was answered at the PC or the agent stopped waiting) is corrected. A second `approval.resolved` for the same request, `expired`, replaces the first withdrawal with "No longer waiting". The daemon keeps which decisions are on their way to their hooks, so a decision recorded just before the daemon stopped, which the hook never took, is reported the same way after the restart.

## Alert content

The sealed message (`s` in the payload below) is sealed by the host to the device ([06-security](06-security.md#sealed-messages)). Its plaintext is a JSON object:

```json
{"t": "alert", "id": "<16 bytes, base64url>", "kind": "approval", "s": "claude:6f1e…", "agent": "claude",
 "label": "Session 1", "dir": "my-repo", "level": "time-sensitive",
 "title": "Claude · my-repo needs approval", "body": "Bash: rm -rf dist && npm run build",
 "event": {"s": "claude:6f1e…", "seq": 812, "at": 1765700000123, "kind": "approval.requested", "n": 4, "…": "…"},
 "n": 4, "seq": 812, "complete": true, "epoch": 3, "gen": 12, "running": true}
```

| Field | Meaning |
| --- | --- |
| `id` | 16 random bytes. Ids already seen (kept for a day) are ignored, so a replayed push shows nothing new |
| `kind` | `approval`, `approval.resolved`, `question`, `turn`, `connection` or `problem` |
| `s`, `agent`, `label`, `dir` | The session, its agent, its label and the last component of its directory (masked) |
| `level` | The interruption level the push was sent with. `passive` (quiet hours, withdrawals) means no sound; otherwise the extension sets the default sound |
| `title`, `body` | The text to show, already composed and masked. `body` is one line (runs of white space become one space), at most 200 characters |
| `event` | The event that caused the alert, exactly as the event log has it ([05-protocol](05-protocol.md#events-daemon--device)), so the app can show it before it connects. For `approval`, the `approval.requested` event; for `approval.resolved`, that event; for `question` and `turn`, the final `message.assistant` (or the `notice`); for `connection`, the `session.connected` or `session.disconnected`; for `problem`, the `prompt.state` or `notice`. Absent if it didn't fit |
| `n`, `seq` | `approval` and `approval.resolved` only: the request's number and the `seq` of the event, the same as `event.n` and `event.seq`. They stay when `event` is dropped, so the app can order and de-duplicate the session's approval alerts |
| `complete` | `approval` only: the `event` carries the whole request as `approval.requested` has it (its `input`, `diff`, `command` and `session_rules`, and `digest`), it isn't `diff_partial` (a diff too large to show, a file edit whose diff the daemon couldn't compute, or a diff masking changed) or `session_rules_partial` (masking changed `session_rules`), and the request is `displayable`. Only then may the extension offer **Allow** |
| `epoch`, `gen`, `running` | The session's rc epoch, its turn generation, and whether that turn is still running, when the alert was made. A **Reply** sends `prompt.send` with `epoch` and `after_seq` = `event.seq`; a **Stop** (offered only while `running`) sends `turn.stop` with `gen` ([05-protocol](05-protocol.md#sealed-one-shot-messages)) |

Fields an app doesn't know are ignored. An alert that doesn't fit the push ([below](#alert-payloads)) is shortened in this order:

1. The `diff` of an approval is dropped, and `complete` becomes false.
2. The approval's `input` is replaced by `{}`, and `command` and `session_rules` are dropped.
3. The message text in `event` (its `markdown`, `text` and `summary`) is cut to 300 characters.
4. `event` is dropped (`n` and `seq` stay).

An alert that still doesn't fit isn't sent. A shortened approval therefore never offers **Allow**, and a question or finished turn without `event` offers no **Reply**.

## Alert payloads

```json
{
  "aps": {"alert": {"title": "denrei", "loc-key": "New activity"}, "mutable-content": 1,
          "thread-id": "<s>", "interruption-level": "time-sensitive"},
  "denrei": {"v": 1, "f": "<host_id>", "s": "<base64url sealed message>"}
}
```

- The gateway builds this payload with a fixed generic text ([04-transport](04-transport.md#requests)). The Notification Service Extension opens `s` with the device box key ([06-security](06-security.md#sealed-messages)) and replaces the title and body. For example: "Claude · my-repo needs approval" / "Bash: rm -rf dist && npm run build". It also stores the verified record ([Actions](#actions)), so that the app, opened from the notification, shows what it showed before the Mac lists the session.
- The payload carries no category, so iOS shows no action buttons on it as delivered. The extension sets the category only after it has opened and verified the sealed content ([Actions](#actions)).
- If decryption or verification fails, or the extension runs out of time, the generic text stays with no actions, and the debug log records why. The alert still shows, with the thread and interruption level of the push request: a sender with a valid address can make generic alerts appear, but not their text or actions.
- The whole APNs payload must fit 4 KB. The sealed content is shortened to fit; a shortened approval isn't `complete`, so it never offers **Allow** ([Actions](#actions)).

## Actions

| Category | Actions |
| --- | --- |
| `DENREI_APPROVAL` | **Allow**, **Deny**, plus **Allow for This Session** for Claude when the request has `session_rules`, shown next to it. The category registers none: the Content Extension sets them. Optionally approvals need Face ID in the app instead (setting) |
| `DENREI_APPROVAL_OPEN` | For approvals that aren't `complete`: **Deny** and **Open** next to a verified record, **Open** alone without one |
| `DENREI_TURN` / `DENREI_QUESTION` | **Reply** (text input action) |
| `DENREI_TURN_RUNNING` / `DENREI_QUESTION_RUNNING` | Set while the turn still runs (`running`): **Reply** and **Stop** |
| `DENREI_PROBLEM` | **Open** |

Rules for every category:

- Every action that acts (**Allow**, **Allow for This Session**, **Deny**, **Reply**, **Stop**) requires the device to be unlocked (`.authenticationRequired`).
- **Deny** and **Stop** are destructive. **Open** opens the app (`.foreground`).
- The categories are defined in `ios/DenreiKit/Sources/DenreiKit/NotificationActions.swift`, and registered with `hiddenPreviewsShowTitle`.
- Withdrawals and connection alerts get no category. A question or finished turn gets one only when the alert has `epoch` and `event`, and a running one also needs `gen`.

#### Notification Service Extension

The extension decides an approval's category and keeps what it verified.

- **Category.** It sets `DENREI_APPROVAL` only when all of these hold; otherwise it sets `DENREI_APPROVAL_OPEN`:
  - the sealed approval verified;
  - it is `complete` (all of the request is in the push, and neither its diff nor its session rules are partial);
  - it is displayable;
  - approvals don't need Face ID.
- **Record.** It stores the verified approval (host, session, number, input, digest, `wait_until`) in the App Group as an immutable record, keyed by the SHA-256 of the exact sealed payload. Notification identifiers can't be used as keys: notifications with the same collapse id replace each other under one identifier.
- **Approval alerted again.** An approval alerted again (after a delivery whose outcome was unknown: the same request under another alert id) replaces the first quietly, `passive` and without sound, and once this device has answered that request, its notification offers only Open.
- **Order.** APNs keeps no order. An approval alert or withdrawal about an earlier request, or an earlier event of the same request, than the session's latest one shown (by `n`, then `seq`) shows that latest one again, quietly, with its actions if it had any. So a late alert can't replace a withdrawal, its correction or a newer approval.
- **Replays and old alerts.** For the same reason, one of these alerts seen before (a replay), or an approval alert whose event is older than 12 hours, shows the session's latest one again rather than its own text or the generic text. It shows nothing to act on when the replayed payload first showed another request: its record then allows nothing, so an action already taken on it can't answer the latest. A withdrawal, which may be sent long after its event, is judged by its order alone.
- **Numbers.** A request is `complete` only if every number in the alert reads back as it was written (an integer within 64 bits, or a number a double holds to all the digits sent): one that doesn't would be shown other than it was sent.
- **Withdrawals.** A withdrawal notes on the device that the request is resolved, as the app does when its channel reports `approval.resolved`.

#### Content Extension

- Actions show only in the expanded view, which the Content Extension draws. It hashes the sealed payload of the notification it is showing, renders the full input from the record with that key, and only then sets the actions it offers (`extensionContext.notificationActions`): **Allow** appears only next to the complete input. If it finds no verified record, it offers **Open** only.
- The Content Extension, the long-press view of an approval, shows the full command or the diff from the verified record. It must link `UserNotificationsUI`, without which it stops as it starts and the view stays blank; `ios/scripts/archive.sh` checks this.

#### Running an action

When an action runs, the handler:

1. hashes the sealed payload of the notification the action was taken on (from the response, not from the identifier), and finds the record with that key;
2. checks that it is still open (not past `wait_until`, not answered from this device, not noted as resolved);
3. checks that approvals don't need Face ID (when the user turned that on after the notification showed its actions, nothing is sent, and a local notification opens the request in the app);
4. signs a decision for exactly that host, session, number and digest.

What an action can't do:

- A newer approval that replaced the notification meanwhile has a different payload, so it can't be approved by a tap on the earlier one.
- A category sent by anyone in the APNs payload grants nothing: without a verified record there is nothing to sign.
- **Other text.** A verified payload under other text grants nothing either: the handler and the Content Extension act only on a notification that shows the record's title and body with no subtitle, as the extension set them.

The daemon refuses the decision if the approval has changed ([05-protocol](05-protocol.md#sealed-one-shot-messages)).

#### Sending the command

An action sends a sealed one-shot command as an urgent `sealed` push to the Mac app ([05-protocol](05-protocol.md#sealed-one-shot-messages)) from the background, within the time iOS allows.

- **Expiry.** The push expires after 8 minutes, so a Mac that is asleep longer never gets it. A command more than 10 minutes old is refused by the daemon anyway, and the app then shows it as not sent.
- **Confirmation.** The daemon confirms a decision by replacing the approval notification (same collapse id) with the result, for example "Allowed from iPhone".
- **Outbox.** The command goes into the device outbox before it is sealed and posted; if it can't, nothing is sent.
- **Failures.** If the request to the gateway fails, the command stays in the outbox and the user gets a local notification: "Not sent — open denrei to retry". Other local notifications say why nothing was sent: approvals need Face ID, the outbox can't take the command, a reply too long to send from a notification, or a request no longer open or gone back to the Mac.
- **Outbox rules.**
  - A command that was sent stays in the outbox as unconfirmed until the app sees its result.
  - A command too long for a channel's message is never put in the outbox, and one a channel won't take is taken out and reported, so it can't hold up those after it.
  - A full outbox refuses a new command, and an outbox file that can't be read is kept aside, never written over; nothing waiting is dropped to make room.
  - When the app leaves the foreground, each channel it closes sends what waits in the outbox, and reads its results, before it closes; one that stays connected sends it and stays open ([07-ios-app](07-ios-app.md#lifecycle)).

#### Opening from a notification

- Tapping a notification opens the session of its verified record, showing what the record holds until the Mac lists the session.
- A local notification the app posted itself (one whose identifier starts with `denrei.live.` or `denrei.outbox.`, not delivered by a push) opens the session it names, if it names one.
- For a remote one, what its `userInfo` names is never taken: it opens the session of its verified record, and only while it shows that record's title and body with no subtitle.

#### Language

The alert's text is in the Mac's English. The Notification Service Extension shows it in the device's language:

- **The title**, and the body of a resolved approval or a connection, when it is exactly a phrase it knows ("needs approval" and the like, around names and commands), from the alert's verified fields.
- **A body that is the Mac's own text** (why rc went off, why an instruction may not have arrived, a notice): by the code of the alert's event ([05-protocol](05-protocol.md#text-codes)), when the body is that event's English.
- Anything else, the agent's words included, as it came.

The gateway's fixed texts ("New activity", "Your Mac answered") come with a `loc-key` ([04-transport](04-transport.md#requests)): iOS shows them in the app's language even when the extension can't run at all. The extension reads the key, not the shown body, to recognize them, and words "Your Mac answered" as "Open denrei to connect" when the app went to the background. The push-to-start alert's body is also a `loc-key` ("%@ needs you" with the session's label, or "A session needs you"), which iOS looks up in the app's catalog; its title is the agent's name.

## Live Activities

A Live Activity shows the state of a session on the lock screen and in the Dynamic Island. There is one activity per session and device: each device tracks its sessions on its own.

### Lifecycle

- **Start by the app**: when the user sends an instruction or launches a session from the device, or by hand from a session (**Track on Lock Screen**), for a session that is rc on. The app starts the activity itself (with its own first content, from what its channel shows) and asks for an update token. It then sends the token's address to the host (`liveactivity.token`, below). Until the host has it, the activity shows what the app gave it.
- **Start by the daemon (push-to-start)**: when a session that the device doesn't track becomes **needs you** (below). That is when an `approval.requested` of a session that is rc on arrives (or, after the daemon fell behind the events, for the approval still open). It starts one only if:
  - the device turned it on (`live_activity_start`);
  - its live activity level isn't `off`;
  - it has an `ios-start` address for this host;
  - no channel of it is in the foreground (the app there shows the approval in the session itself);
  - the device's local time isn't in its quiet hours.

  **Limits.** At most one per session and device an hour, at most 4 per device an hour, and only while the device has room for another activity (16, those started and waiting for their tokens counted).

  **Tracking.** A device tracks a session while it has an activity for it that hasn't ended, one waiting for a new token after a `410` included. Until a started activity's token arrives, the device counts as tracking the session too, so it isn't started twice.

  **Retries.** A start is tried again for that device, up to 3 times in all, while the approval is still open, when any of these happens:
  - the gateway holds it back (`429`, after its `Retry-After`);
  - the gateway can't be reached for it (after 10 s);
  - something changed for it as it was leaving (after 1 s).

  Each time, and as the push leaves (the device's detail level included), the daemon checks the conditions, limits and tracking above again. A start whose outcome is unknown (a `5xx`) isn't tried again, and counts against the limits.
- **States**, from the session as the daemon sees it, while it is rc on:

  | State | When | Since |
  | --- | --- | --- |
  | `running` | A turn is running (or stopping) and no approval waits on devices | The turn started, or the last approval was resolved |
  | `needs_you` | An approval request waits on devices (`approval.requested`, until `approval.resolved`) | The request |
  | `idle` | No turn is running | The turn ended (or rc on, for a session that hadn't run one) |
  | `ended` | Only in the `end` event (below) | When it ended |

- **End**: the daemon sends `end`:
  - when the session goes rc off or closes;
  - when it has been `idle` for 30 minutes with no approval waiting and nothing queued for it;
  - when the device's `live_activity` preference becomes `off`;
  - when the device is revoked (below).

  The user can end an activity by hand in the app or on the lock screen. The app then sends `liveactivity.end`, and the daemon sends it nothing more and keeps an end marker for it, so a late token can't bring it back ([05-protocol](05-protocol.md#live-activities)). iOS ends every activity after 8 hours: the daemon forgets one 8 hours after it learned of it, without a push.
- An activity's session never changes. A second activity of a device for a session replaces the first: the daemon ends the first. A device has at most 16 activities on a host.

### Content

Plaintext, because Live Activity updates can't be decrypted by an extension ([ADR-0008](../adr/0008-minimal-live-activity-content.md)), and set per device by its `live_activity` preference:

| Detail level | Shown |
| --- | --- |
| `minimal` (default) | The agent, the session's **label** (user-chosen; without one, the app shows its own neutral name, such as "Session 1"), the state and the time in it, and while a turn runs, how long it has run |
| `standard` | Minimal, plus the directory name and the name of the tool currently running (e.g. "Bash") |
| `off` | No Live Activities: the app starts none, and the daemon sends none (and ends the device's activities) |

Command text, file paths, prompts and replies are never put in a Live Activity. The content state (`ContentState` of the activity type `DenreiActivityAttributes`) is a JSON object with plain integers for times (Unix seconds, so that ActivityKit's default decoding reads them; not `Date`):

```json
{"v": 1, "agent": "claude", "label": "Session 1", "state": "running", "since": 1765700040,
 "started": 1765700000, "gen": 12, "dir": "my-repo", "tool": "Bash"}
```

| Field | Meaning |
| --- | --- |
| `v` | 1 |
| `agent` | `claude` or `codex` |
| `label` | The session's label, masked, at most 40 characters; absent when the session has none |
| `state` | `running`, `needs_you`, `idle` or `ended` |
| `since` | When the session entered `state` (for `ended`, when it ended) |
| `started`, `gen` | While a turn runs (`running`, `needs_you`): when it started, and its generation (`turn.updated`'s `gen`). **Stop** sends `gen` |
| `dir` | `standard` only, not in an `end`: the last component of the session's directory, masked, at most 40 characters |
| `tool` | `standard` only, while `running`: the name of the tool running (of those running, the one started last), masked, at most 40 characters |

Labels, directory names and tool names are masked like everything else that leaves the daemon ([06-security](06-security.md#masking)). A directory is masked as a whole path first, so that a rule matching the path covers its last component too, and that component is then masked again on its own. An app that doesn't know a field ignores it.

### Attributes

The attributes (`DenreiActivityAttributes`, fixed for the activity's life) are `{"host": "<host_id>", "ref": "<base64url>"}`.

- **Started by the app.** An activity the app starts has its own record of host and session, and an empty `ref`.
- **Started by the daemon.** One the daemon starts has the host's id and a sealed **reference** in `ref`: a sealed message from the host to the device ([06-security](06-security.md#sealed-messages)) whose plaintext is `{"t": "liveactivity.start", "id": "<16 bytes, base64url>", "s": "<session>", "at": <Unix seconds>}`.
- **On the device.** The app opens the reference when iOS hands it the activity's update token, takes host and session from it, and accepts it only within an hour of `at` (and not when `at` is more than 5 minutes ahead of its clock). Otherwise (or if it doesn't open) it ends the activity.
- **On the daemon.** The daemon keeps the reference for an hour too, and accepts the activity's `liveactivity.token` only with its `id` as `ref`, from that device and for that session.

### Buttons

An activity offers **Stop** while `running` or `needs_you`, and a tap on the activity opens the session. There is no approve or deny on a Live Activity.

- **Stop** is an App Intent (`StopTurnIntent`, a `LiveActivityIntent` in `ios/Shared/LiveActivityShared.swift`) that runs in the app's process without opening it, and on a locked phone only after iOS has had the user unlock it (`.requiresAuthentication`).
- **The tap** is a link into the app (`denrei://activity?id=<activity id>`).
- **Target.** A button acts on the host and session that the app recorded when it started or verified the activity (from its own record, or the opened reference), never on what a Live Activity push says.
- **Sending a stop.** Stop sends `turn.stop` with the content state's `gen`, over the channel when it is up (and sealed as well when the channel doesn't take it in time), and otherwise as an urgent sealed one-shot message ([05-protocol](05-protocol.md#sealed-one-shot-messages); [07-ios-app](07-ios-app.md#live-activities-and-widgets)). The `gen` comes from a push the app can't verify, but a wrong one only makes the daemon refuse the stop (it stops only the turn it names, and only in that session).

### Tokens

Each activity has its own update token, and the app has one push-to-start token. The app binds each at the gateway as a child of its `ios` binding ([04-transport](04-transport.md#bindings)) and gives the host a push address for it:

- the push-to-start address (slot `ios-start`) at pairing and in `push.addresses` when it changes, as the app's own;
- an activity's address with `liveactivity.token` ([05-protocol](05-protocol.md#commands-device--daemon)) when the activity starts and whenever iOS issues it a new token:
  - **Slot.** Its slot is `liveactivity:<activity id>`, with its own `gen`: the daemon keeps the highest and ignores older ones.
  - **Delivery.** The app sends it over a channel when it has one, and otherwise as a sealed one-shot message; the daemon acknowledges a sealed one with `address.ack` for that slot as a quiet push. The app retries until it has the acknowledgement of the activity and generation.
  - **`ref`.** For an activity the daemon started, the message carries `ref` (the reference's `id`) until the host has acknowledged one of its tokens. Later token messages leave it out, and the daemon checks `ref` only when it is there.

When the daemon accepts a new token, it sends the activity's current content right away.

### Pushes

The daemon sends `liveactivity` pushes through the gateway ([04-transport](04-transport.md#requests)):

| | `start` | `update` | `end` |
| --- | --- | --- | --- |
| To | The device's `ios-start` address | The activity's address | The activity's address |
| `content-state` | As above | As above | As above, `state` `ended`, without `started`, `gen`, `dir` and `tool` |
| Priority | 10 | 10 for a change into `needs_you` (at most 6 an hour per activity; then 5); otherwise 5 | 5 |
| `stale-date` | 1 hour after the push | 1 hour after the push | — |
| `relevance-score` | 100 | `needs_you` 100, `running` 75, `idle` 25 | — |
| `dismissal-date` | — | — | The push's own time: the activity leaves the lock screen at once |
| Also | `attributes-type` `DenreiActivityAttributes`, `attributes`, `input-push-token`, and an `alert`: title the agent ("Claude", "Codex"), body `{"loc-key": "%@ needs you", "loc-args": ["<label>"]}` (or `{"loc-key": "A session needs you"}` without a label), which iOS words from the app's catalog ([Language](#language)) | | |

- **Order.** `timestamp` is the time the content was made (Unix seconds); ActivityKit ignores an update older than the one it shows, so pushes that arrive out of order can't roll it back.
  - An activity has one push on its way at a time, whichever of its addresses it goes to.
  - Each of its pushes has a later `timestamp` than the one before (a second or so ahead of the clock, if need be; at most 10 s; after a restart, later than the last push whose result it kept).
  - A push's checks (below) are made just before it leaves, but something can change while it is on its way (an `end` from the device, a revocation, a lower detail level). What follows that change leaves after it, and with a later `timestamp`, so it is what the activity shows. A lower detail level is sent at once, without coalescing.
- **Pairing again** ends nothing on the device but drops the addresses of its activities: they get nothing more until the app sends a token of a higher `gen`. The daemon keeps the rest (end markers, generations and `410` marks) until it would forget them anyway.
- **Coalescing.** A change of `state` is sent right away. Other changes (the tool, the label, the directory) are sent at most once per 15 s per activity, the latest content then. While nothing changes, a `running` or `needs_you` activity gets the same content again 40 minutes after its last push, so it doesn't go stale while the turn is still going. The time in a state is drawn by the widget from `since`; it never needs a push.
- **Retries.** A push the gateway couldn't be reached for (or that APNs answered as busy) is tried again after 5, 10, 20, 40 and 60 s while it is still the activity's latest content (an `end` stays an `end`); newer content goes at once.
  - An `end` is tried again every 60 s after that, and also after a `5xx` from the gateway, until the gateway takes it (`2xx`) or the activity is past its address or its 8 hours.
  - A push APNs refused otherwise isn't tried again until the content changes.
- **Checks before a push leaves.** Each push leaves only if the activity still has that address, neither expired nor past 8 hours, and, for an `update`, isn't replaced and the device's detail level is still the one it was made for. An `end` leaves only while it is still due (one for 30 minutes `idle` only while no turn has run since it was made).
- **End markers.** Once the gateway took an `end` (`2xx`), through whichever address the activity has, the daemon keeps an end marker for it ([05-protocol](05-protocol.md#live-activities)). One that didn't go keeps the activity, and its next address gets the `end`.
- **APNs's answers.** APNs's own answers, which the gateway passes on, count as not delivered: tried again when they may pass (APNs busy, the gateway's provider token, or no reason given), otherwise given up.
- **`429`.** A `429` holds pushes to that address (or the `ios-start` address) until `Retry-After`, keeping the activity's latest content; a newer address isn't held.
- **`410`.** A `410` for an activity's address drops that address: the activity gets nothing more until the device sends a token of a higher `gen`. One for the `ios-start` address stops remote starts until the device sends a newer one.
- **Expiry.** Each push expires after 8 minutes, and none goes to an address past its expiry or to an activity past iOS's 8 hours.
- **Restarts and new addresses.** After a restart, the daemon compares each activity's content with the last it pushed and sends what changed. A new address of an activity gets the content at once; the hourly budget of priority-10 updates carries over to it.
- Priority 10 is used only so that a start and "needs you" show at once (for updates, at most 6 an hour per activity); everything else uses 5, which iOS delivers within its budget ([Q12](../open-questions.md)).

### Withdrawal

When the device is revoked, the daemon sends `end` to each of its activities once, with the addresses it held (after a push on its way to the activity, if any), and drops those addresses; nothing is retried. An `end` the gateway took leaves an end marker. An `end` that can't be sent otherwise leaves the activity to go stale after its `stale-date` and end after 8 hours.

## Quiet hours and preferences

- Per device and per kind: on or off. Quiet hours turn alerts into passive notifications (no sound) instead of dropping them. They don't change Live Activity updates, which make no sound, but the daemon starts no Live Activity (push-to-start) during them.
- Preferences are stored on the daemon (`push.prefs`, [05-protocol](05-protocol.md#commands-device--daemon)), so they apply even when the app hasn't run for a while. The app sends them over a channel when the user changes them, and when its UTC offset has changed since it last sent them. A Mac the app isn't connected to gets them on its next channel. The daemon answers with the preferences it stored.

```json
{"approval": true, "question": true, "turn": "device", "connection": false, "problem": true,
 "quiet": {"start": 1320, "end": 420, "utc_offset": 32400}, "live_activity": "minimal",
 "live_activity_start": false}
```

| Field | Values (default) |
| --- | --- |
| `approval`, `question`, `connection`, `problem` | Booleans (`true`, `true`, `false`, `true`) |
| `turn` | `off`, `device` (turns started from a device) or `all` (`device`) |
| `quiet` | Absent or `null` for none. Otherwise `start`, `end` and `utc_offset` are all required. `start` and `end` are minutes after local midnight (0 to 1439); the window runs from `start` up to `end` and wraps past midnight when `start > end`; equal values mean none. `utc_offset` is the device's offset from UTC in seconds (−50400 to 50400), which the daemon uses to find the device's local time |
| `live_activity` | `off`, `minimal` or `standard` (`minimal`): the detail of the device's Live Activities ([Live Activities](#live-activities)) |
| `live_activity_start` | Boolean (`false`): whether the daemon may start a Live Activity for a session that needs you (push-to-start) |

A field that is missing takes its default, a field the daemon doesn't know is ignored, and a field with a value outside these is refused (`bad_request`) without storing anything. A device that never sent preferences gets the defaults.

## Rate limits

- At most 1 alert per session and collapse id per 10 s, to each device: alerts that come sooner wait, and only the latest is sent at the end of the 10 s. A withdrawal replaces an approval alert that is still waiting (nothing is sent for either), except that the withdrawal of an earlier approval already shown, which the waiting one had replaced, is then sent.
- At most 60 alerts per hour per device (`push.alerts_per_hour` in the daemon's configuration, 1 to 3600). Beyond that, alerts are dropped (and logged) until the hour's count goes down. Withdrawals (`approval.resolved`) are sent even past the limit, since each follows an approval that was sent; one an approval dropped this way displaced is still sent.
- Alerts are sent without holding up the reading of events, one at a time per device, session and collapse id so they arrive in order. An alert the gateway couldn't be reached for (no connection made) is tried again after 5, 10, 20, 40 and 60 s while its content is still true. If the daemon falls behind the events, it reads the ones it missed from the event log.
- The gateway also limits pushes per recipient token (30 per minute) and returns `429` beyond that. The daemon then holds every push to the app on that device until `Retry-After`, keeping only the latest alert per collapse id; a Live Activity's address, and the push-to-start address, are held on their own ([Pushes](#pushes)).
- An alert that hasn't left when its content is no longer true is dropped: an approval that was resolved, a question or finished turn that a newer turn replaced or whose session has rc off, a connection change undone since. An alert's push expires at most 8 minutes after it is sent, and an approval's no later than its `wait_until`.

## Known limitations

Each of these needs hooks of one session to run at the same time or be handled out of order, which is rare:

- A Claude Code `Stop` still under way when `/denrei:on` connects the session can end the one-line turn after `on` early, so the reply to `/denrei:on` may alert as a finished turn.
- When parallel approvals wait behind the one open on devices, and one of them reaches its wait limit first, it goes back to the PC without counting for a stop: a stop from a device may then say the turn is stopping while that request can still be allowed at the PC.
- If the daemon restarts while an instruction is being handed to Codex, and Codex then ends the turn repeating its previous reply, that reply is shown, and may alert, as the answer to the instruction.
- A Claude Code prompt cancelled while the daemon reads the transcript for it, and handled after a newer prompt, can start a turn after the newer one: a reply queued for the newer turn may be discarded.
- An alert prepared just as quiet hours start or end can be dropped instead of being sent with the other sound setting.
