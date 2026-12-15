# Quint model of the session lifecycle

[lifecycle.qnt](lifecycle.qnt) is a [Quint](https://quint-lang.org) specification of the session lifecycle in [03-session-lifecycle](../spec/03-session-lifecycle.md), with the parts of [02-agent-adapters](../spec/02-agent-adapters.md) (hooks, launching) and [05-protocol](../spec/05-protocol.md) (commands, approvals, sealed messages) it depends on. It follows the spec text, not the daemon's code. [lifecycle_test.qnt](lifecycle_test.qnt) drives single paths through it step by step.

## Running it

Quint 0.33 (`npm install -g @informalsystems/quint@0.33.0`, or `mise use npm:@informalsystems/quint@0.33.0`). From this directory:

```sh
quint typecheck lifecycle.qnt
quint test lifecycle_test.qnt

# Random simulation: every invariant that holds, and how often runs reach each situation.
quint run lifecycle.qnt --invariant=holdingInvariants --max-steps=40 --max-samples=50000 \
  --witnesses reachDelivered reachDeviceAllow reachDeviceAllowRan reachPcAllow reachPcDeny reachStopApplied \
    reachStopRequested reachLaunchBound reachUnconfirmedBind reachLaunchPromptDelivered reachLimit \
    reachStoppingUnsynced reachRetryAfterEffect reachUnknownDelivery reachDeliveredFromRevoked \
    reachRecreated

# One invariant, or several with a report of which failed.
quint run lifecycle.qnt --invariants launchLimit attachedNotFromDevice --max-steps=40 --max-samples=20000
```

A violation prints the trace and a seed (`--seed=0x...`) that reproduces it.

The checks are random simulation and the scenario tests. `quint verify` (Apalache, which needs Java 21) can't take this model: Quint inlines its helper definitions, and the result is larger than the 20 MB of JSON Apalache accepts. Bounded model checking would need the state split into many variables with fewer helpers.

## What it models

- **Sessions** (`NoSession`, `Active` with `rc`, `Closed`), each with its epoch, sync state, turn (`Idle`, `Running`, `AwaitingApproval`, `Stopping`), turn generation, queue, whether its `Stop` hook waits, `stop_requested`, and its launch. A purge (`purge`) deletes a closed session but keeps its counters, so a session made again with its id starts above them.
- **Hooks**, as actions that may come at any time the spec allows: `rcOn`, `rcOffPc`, `localTurnStart` (input at the PC, which also shows a denial at the PC), `preToolUse` (which re-syncs an unsynced session as running, and applies a stop that waited for the PC's allow), `postToolUse` (a tool a device allowed ran), `permissionRequest` (open on devices, or answerable only at the PC), `approvalDeviceClose`, `terminalAllow`, `finishTurn` (`Stop`, which then waits for a device, or Codex's `Interrupt`, which doesn't), `resyncIdle`, `stopConfirmed`, `codexNewerTurn` (a Codex hook naming a newer turn, which ends the current turn and its stop), `deliver` (an instruction handed to the waiting `Stop` hook: `localTurnStart(device=true)`), `stopWaitEnds`, `localSessionEnd`, `idleClose`. Re-syncing hooks may show the same turn (Codex's `turn_id`) or a new one; `preToolUse` stands for any hook that shows a turn running. A `Stop` that shows a delivered instruction's turn marks it as arrived; an `Interrupt` doesn't.
- **Device commands** with `command_id`, `sent_at` and the fields 05 binds them with (`epoch` and `after_seq` for replies, `gen` for stops, `digest` for decisions): `prompt.send` (`handle(Prompt)`), `turn.stop` (`handle(Stop)`), `approval.decide` (`handle(Decide)`), `session.rc_off`, `session.end` (`handle(End)`) and `launch.start`. Each device keeps an outbox of unconfirmed commands. Over its channel, commands arrive in order, and a reconnect resends the outbox in order; as sealed pushes they arrive in any order. Commands are de-duplicated by `command_id` (results are forgotten after `RESULT_TTL`, longer than `staleThreshold`), refused from unpaired or revoked devices, and rejected when stale (`staleThreshold`) or from before the epoch. Instructions, stops and decisions are also rejected while the session is unsynced (rc off is not), and so are instructions over `queueLimit` or with an `after_seq` before the latest PC turn or naming an event the device couldn't have seen. A stop with `gen` applies only to that turn while it runs; one without discards what is queued even while idle. `session.end` names a launch or a session.
- **Approvals**: one open at a time per session, decided by a device (latest, pending, open on devices, matching digest), at the PC (`terminalAllow`, or a denial seen at the next prompt), by a stop, or expired. A device's allow is applied only if the daemon's last check right before it passes; otherwise the request is handed back to the PC. The tool runs as a separate step after the hook's answer (`postToolUse`, or the `PostToolUse` that shows a PC allow).
- **Launches**: `launchStart` (paired devices, fewer than `maxLaunched` counting), `launchBind` (the marked first prompt, for a session the daemon doesn't know: the session is created rc on, its check turn runs, and the launch's prompt is queued), `launchFail`, End (cancelled or ended). A Claude launch can bind before `claude --bg` printed its short id: the prompt stays held and devices are refused for the session until `launchConfirm` (queued, if still in the epoch it was bound in) or `launchMismatch` (rc off, launch failed). End of a bind not yet confirmed cancels the launch; its session only goes rc off.
- **Daemon restart** (`restart`): sessions unsynced, approvals expired, queues discarded, unknown deliveries reported, stops kept, starting launches and unconfirmed binds failed, channels dropped. Sealed pushes in flight and stored command results survive.

Left out: whether a session's mode is safe (the model has no unsafe modes: the checks at `on`, at binding and before a delivery are not modeled); the candidate-directory check of `launch.start`; the deadlines (`stopWait`, the 2 minutes to bind, `offSessionCloseAfter`), which are actions that may happen at any time; Codex's `sent` delivery state, its `exec` and wake phases and how its turns are identified (a re-syncing hook just shows the same turn or a new one); the checks the daemon makes before applying a device's allow (one nondeterministic outcome stands for them); worktrees, attachments and cleanup outcomes; parallel approvals held behind the open one and the limit of 32 requests waiting on devices; launches without a prompt; local (non-device) clients; and ids bound to their owner (the model has one owner). Time is a logical clock; timeouts are actions that may happen at any time. A run has at most 12 commands, 2 restarts and a clock of 20 ticks; there are 2 sessions (`s1` first turned on at the PC, `s2` first made by a launch), 3 launches (`maxLaunched` = 2), a queue limit of 2 and 3 devices (`d1` and `d2` paired, `d2` revocable, `dx` a stranger who can only try sealed pushes). To spend the random runs on paths that get somewhere, a device sends commands up to date with what it saw half the time (otherwise with fields out of date, left out or wrong), and names a session with rc on and a launch in progress when there is one; the hooks that end or interrupt a turn are a group of their own.

## Invariants

Each invariant 03 lists is a `val` of the same name; `allInvariants` is their conjunction.

| Invariant | As modeled |
| --- | --- |
| `atMostOnceEffect` | No `command_id` has more than one effect |
| `onlyPairedDevices` | Every effect came from a device paired and not revoked when the daemon handled it |
| `toolsRequireAuthorizedApproval` | The hook answers allow only for an allow at the PC or from a paired device that wasn't revoked, and a tool runs (in that approval's turn) only after an allow |
| `awaitingIffPending` | An active session is `AwaitingApproval` exactly when its latest approval is pending; only the latest approval of an active session is ever pending, and only for its current turn |
| `singleDecision` | No approval is decided twice |
| `promptsNotDuplicated` | No instruction is queued twice or delivered twice, or is in two places in the queues |
| `queueCurrentEpoch` | Every queued instruction is in its session's queue, and every queue entry belongs to an active session with rc on, in its current epoch |
| `noQueuedAfterStop` | Nothing queued (from any device) when a stop took effect is still queued, and no instruction is queued that its device sent before a stop that took effect on the session in the same epoch |
| `unsyncedInert` | An unsynced session (or one bound by a launch not yet confirmed) has nothing queued, no approval open on devices, and no `stop_requested` |
| `closedSessionsInert` | A closed (or purged) session has rc off, nothing queued or waiting, no pending approval or stop request, and no running turn; a stopping session has no pending approval, no `Stop` hook waiting and no second stop |
| `deviceOpenOnlyWhileOn` | An approval open on devices is pending, in an active session with rc on |
| `launchLimit` | No launch started while `maxLaunched` launches counted |
| `launchedPromptOnlyWhenBound` | A launch's prompt is held while the launch is starting (or bound but not confirmed), and queued or delivered only in the session it was bound to, once confirmed |
| `attachedNotFromDevice` | An active session with rc on was turned on at the PC or bound by the launch, asked for by a paired device, that it is bound to |

