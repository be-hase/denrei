# 03. Session lifecycle

Related ADRs: [0001](../adr/0001-attach-via-hooks.md)

Formal model: [docs/model/lifecycle.qnt](../model/lifecycle.qnt) (how to run it, and what it leaves out: [docs/model/README.md](../model/README.md)). The state and action names below match the model.

A session is one agent conversation running on the host. It is either connected on the PC (rc on) or launched from a device. The agent runs in the terminal, a desktop app or a launched process. The daemon only answers its hooks.

## Settings

The lifecycle's deadlines and limits are configuration items ([08-setup-and-operations](08-setup-and-operations.md#configuration)). This document and the model call them by the names in the first column.

| Name | Configuration key | Default | Range | Meaning |
| --- | --- | --- | --- | --- |
| `approvalWait` | `attach.approval_wait` | 7 days | 10 s to 7 days | How long devices can answer an approval in a turn started at the PC, unless input at the Mac hands it to the PC first (`returnOnInput`) |
| `returnOnInput` | `attach.return_on_input` | true | | In a turn started at the PC, input at the Mac (keyboard, mouse or trackpad) after an approval opened hands it to the PC ([02-agent-adapters](02-agent-adapters.md#claude-code)) |
| `stopWait` | `attach.stop_wait` | 7 days | 10 s to 7 days | How long a `Stop` hook waits for an instruction; also how long devices can answer an approval in a turn started from a device |
| `offSessionCloseAfter` | `attach.off_session_close_after` | 7 days | 1 hour to 365 days | How long a session can stay rc off and idle before it is closed |
| `closedSessionRetention` | `attach.closed_session_retention` | 7 days | 1 hour to 365 days | How long a closed session is kept before it is purged |
| `allowUnsafeModes` | `attach.allow_unsafe_modes` | false | | Lets sessions in unsafe modes be connected ([06-security](06-security.md#unsafe-modes)) |
| `queueLimit` | `limits.queue_limit` | 5 | 1 to 50 (clamped) | Instructions queued per session |
| `staleThreshold` | `limits.stale_threshold` | 10 min | 10 s to 7 days | How old a device command may be when it arrives |
| `maxLaunched` | `limits.max_launched` | 5 | 1 to 50 | Launches that may count at once ([02-agent-adapters](02-agent-adapters.md#limits)) |

A duration outside its range makes the configuration invalid.

## Ordering and freshness

- Device commands arrive in order on an authenticated channel. Retries after a reconnect are de-duplicated by `command_id`.
- Stale input is judged by the device's send time (`sent_at`), corrected by the clock offset measured during the channel handshake ([05-protocol](05-protocol.md#hello)). An instruction, approval decision, stop or `launch.start` older than `staleThreshold` when it arrives is refused (`stale`). Sealed messages also have their own 10-minute window ([05-protocol](05-protocol.md#sealed-one-shot-messages)).
- Approvals are answered with `approval.decide {n}`. Only the latest open request is accepted.
- "Sent before a stop" is decided by channel order: an instruction sent after a stop also arrives after it. Instructions waiting in the device outbox are sent in order.
- Sealed messages ([05-protocol](05-protocol.md#sealed-one-shot-messages)) can overtake each other and a channel's commands. So the daemon also keeps, for each session and sender, the `sent_at` of the latest stop it took from that sender (stored in `stops`, so it holds across a restart):
  - An instruction from the same sender with an earlier `sent_at` is refused with `stopped`. Had it arrived first, the stop would have discarded it (or, for a stop while the turn was already stopping, left it queued; refusing it then errs toward the later stop).
  - Both times are on the device's own clock, so no clock offset enters.
  - The stop's time is compared only for as long as an instruction sent before it could still pass the freshness checks: the longer of `staleThreshold` and 11 minutes (a sealed message's 10, and its minute for clocks) after the daemon took the stop. Each stop has its own window, counted from when its command was received; for a stop taken before a restart, the window counts from the daemon's start. So a device clock that ran ahead and was set back refuses nothing for longer than that.
  - The other reasons to refuse an instruction (unsynced, stale, the epoch, the event a reply answers) are checked first.
  - Instructions from other devices are ordered by arrival. Their clocks say nothing about this one's, and a skewed clock would otherwise refuse an instruction sent after the stop.

## States

### Session

| State | Model | Meaning |
| --- | --- | --- |
| (none) | `NoSession` | Nothing is connected for this agent session |
| Active, rc on | `Active`, `rc = true` | Mirrored to devices. Instructions, approvals and stops from devices are accepted |
| Active, rc off | `Active`, `rc = false` | Not connected. History is kept, and rc on resumes in the same place on devices |
| Closed | `Closed` | The agent ended the session (`SessionEnd`), a device took it off the list (`session.close`), or it was idle and off for too long. Hooks of a closed session leave it closed; an rc on in it opens it again (rc on (again), below) |

Each rc on starts a new **epoch** (`rc_epoch`). Instructions, approval decisions, stops and `session.rc_off` created on a device before the current epoch began are rejected (`old_epoch`).

A session is **unsynced** after a daemon restart: the daemon doesn't know the agent's state until the next hook.

- rc on doesn't leave a session unsynced. The `on` comes from the session's own hook, so the daemon knows the agent's state: the session is synced in the same transaction, and the one-line turn that answers `on` runs (`Running`) until its `Stop` (see rc on below).
- While unsynced, instructions, stops and approvals from devices are rejected with "checking session state, try again in a moment" (`unsynced`). rc off is accepted.
- A Claude launch bound before `claude --bg` named its session is treated the same until that confirms it ([Launch](#launch)).
- A session that was stopping before the restart, or had `stop_requested`, is stopping after it, and keeps denying tools until a stop is confirmed.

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
| sent | Codex only: handed to the `Stop` hook, which Codex may still drop; a later hook settles it as `delivered` or `discarded` ([02-agent-adapters](02-agent-adapters.md#codex)) |
| delivered | Claude Code: handed to the `Stop` hook and acknowledged by the hook process. Codex: a later hook showed Codex went on with it |
| unknown | Delivered, but no later hook showed that the agent received it ([Unknown deliveries](#unknown-deliveries)) |
| discarded | Dropped after acceptance: a stop, rc off, end, a daemon restart, a turn started at the PC before a reply was delivered, or the revocation of the device that sent it. The device is told why |
| rejected | Not accepted. The device is told why (below) |

Reasons an instruction is rejected:

| Code | Reason |
| --- | --- |
| `rc_off` | The session is not connected (or unknown: `no_session`) |
| `unsynced` | The session is unsynced |
| `stale` | Older than `staleThreshold` |
| `old_epoch` | Sent before the current epoch began, or a reply (`epoch`, `after_seq`) to an earlier epoch |
| `bad_request` | A reply whose `after_seq` names no event of the session, or with only one of `epoch` and `after_seq`; more than 6 images, or one named twice |
| `newer_turn` | A reply to an event older than the latest turn started at the PC |
| `stopped` | Sent before a stop from the same sender that the daemon took first ([Ordering](#ordering-and-freshness)) |
| `empty` | No text and no attachments |
| `bad_attachment`, `limit` | An image that isn't a ready upload of the sender's, or is used by another session or a launch; or the session's images would exceed 256 MiB ([05-protocol](05-protocol.md#attachments)) |
| `queue_full` | `queueLimit` instructions are already queued |

A launch's prompt is not an instruction until the launch is bound: it is kept with the launch (the model calls it `Held`), and queued only once the launch is bound and, for Claude, confirmed.

### Approval

| State | Meaning |
| --- | --- |
| pending | Waiting. Only the latest approval of a session can be pending |
| allowed / denied | Decided, on a device or at the PC |
| expired | The turn ended, was interrupted or re-synced, the session closed, or the daemon restarted |

`device_open` says whether devices can still answer. It becomes 0 on timeout, rc off, a lost hook connection or a restart, and never becomes 1 again. From then on, only the PC can answer.

### Launch

| State | Meaning |
| --- | --- |
| starting | Asked for by a paired device and started; not bound yet. Counts toward `maxLaunched` |
| bound | Its marked first prompt arrived: the session exists, rc on. Counts toward `maxLaunched` while the session is active with rc on |
| failed | Not started, not bound within 2 minutes, refused at binding (unsafe mode, or a Codex sandbox that can't be verified), bound to a session it didn't start (Claude, by the short id), or `starting` or bound but not yet confirmed across a daemon restart |
| cancelled | Ended from a device before binding, or before a bound Claude launch was confirmed; or `starting` when its device was revoked |
| ended | Ended from a device after binding, its session ended at the PC (`SessionEnd`, or closed as it would close it), or its session was purged |

A bound Claude launch is also `restarting` while it restarts with new settings or to compact its conversation ([02-agent-adapters](02-agent-adapters.md#settings)): from `launch.settings` (or `session.command` `compact`) until its resumed session binds back or the restart fails. Nothing is delivered to its session meanwhile, and once its stop is let run the session's `SessionEnd` doesn't close it (before that, it closes the session, which withdraws the restart). A wake of a Claude session ([02-agent-adapters](02-agent-adapters.md#waking-a-claude-session)) restarts it the same way, with the settings it has; it isn't shown or stored as `restarting`, and a hook of the session or a stop of its turn withdraws it until its `claude stop` is let run. From then on, until its check turn's `Stop`, the launch stores that it is waking. A bound Codex launch may have settings still to apply, which its next wake carries.

## Transitions

| Transition | Model | From | Effect |
| --- | --- | --- | --- |
| rc on (first) | `rcOn` | PC | Create the session, start epoch 1, emit `session.connected`. A session made again after an earlier one with its id was purged starts its epoch, turn generation and approval numbers above the highest any purged session reached, so nothing a device kept from before (an approval it showed) matches it. The `on` itself comes from this session's hook, so the session is synced in the same transaction, and the one-line turn runs (`Running`) until its `Stop` |
| rc on (again) | `rcOn` | PC | Start a new epoch on the same session, re-sync as above. Approvals left from before are expired. An instruction whose delivery is unknown is reported as "may not have arrived" before the previous turn is cleaned up |
| rc off | `rcOffPc`, `handle(RcOff)` | PC / device | Discard queued instructions (tell devices), close approvals on devices, release a waiting `Stop` hook, emit `session.disconnected` |
| Instruction | `handle(Prompt)` | device | Accepted if rc is on, the session is synced, the command is fresh, belongs to the current epoch, wasn't sent before a stop the same device sent and the daemon took ([Ordering](#ordering-and-freshness)), and fits the queue (`queueLimit`). Otherwise rejected with a reason ([Instruction](#instruction-device--agent)) |
| Stop | `handle(Stop)` | device | If a turn is running or awaiting approval, it becomes Stopping, and a pending approval still open on devices is answered deny. If the approval was already handed back to the terminal, it can't be revoked: `stop_requested` is recorded and the stop happens after the PC decides. Queued instructions are discarded. A stop while the turn is already stopping (or its stop waits for the PC) changes nothing, so instructions queued after the first stop stay. Every stop that gets this far, the ones that change nothing included, records its `sent_at` for its sender ([Ordering](#ordering-and-freshness)). A stop naming a turn that has already ended (`gen`) records nothing, since it takes nothing back |
| Approval requested | `permissionRequest` | PC | `PermissionRequest` while rc is on and the session is synced: approval #n, AwaitingApproval. A request devices can't show in full (its input too large, or omitted by the hook client) gets no number: it is left to the PC, and devices get an `approval.at_pc` notice. So does a request beyond the 32 that may wait on devices per session (a stop then waits for its answer at the PC) |
| Approval decision | `handle(Decide)` | device | Applied only to the latest approval while `pending` and `device_open`. The first decision wins, whether from a device or the PC. An allow goes through only if the daemon's last check right before it passes (the files of an edit, a Codex session's sandbox); otherwise the request is handed back to the PC |
| Approval closed on devices | `approvalDeviceClose` | daemon | Timeout (`approvalWait` for PC-started turns, `stopWait` for device-started turns), input at the Mac in a PC-started turn (`returnOnInput`), rc off, or a lost hook connection |
| Allowed at the PC | `terminalAllow` | PC | Seen as the linked `PostToolUse`. If a stop was requested, it takes effect at the next `PreToolUse` |
| Denied at the PC | `localTurnStart` | PC | Seen only at the next `UserPromptSubmit`: the approval is closed as decided at the PC, and a new turn starts |
| Turn starts at the PC | `localTurnStart` | PC | `UserPromptSubmit` with a new `prompt_id` / `turn_id`. Queued instructions are kept, except replies (`after_seq`) to what came before, which are discarded. A waiting `Stop` hook is released. A stop still to be confirmed counts as confirmed |
| Background work | `localTurnStart` | agent | Claude Code: between turns, while no `Stop` hook waits, a background subagent's tool hook or a `<task-notification>` prompt, a background task's result ([02-agent-adapters](02-agent-adapters.md#subagents-and-background-tasks)). A turn starts as at the PC, but of the latest turn's origin. Queued instructions are kept, except replies (`after_seq`) to what came before |
| Codex newer turn | `codexNewerTurn` | PC | A Codex hook whose `turn_id` names a turn newer than the current one: the current turn ends, with any stop asked for it, and the new turn is running (or, for a `Stop`, ended) |
| Turn starts from a device | `deliver` | daemon | The head of the queue is delivered through a waiting `Stop` hook. Only while rc is on |
| Stop wait ends | `stopWaitEnds` | PC / daemon | The `Stop` hook's wait ends without an instruction: `stopWait`, Esc, rc off, input at the PC, or an `Interrupt`. A `Stop` that leaves a background subagent running (Claude Code) ends its wait at once, with nothing queued |
| Turn ends | `finishTurn` | PC | `Stop` hook. Codex also uses `Interrupt` |
| Stop confirmed | `stopConfirmed` | PC | `Stop` hook while Stopping. Codex also uses `Interrupt` |
| Re-sync | `resyncIdle`, `preToolUse`, `localTurnStart` | PC | The first hook after an unsynced period: `UserPromptSubmit`, `PreToolUse` or `PostToolUse` means running; `Stop` means idle |
| Launch | `handle(LaunchStart)` | device | Accepted only from a paired device (or a local client when `[launch] dev_local_clients = true`), for a candidate directory, fresh (`staleThreshold`), and while fewer than `maxLaunched` launches count. The launch is `starting`; its prompt is kept with it, not queued. A launch that resumes a conversation is refused while the conversation's session is rc on, a launch of it is starting or bound, any launch of it (one cancelled before it bound included) hasn't finished stopping what it started, a `claude stop` by the short id of a launch of it may still run, or the agent may be running it ([02-agent-adapters](02-agent-adapters.md#resuming-a-conversation)) |
| Bind | `launchBind` | agent | The marked first prompt of a `starting` launch: the session is created rc on and its check turn runs. A launch that resumes a conversation binds only from that conversation's session; a session the daemon has of it (closed, or rc off with no launch of it starting or bound) is opened again instead, as rc on again opens one: the same id and history, a new epoch, instructions of unknown delivery reported, approvals left from before expired, surface `launched`. The launch's prompt is queued when the launch is known to have started this session; a Claude launch whose short id hasn't arrived yet keeps it until `launchConfirm`. Any other marked prompt is blocked |
| Launch confirmed | `launchConfirm` | daemon | Claude: the short id shows the bound session is the one started. The prompt is queued if rc is still on from the bind's epoch, and discarded otherwise |
| Launch mismatch | `launchMismatch` | daemon | Claude: the bound session isn't the one started, or `--bg` failed. The session is set rc off and the launch fails |
| Launch fails | `launchFail` | daemon | Not bound within 2 minutes, the agent's command failed, or an unsafe mode at binding. What was started is stopped |
| Settings change | `handle(Settings)` | device | `launch.settings` for a bound launch whose session is connected and idle ([02-agent-adapters](02-agent-adapters.md#settings)). Claude: the launch is `restarting`, the session's process is stopped and resumed with the new settings; instructions accepted meanwhile stay queued. Codex: the settings apply from the next turn, which a settings wake starts; a waiting `Stop` hook is released |
| Compact | `handle(Settings)` | device | `session.command` `compact` for a bound Claude launch whose session is connected and idle, with no background task running: a restart with the settings it has, taken and checked as a settings change, with `claude -p --resume <id> "/compact …"` run between the stop and the resume ([02-agent-adapters](02-agent-adapters.md#settings)). The model has it as a settings change: the `-p` step runs while no process runs the session, sends no hook (hooks are off for it), and only delays the resume. A compaction that fails still resumes the session |
| Claude wake | `claudeWake`, `wakeWithdrawn` | daemon | An instruction from a device that would be taken, for a launched Claude session that is unsynced, or idle with instructions queued, with no `Stop` hook waiting and no stop under way ([02-agent-adapters](02-agent-adapters.md#waking-a-claude-session)): a restart with the settings it has. Its stop runs only if, right before it, `claude agents` shows the agent idle and the session still needs the wake with no turn since; a hook or a stop of the turn before then withdraws it. It goes on as a restart with new settings (rebind, failures), and its check turn re-syncs the session |
| Rebind | `launchRebind` | agent | Claude: the resumed session's marked prompt, with the launch's new secret, from the same session, with rc on. The epoch stays; its check turn runs, and the queued instructions are delivered at its `Stop` |
| Restart fails | `restartStopFails`, `restartFails` | daemon | Claude: before the stop, the session keeps running and its previous settings. After it (the resume failed, a copy was started, the resumed session was refused, or it wasn't bound back within 2 minutes), the session is set rc off and what was resumed is stopped |
| End | `handle(End)` | device | Launched sessions only: Stop, then rc off, then the agent's process is stopped. A `starting` launch, or a bound Claude launch not yet confirmed, is cancelled |
| Device revoked | `revoke` | Mac | Its instructions still queued in any session are discarded (reason: the device was revoked); one being handed to a `Stop` hook isn't delivered. Its `starting` launches are cancelled, and what they started is stopped. A launch of its that is bound but whose first prompt isn't queued yet (a Claude launch not yet confirmed) loses that prompt, which is reported discarded. Sessions it launched that are bound stay as they are, for the PC and other devices. Its sealed results still to be sent are dropped. All of this is stored in the revocation's transaction ([06-security](06-security.md#revocation)) |
| Session end | `localSessionEnd` | PC | Close the session and set rc off. The turn counts as ended and pending approvals expire. A launch bound to it ends (nothing is stopped; a stop under way stays to do, and a Claude stop that failed with no task of it still running is dropped), so it no longer holds the conversation. A `SessionEnd` of a session already closed (idle and off for too long) does the same for its launch |
| Ended session close | — (not modeled) | daemon | Claude: a session still open with rc off, which the ended launch's short id names and which has had no hook since the launch last changed. A check begins right before a `claude stop` of it; the stop exited 0, or failed with Claude Code's background service gone, and then `claude agents` and the service's roster show nothing of the session that may run; then 10 seconds pass with no hook of the session (any hook ends the check), no rc on and no later check that found the same, and `claude agents` still shows nothing of it that may run. It is closed as its `SessionEnd` would close it ([02](02-agent-adapters.md#launching-sessions-from-a-device)). The model has no such action: there, such a session stays open until `localSessionEnd` or `idleClose` |
| Device close | `handle(Close)` | device | `session.close` of a session that is rc off, with no launch of it `starting` or `bound` and no stop of denrei's under way (of its turn, or of its launch's process): close it as `localSessionEnd` does (a turn it still shows counts as ended, approvals expire). Nothing is stopped ([05-protocol](05-protocol.md#sessionclose)) |
| Idle close | `idleClose` | daemon (hourly) | rc off and idle for `offSessionCloseAfter`, with nothing queued: close it |
| Purge | `purge` | daemon (hourly) | Closed for `closedSessionRetention`: delete the session, its events, its recorded stops and its attachments (attachments also go 30 days after they were stored, [02](02-agent-adapters.md#attachments)). The session's counters are kept, so a session made again with the id starts above them |
| Daemon restart | `restart` | daemon | [Daemon restart](#daemon-restart) |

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

Delivery is acknowledged by the hook *process*, not by the agent. If no hook arrives for a delivered instruction before the next PC input, rc on, a daemon restart or the session's end, devices are told "this instruction may not have arrived" (`prompt.state` `unknown`). The daemon never redelivers it, so it is never run twice. The user can resend it.

## Daemon restart

The agents keep running during a daemon restart. Hooks that run while the daemon is down return immediately ([01-architecture](01-architecture.md#local-control-socket)). Before accepting connections, the daemon:

1. Marks all sessions unsynced, and expires pending approvals: their hook connections are gone and the decision has moved to the PC.
2. Keeps sessions that were stopping in Stopping. A session that had `stop_requested` (AwaitingApproval, with its approval handed back to the terminal) becomes Stopping: the approval it waited for expired in step 1, so the stop no longer waits for the PC's decision. Their tools are denied until a stop is confirmed (`Stop`, `Interrupt`, the next PC input, or for Codex a different `turn_id`).
3. Discards queued instructions and tells devices why.
4. Recovers launches, as below.

**Launches that didn't finish starting.**

- `starting` launches fail ("the denrei daemon restarted"), with no automatic retry. The daemon runs `claude stop` for the Claude ones that have a short id.
- It runs again the `claude stop` of any launch whose stop hadn't run.
- A bound Claude launch whose short id never arrived fails, and its session is set rc off.
- A bound Claude launch that was restarting (with new settings, or to compact) is no longer, and keeps the settings it had. If its stop had been let run (stored with the launch), its session is set rc off and its process stopped ("the denrei daemon restarted"), with the attach hint; if not, nothing was stopped, and the session stays rc on and unsynced like the others. Why it restarted is stored with it, so a compaction cut short is told as the compaction's failure (`command.failed`), and a settings restart as that one's (`launch.settings_failed`).
- A wake of a Claude session whose stop wasn't let run yet is forgotten: the session stays rc on and unsynced like the others. One whose stop was, and whose check turn hadn't ended (stored with the launch), leaves the session rc on and unsynced too, but the stopped process's `SessionEnd` doesn't close it until the session re-syncs, and the resumed session's marked prompt still binds it back, also while a wake tried again checks the agent.
- A Codex launch whose settings were still to apply keeps them so: its next wake carries them.
- A Codex launch with no `exec` the daemon can check (none was known to start, or the one known wasn't stored with its start time and executable) has nothing left to stop: it holds nothing that a resume of its conversation waits for.
- A bound launch whose session is gone ends.
- An ended Claude launch whose session is still open, with no hook since the launch last changed, is checked: if nothing of the session may run, it is stopped again and the session closed ([02](02-agent-adapters.md#launching-sessions-from-a-device)).

**Leftover Codex `exec` processes.** The daemon terminates the `exec` processes of launches whose `exec` hadn't exited, with the process groups they lead (`SIGTERM`, then `SIGKILL` after 10 seconds). Until they are gone, their hooks are handled as an exec's.

- Each is signalled only when the process with its stored pid has its stored start time and executable, and the launch's marker (with its secret) in its command line. This is checked again right before each signal. Its process group is signalled only while that process leads it, or once no process has its pid.
- A process with that pid and another start time means the `exec` is gone.
- Launches whose `exec` exited are skipped. So is one whose `exec` bound before it was stored: it is left to run, and its hooks are handled as a resident session's.

**Waking launched Codex sessions.** Once the leftovers are gone, the daemon sends a wake to each bound Codex launch whose session is active with rc on: its `Stop` hook stopped waiting when the daemon went away, and the wake's turn re-syncs the session. Claude launches are woken later, for an instruction (below).

- One whose leftover couldn't be ended gets a `launch.wake_failed` notice instead, and the next instruction tries again.
- A turn still being stopped gets no wake until the stop is confirmed. When the turn ran in a leftover `exec`, that `exec` ending confirms it, and the wake follows.
- As each launch's leftover is gone, its session is woken again if it still isn't re-synced or has instructions queued (until then its `Stop` hooks returned at once).

**Cleanup that fails.** A leftover that can't be ended (or processes that can't be listed) keeps its stop to do.

- An End of the launch tries the cleanup again. A failure an End waits on, or one of an `exec` known to have run, gives devices a `launch.stop_failed` notice.
- An ended launch whose stop is still to do keeps its session's association, so `session.end` by the session tries again.
- When a cleanup failed for a bound launch, the next instruction for its session tries it again (also while its turn is being stopped), and the wake follows once the `exec` is gone.

**Check turns.** A launch's check turn (the bind turn, or a wake's) stays one across a restart: its tool calls are denied and it isn't mirrored until it ends.

- Any hook that shows another turn ends it at once: a prompt without a marker, or (Codex) another turn's id.
- A Claude `Stop` (which names no turn) is taken as the check turn's only when the last prompt of its transcript is the check's marked one. When that can't be told, the turn is mirrored.
- A bound Claude launch is woken only for an instruction ([02-agent-adapters](02-agent-adapters.md#waking-a-claude-session)): waking it stops and resumes its process, which the daemon doesn't do to every launched session at each of its starts. The first instruction for its unsynced session is refused (`unsynced`, saying the session is being resumed), since an unsynced session keeps nothing queued, and the daemon wakes it if `claude agents` (and for a `blocked` session, its transcript) shows the agent idle right before the stop. Once the wake's check turn has re-synced the session, instructions are taken again. If the agent isn't idle, or that can't be told, devices are told why; a turn that runs re-syncs the session at its `Stop`, and it can also be continued at the PC (`claude attach`) or ended.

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
