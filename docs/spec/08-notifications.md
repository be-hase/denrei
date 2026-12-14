# 08. Notifications and Live Activities

Related ADRs: [0005](../adr/0005-p256-identities-and-e2e.md), [0008](../adr/0008-minimal-live-activity-content.md)

## Path

```
daemon PushSender ──(host WebSocket)──▶ relay HostRoom ──(HTTP/2, token auth)──▶ APNs ──▶ device
      sealed payload                      adds the APNs token and headers           NSE decrypts
```

- The relay signs its APNs requests with the owner's APNs key (ES256 JWT, cached for 50 minutes). It picks the sandbox or production endpoint from what the device registered.
- The daemon never sees APNs tokens. The relay never sees content (except in Live Activity updates, see below).

## Push kinds

| Kind | When | APNs type, priority | Collapse id |
| --- | --- | --- | --- |
| Approval | `approval.requested` on a session that is rc on | `alert`, 10, `time-sensitive` | `appr:<session>` |
| Question | The final reply ends with a question, or Claude's `Notification` reports that it is waiting for input | `alert`, 10 | `turn:<session>` |
| Turn finished | `Stop` in a turn started from a device, or (if enabled) any turn | `alert`, 5 | `turn:<session>` |
| Connected / disconnected | rc on / rc off / closed | `alert`, 5 (off by default) | `conn:<session>` |
| Problem | Unknown delivery, failed launch, unsafe mode turned rc off | `alert`, 10 | `warn:<session>` |
| Refresh | Silent nudge to update widgets | `background`, 5 | — |
| Live Activity | State changes of a tracked session | `liveactivity`, 5 (10 for "needs you") | — |

Pushes are not sent to a device that has an active channel with the app in the foreground. The app shows the event itself. Approvals that are decided before the push is delivered are withdrawn with a superseding push to the same collapse id ("Decided on another device").

## Alert payloads

```json
{
  "aps": {"alert": {"title": "rca", "body": "New activity"}, "mutable-content": 1,
          "category": "RCA_APPROVAL", "thread-id": "<host>:<session>", "interruption-level": "time-sensitive"},
  "rca": {"h": "<host_id>", "v": 1, "sealed": "<base64 HPKE>"}
}
```

- The Notification Service Extension opens `sealed` with the device box key ([06-security](06-security.md#sealed-messages)) and replaces the title and body. For example: "Claude · my-repo needs approval" / "Bash: rm -rf dist && npm run build". It also stores the event in the app's cache, so the app opens with it already shown.
- If decryption fails, the generic text stays, and the debug log records why.
- The whole APNs payload must fit 4 KB. The sealed content is shortened to fit (commands are cut, and the full input is fetched when the app opens).

## Actions

| Category | Actions |
| --- | --- |
| `RCA_APPROVAL` | **Allow**, **Deny**, plus **Allow for session** for Claude. All require the device to be unlocked (`.authenticationRequired`). Optionally they open the app with Face ID instead (setting) |
| `RCA_TURN` / `RCA_QUESTION` | **Reply** (text input action) and **Stop** (if still running) |
| `RCA_PROBLEM` | **Open** |

- An action sends a sealed one-shot command through `POST …/deliver` ([05-protocol](05-protocol.md#sealed-one-shot-messages)) from the background, within the time iOS allows. If the host is offline or the request fails, the command goes into the device outbox and the user gets a local notification: "Not sent — open rca to retry".
- The Content Extension, the long-press view of an approval, shows the full command or the diff (fetched from the app's cache or over a short channel), with the same buttons.

## Live Activities

The purpose is a glanceable status of the sessions you care about, on the lock screen and in the Dynamic Island.

- **Start**: automatically when the user sends an instruction or launches a session from the device, or by hand from a session ("Track on lock screen"). When the app isn't running, the daemon can start one with push-to-start for a session that newly needs attention, if the user enabled it.
- **Content** (plaintext, because Live Activity updates can't be decrypted by an extension) ([ADR-0008](../adr/0008-minimal-live-activity-content.md)):

  | Detail level | Shown |
  | --- | --- |
  | Minimal (default) | The agent icon, the session **label** (user-chosen; default "Session 1", "Session 2" …), the state (running, needs you, idle, stopped), time in state |
  | Standard | Minimal, plus the directory name and the name of the tool currently running (e.g. "Bash") |

  Command text, file paths and replies are never put in a Live Activity.
- **Buttons** (App Intents run by the widget extension): **Stop** while running, and **Open** to go to the session.
- **Updates** come from the daemon through the relay with the Live Activity's push token. Updates are coalesced: at most one per 15 s while running, and state changes right away. "Needs you" uses priority 10, and everything else priority 5, to stay within iOS's update budget.
- **End**: when the session goes idle with nothing pending for 30 minutes, closes, or goes rc off, or by hand. iOS ends activities after 8 hours anyway.

## Quiet hours and preferences

- Per device and per kind: on or off. Quiet hours turn approvals and questions into passive notifications (no sound) instead of dropping them.
- Preferences are stored on the daemon (`push.prefs`), so they apply even when the app hasn't run for a while.

## Rate limits

- At most 1 alert per session per 10 s (coalesced into the latest), and 60 per hour per device.
- The relay also limits push requests per host (default 120/min) and returns `429` beyond that. The daemon then backs off and keeps only the latest push per collapse id.