`holdingInvariants` is `allInvariants` with `noQueuedAfterStop` replaced by `noQueuedAfterStopOnChannel`, the same property for instructions and stops that both came over a channel.

Some of 03's invariants hold by construction in the model as much as by the transitions, and the checks say less about them: `atMostOnceEffect` (results are looked up before anything else), `onlyPairedDevices` (the check comes first in `process`), and `launchLimit` (the count is taken where the launch starts). They are still checked, so a later change to the model that breaks them shows.

Results: `quint test lifecycle_test.qnt` passes its 26 scenarios. 50,000 random runs of 40 steps found no violation of `holdingInvariants` and reached every witness, the rarest (a tool run after a device's allow, a revoked device's instruction delivered) in a handful of runs. 50,000 runs checking `noQueuedAfterStop` alone find the violation described below. The runs take about half an hour each.

## Findings

- **`noQueuedAfterStop` fails with sealed pushes.** 03 decides "sent before a stop" by channel order, but sealed pushes have no order: a reply and a stop sent from notifications or Live Activity buttons can arrive the other way round, and the reply, sent first, is queued after the stop (`sealedStopOvertakesReplyTest`). Nothing in 03 or 05 rejects it: the reply's `epoch` and `after_seq` still match, since a stop starts no turn.
- **A literal reading of restart step 2 contradicts two invariants.** "Keep sessions that were stopping or had `stop_requested` in that state": a session that keeps `stop_requested` (and `AwaitingApproval`) while its approval expires breaks `unsyncedInert` and `awaitingIffPending` (`restartKeepingStopRequestedTest`). The model turns such a session's stop into `Stopping`.
- **Revocation and work already accepted.** An instruction accepted from a device, or a launch it started, is still delivered or bound after the device is revoked (`revokedDeviceInstructionTest`, `reachDeliveredFromRevoked`). `onlyPairedDevices` is checked at the time a command is handled; 06 doesn't say whether revoking a device drops what it queued.

## Modeling decisions

- `rcOn` comes from the session's own hook, so the session is synced at once, and its one-line turn runs (`Running`) until its `Stop`. 03 calls a session "unsynced ... after rc on from off", but its transition table syncs it in the same transaction; the model follows the table.
- A stop that waited for the PC (`stop_requested`) takes effect at the next `PreToolUse` after the PC allows, not at the allow itself: the allowed tool runs first.
- After a restart the daemon doesn't know the turn: the model keeps `Stopping` for a stop in flight and `Idle` otherwise, with `synced` false, until a hook re-syncs it. A stopping session stays unsynced until its stop is confirmed, or a Codex hook names a newer turn.
- A delivered instruction is `Delivered` when the hook process takes it; a later hook of its turn marks it seen, and one no hook has shown becomes `Unknown` at the next PC input, rc on, restart or session end. It is never delivered again.
- A reply (`after_seq`) still queued when a turn starts at the PC is discarded, as 05 says.
