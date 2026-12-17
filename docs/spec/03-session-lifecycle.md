# 03. Session lifecycle

Related ADRs: [0001](../adr/0001-attach-via-hooks.md)

Formal model: [docs/model/lifecycle.qnt](../model/lifecycle.qnt) (how to run it: [docs/model/README.md](../model/README.md)). The state and action names below match the model.

A session is one agent conversation running on the host. It is either connected on the PC (rc on) or launched from a device. The agent runs in the terminal, a desktop app or a launched process. The daemon only answers its hooks.

## Ordering and freshness

- Device commands arrive in order on an authenticated channel. Retries after a reconnect are de-duplicated by `command_id`.
- "Sent before a stop" is decided by channel order: an instruction sent after a stop also arrives after it. Instructions waiting in the device outbox are sent in order. Sealed messages ([05-protocol](05-protocol.md#sealed-one-shot-messages)) can overtake each other and a channel's commands, so the daemon also keeps, for each session and sender, the `sent_at` of the latest stop it took from that sender (stored, so it holds across a restart). An instruction from the same sender with an earlier `sent_at` is refused with `stopped`: had it arrived first, the stop would have discarded it (or, for a stop while the turn was already stopping, left it queued; refusing it then errs toward the later stop). Both times are on the device's own clock, so no clock offset enters. The stop's time is compared only for as long as an instruction sent before it could still pass the freshness checks: the longer of `staleThreshold` and 11 minutes (a sealed message's 10, and its minute for clocks) after the daemon took the stop (each stop has its own window, counted from when its command was received), counted from the daemon's start for a stop taken before a restart. So a device clock that ran ahead and was set back refuses nothing for longer than that. The other reasons to refuse an instruction (unsynced, stale, the epoch, the event a reply answers) are checked first. Instructions from other devices are ordered by arrival: their clocks say nothing about this one's, and a skewed clock would otherwise refuse an instruction sent after the stop.
- Stale input is judged by the device's send time, corrected by the clock offset measured during the channel handshake ([05-protocol](05-protocol.md#hello)).
- Approvals are answered with `approval.decide {seq}`. Only the latest open request is accepted.

## States

### Session

| State | Model | Meaning |
| --- | --- | --- |
| (none) | `NoSession` | Nothing is connected for this agent session |
| Active, rc on | `Active`, `rc = true` | Mirrored to devices. Instructions, approvals and stops from devices are accepted |
| Active, rc off | `Active`, `rc = false` | Not connected. History is kept, and rc on resumes in the same place on devices |
| Closed | `Closed` | The agent ended the session (`SessionEnd`), or it was idle and off for too long |

Each rc on starts a new **epoch** (`rc_epoch`). Commands created on a device before the current epoch began are rejected.

A session is **unsynced** after a daemon restart: the daemon doesn't know the agent's state until the next hook. rc on doesn't leave a session unsynced: the `on` comes from the session's own hook, so the agent is known to be idle, and the session is synced in the same transaction (see rc on below). While unsynced, instructions, stops and approvals from devices are rejected with "checking session state, try again in a moment". rc off is accepted. A session that was stopping before the restart, or had `stop_requested`, is stopping after it, and keeps denying tools until a stop is confirmed.

### Turn (at most one per session)

| State | Model | Meaning |
| --- | --- | --- |
| Idle | `Idle` | Waiting for input. The `Stop` hook may be waiting for a device |
| Running | `Running` | The agent is working |
| AwaitingApproval | `AwaitingApproval` | The latest approval is pending |
| Stopping | `Stopping` | A stop was requested but not yet confirmed. All tool calls are denied |

Every new turn and every re-sync increments `turn_gen`, except a re-sync that Codex's `turn_id` shows is the same turn as before. A Codex hook naming a turn newer than the current one (after a restart too) ends the current turn first, and a stop asked for it, whether rc is on or off. Events from an older generation, such as a late approval from a stopped turn, are ignored.

### Instruction (device → agent)

| State | Meaning |
| --- | --- |
| queued | Accepted. Waiting for the `Stop` hook, in arrival order |
| delivered | Handed to the `Stop` hook and acknowledged by the hook process |
| discarded | Dropped after acceptance: a stop, rc off, end, a daemon restart, or the revocation of the device that sent it. The device is told why |
| rejected | Not accepted: rc off, unsynced, stale, queue full, not this epoch, or sent before a stop from the same device that arrived first (`stopped`). The device is told why |

### Approval

| State | Meaning |
| --- | --- |
| pending | Waiting. Only the latest approval of a session can be pending |
| allowed / denied | Decided, on a device or at the PC |
| expired | The turn ended, was interrupted or re-synced, the session closed, or the daemon restarted |

### Launch

| State | Meaning |
| --- | --- |
| starting | Asked for by a paired device and started; not bound yet. Counts toward `maxLaunched` |
| bound | Its marked first prompt arrived: the session exists, rc on. Counts toward `maxLaunched` while the session is active with rc on |
| failed | Not started, not bound within 2 minutes, refused at binding (unsafe mode), or `starting` across a daemon restart |
| cancelled / ended | Ended from a device before / after binding. A bound launch also ends when its session is purged |

`device_open` says whether devices can still answer. It becomes 0 on timeout, rc off, a lost hook connection or a restart, and never becomes 1 again. From then on, only the PC can answer.

## Transitions

| Transition | Model | From | Effect |
| --- | --- | --- | --- |
| rc on (first) | `rcOn` | PC | Create the session, start epoch 1, emit `session.connected`. A session made again after an earlier one with its id was purged starts its epoch, turn generation and approval numbers above the highest any purged session reached, so nothing a device kept from before (a notification) matches it. The `on` itself comes from this session's hook, so the agent is known to be idle: the session is synced in the same transaction |
| rc on (again) | `rcOn` | PC | Start a new epoch on the same session, re-sync as above. Approvals left from before are expired. An instruction whose delivery is unknown is reported as "may not have arrived" before the previous turn is cleaned up |
| rc off | `rcOff` | PC / device | Discard queued instructions (tell devices), close approvals on devices, emit `session.disconnected` |
| Instruction | `handle(Prompt)` | device | Accepted if rc is on, the session is synced, the command is fresh, belongs to the current epoch, wasn't sent before a stop the same device sent and the daemon took ([Ordering](#ordering-and-freshness)), and fits the queue (`queueLimit`, default 5). Otherwise rejected with a reason |
| Stop | `handle(Stop)` | device | If a turn is running or awaiting approval, it becomes Stopping. If the approval was already handed back to the terminal, it can't be revoked, so `stop_requested` is recorded and the stop happens after the PC decides. Queued instructions are discarded; a stop while the turn is already stopping (or its stop waits for the PC) changes nothing, so instructions queued after the first stop stay. Every stop that gets this far, the ones that change nothing included, records its `sent_at` for its sender ([Ordering](#ordering-and-freshness)); a stop naming a turn that has already ended (`gen`) records nothing, since it takes nothing back. At most 32 requests wait on devices per session; more are left to the PC (and a stop waits for its answer there) |
| Approval decision | `handle(Decide)` | device | Applied only to the latest approval while `pending` and `device_open`. The first decision wins, whether from a device or the PC |
| Approval closed on devices | `approvalDeviceClose` | daemon | Timeout (`approvalWait` for PC-started turns, `stopWait` for device-started turns), rc off, or a lost hook connection |
| Allowed at the PC | `terminalAllow` | PC | Seen as the linked `PostToolUse`. If a stop was requested, it takes effect at the next `PreToolUse` |
| Denied at the PC | `localTurnStart` | PC | Seen only at the next `UserPromptSubmit`: the approval is closed as decided at the PC, and a new turn starts |
| Turn starts at the PC | `localTurnStart(device=false)` | PC | `UserPromptSubmit` with a new `prompt_id` / `turn_id`. Queued instructions are kept. A waiting `Stop` hook is released |
| Turn starts from a device | `localTurnStart(device=true)` | daemon | An instruction delivered through a waiting `Stop` hook. Only while rc is on |
| Turn ends | `finishTurn` | PC | `Stop` hook. Codex also uses `Interrupt` |
| Stop confirmed | `stopConfirmed` | PC | `Stop` hook while Stopping. Codex also uses `Interrupt` |
| Re-sync | `resync` | PC | The first hook after an unsynced period: `UserPromptSubmit`, `PreToolUse` or `PostToolUse` means running; `Stop` means idle |
| Launch | `launchStart` | device | Accepted only from a paired device, for a candidate directory, fresh (`staleThreshold`), and while fewer than `maxLaunched` launches count. The launch is `starting`; its prompt is kept with it, not queued |
| Bind | `launchBind` | agent | The marked first prompt of a `starting` launch: the session is created rc on and the launch's prompt queued. Any other marked prompt is blocked |
| Launch fails | `launchFail` | daemon | Not bound within 2 minutes, the agent's command failed, or an unsafe mode at binding. What was started is stopped |
| End | `handle(End)` | device | Launched sessions only: Stop, then rc off, then the agent's process is stopped. A `starting` launch is cancelled |
| Device revoked | `revoke` | Mac | Its instructions still queued in any session are discarded (reason: the device was revoked); one being handed to a `Stop` hook isn't delivered. Its `starting` launches are cancelled, and what they started is stopped. A launch of its that is bound but whose first prompt isn't queued yet (a Claude launch not yet confirmed) loses that prompt, which is reported discarded. Sessions it launched that are bound stay as they are: they belong to the user now, at the PC or from other devices. Its sealed results still to be sent are dropped. All of this is stored in the revocation's transaction ([06-security](06-security.md#revocation)) |
| Session end | `localSessionEnd` | PC | Close the session and set rc off. The turn counts as ended and pending approvals expire |
| Idle close | `idleClose` | daemon (hourly) | rc off and idle for `offSessionCloseAfter` (default 7 days), with nothing in flight: close it |
| Purge | (outside the model) | daemon (hourly) | Closed for `closedSessionRetention` (default 7 days): delete the session, its events and its attachments (attachments also go 30 days after they were stored, [02](02-agent-adapters.md#attachments)) |

### Turn state diagram

```
           localTurnStart               PermissionRequest
   Idle ────────────────▶ Running ─────────────────────▶ AwaitingApproval
    ▲ ▲                    │  ▲                              │
    │ │     finishTurn     │  └── decided (device / PC) ─────┘
    │ └────────────────────┘                                 │
    │                      │ stop / end                      │
    │                      ▼                                 │
    └── stopConfirmed ── Stopping ◀───────────────────────────┘
```

## Unknown deliveries

Delivery is acknowledged by the hook *process*, not by the agent. If no hook arrives for a delivered instruction before the next PC input, rc on, a daemon restart or the session's end, devices are told "this instruction may not have arrived". The daemon never redelivers it, so it is never run twice. The user can resend it.

## Daemon restart

Before accepting connections:

1. Mark all sessions unsynced. Expire pending approvals: their hook connections are gone and the decision has moved to the PC.
2. Sessions that were stopping stay stopping. A session that had `stop_requested` (AwaitingApproval, with its approval handed back to the terminal) becomes Stopping: the approval it waited for expired in step 1, so the stop no longer waits for the PC's decision. Deny their tools until a stop is confirmed (`Stop`, `Interrupt`, the next PC input, or for Codex a different `turn_id`).
3. Discard queued instructions and tell devices why.
4. Launches: mark `starting` launches as failed ("the denrei daemon restarted", no automatic retry), and run `claude stop` for the Claude ones that have a short id. Run again the `claude stop` of any launch whose stop hadn't run. Terminate leftover Codex `exec` processes, with the process groups they lead (`SIGTERM`, then `SIGKILL` after 10 seconds; until they are gone their hooks are handled as an exec's): those of launches whose `exec` hadn't exited, each signalled only when the process with its stored pid has its stored start time and executable and the launch's marker (with its secret) in its command line, checked again right before each signal; its process group only while that process leads it, or once no process has its pid. A process with that pid and another start time means the `exec` is gone. Launches whose `exec` exited are skipped, and so is one whose `exec` bound before it was stored (it is left to run, and its hooks are handled as a resident session's). A bound Claude launch whose short id never arrived fails, and its session is set rc off. A bound launch whose session is gone ends. Once the leftovers are gone, send a wake to each bound Codex launch whose session is active with rc on (one whose leftover couldn't be ended gets a `launch.wake_failed` notice instead, and the next instruction tries again): its `Stop` hook stopped waiting when the daemon went away, and the wake's turn re-syncs the session. A turn still being stopped gets no wake until the stop is confirmed; when the turn ran in a leftover `exec`, that `exec` ending confirms it, and the wake follows. As each launch's leftover is gone, its session is woken again if it still isn't re-synced or has instructions queued (until then its `Stop` hooks returned at once). A leftover that can't be ended (or processes that can't be listed) keeps its stop to do: an End of the launch tries the cleanup again, and a failure an End waits on, or of an `exec` known to have run, gives devices a `launch.stop_failed` notice. An ended launch whose stop is still to do keeps its session's association, so `session.end` by the session tries again. When a cleanup failed for a bound launch, the next instruction for its session tries it again (also while its turn is being stopped), and the wake follows once the `exec` is gone. A launch's check turn (the bind turn, or a wake's) stays one across a restart: its tool calls are denied and it isn't mirrored until it ends. Any hook that shows another turn ends it at once: a prompt without a marker, or (Codex) another turn's id. A Claude `Stop` (which names no turn) is taken as the check turn's only when the last prompt of its transcript is the check's marked one; when that can't be told, the turn is mirrored. A bound Claude launch has no such path: until its session's next hook, instructions for it are refused as for any unsynced session, and it can be continued at the PC (`claude attach`) or ended.

The agents keep running during a daemon restart. Hooks that run while the daemon is down return immediately.

## Invariants (checked by the model)

| Invariant | Meaning |
| --- | --- |
| `atMostOnceEffect` | Retrying a device command never causes a second effect |
| `onlyPairedDevices` | Only commands from paired, non-revoked devices have effects |
| `toolsRequireAuthorizedApproval` | A tool run after an approval was allowed by a paired device or at the PC |
| `awaitingIffPending` | AwaitingApproval ⇔ the latest approval is pending |
| `singleDecision` | An approval is decided once, even if both a device and the PC answer |
| `promptsNotDuplicated` | No instruction is queued or delivered twice |
| `queueCurrentEpoch` | Queued instructions exist only while rc is on and belong to the current epoch |
| `noQueuedAfterStop` | After a stop, no instruction sent before it is still queued: by channel order, and for the stopping device's own instructions also by its send time, however they arrived, while the stop's window lasts (a reply with the same send time as the stop is not before it) |
| `revokedLeavesNothingQueued` | A revoked device has no queued instructions and no starting launches |
| `unsyncedInert` | An unsynced session has no queued instructions, no approvals open on devices and no pending stop request |
| `closedSessionsInert` | A closed session runs nothing (a stopping session only waits to stop) |
| `deviceOpenOnlyWhileOn` | Approvals are open on devices only while pending and rc on |
| `launchLimit` | A launch never starts while `maxLaunched` launches count |
| `launchedPromptOnlyWhenBound` | The real prompt of a launch is delivered only after the launch is bound |
| `attachedNotFromDevice` | A session becomes connected only by rc on at the PC or by a launch requested by a paired device |
