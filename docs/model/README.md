# Quint model of the session lifecycle

[lifecycle.qnt](lifecycle.qnt) is a [Quint](https://quint-lang.org) specification of the session lifecycle in [03-session-lifecycle](../spec/03-session-lifecycle.md), with the parts of [02-agent-adapters](../spec/02-agent-adapters.md) (hooks, launching) and [05-protocol](../spec/05-protocol.md) (commands, approvals, sealed messages) it depends on. It follows the spec text, not the daemon's code. [lifecycle_test.qnt](lifecycle_test.qnt) drives single paths through it step by step.

The cryptographic protocol has its own models: [proverif/](proverif/README.md) checks the handshake, pairing, the channel keys, resumption, sealed messages and revocation with [ProVerif](https://bblanche.gitlabpages.inria.fr/proverif/).

## Running it

Quint 0.33 (`npm install -g @informalsystems/quint@0.33.0`, or `mise use npm:@informalsystems/quint@0.33.0`). From this directory:

```sh
quint typecheck lifecycle.qnt
quint test lifecycle_test.qnt

# Random simulation: every invariant, and how often runs reach each situation.
quint run lifecycle.qnt --invariant=allInvariants --max-steps=40 --max-samples=50000 \
  --witnesses reachDelivered reachDeviceAllow reachDeviceAllowRan reachPcAllow reachPcDeny reachStopApplied \
    reachStopRequested reachStoppedRefusal reachSameTimeOvertake reachLaunchBound reachUnconfirmedBind reachLaunchPromptDelivered reachLimit \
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
- **Device commands** with `command_id`, `sent_at` (both the daemon's corrected time, for staleness and epochs, and the reading of the device's own clock, which moves forward, stays put or is set back between two commands) and the fields 05 binds them with (`epoch` and `after_seq` for replies, `gen` for stops, `digest` for decisions): `prompt.send` (`handle(Prompt)`), `turn.stop` (`handle(Stop)`), `approval.decide` (`handle(Decide)`), `session.rc_off`, `session.end` (`handle(End)`) and `launch.start`. Each device keeps an outbox of unconfirmed commands. Over its channel, commands arrive in order, and a reconnect resends the outbox in order; as sealed pushes they arrive in any order. Commands are de-duplicated by `command_id` (results are forgotten after `RESULT_TTL`, longer than `staleThreshold`), refused from unpaired or revoked devices, and rejected when stale (`staleThreshold`) or from before the epoch. Instructions, stops and decisions are also rejected while the session is unsynced (rc off is not), and so are instructions over `queueLimit` or with an `after_seq` before the latest PC turn or naming an event the device couldn't have seen. A stop with `gen` applies only to that turn while it runs; one without discards what is queued even while idle. Every stop that gets that far, one that changes nothing included, is recorded with its sender's `sent_at` for the session, and while its window is open an instruction from that sender with an earlier `sent_at` is refused (`stopped`), however it arrived, after the other reasons to refuse it. Each stop's window (the longer of `staleThreshold` and 11 minutes after it was received) is abstracted as a step, `stopWindowEnds`, that may come at any time and ends the windows that began first (windows are equally long). The daemon stores each sender's latest stop for the session; after a restart that one is compared again, for a window from the restart, which covers every earlier stop of the sender. A purge drops them. `session.end` names a launch or a session.
- **Approvals**: one open at a time per session, decided by a device (latest, pending, open on devices, matching digest), at the PC (`terminalAllow`, or a denial seen at the next prompt), by a stop, or expired. A device's allow is applied only if the daemon's last check right before it passes; otherwise the request is handed back to the PC. The tool runs as a separate step after the hook's answer (`postToolUse`, or the `PostToolUse` that shows a PC allow).
- **Launches**: `launchStart` (paired devices, fewer than `maxLaunched` counting), `launchBind` (the marked first prompt, for a session the daemon doesn't know: the session is created rc on, its check turn runs, and the launch's prompt is queued), `launchFail`, End (cancelled or ended). A Claude launch can bind before `claude --bg` printed its short id: the prompt stays held and devices are refused for the session until `launchConfirm` (queued, if still in the epoch it was bound in) or `launchMismatch` (rc off, launch failed). End of a bind not yet confirmed cancels the launch; its session only goes rc off.
- **Revocation** (`revoke`), one step: the device's channel closes and its commands are ignored from then on; its queued instructions are discarded in every session, its starting launches cancelled, and a bound launch of its whose first prompt isn't queued yet (a Claude launch not yet confirmed) loses that prompt; bound sessions it launched stay.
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
| `noQueuedAfterStop` | Nothing queued (from any device) when a stop took effect is still queued; no instruction is queued that came over the channel the stop came over, in the same epoch, and was sent before it; and no instruction let in while the stop's window was open is one the stopping device sent earlier by its clock, however it arrived |
| `revokedLeavesNothingQueued` | A revoked device has no queued instruction and no starting launch |
| `unsyncedInert` | An unsynced session (or one bound by a launch not yet confirmed) has nothing queued, no approval open on devices, and no `stop_requested` |
| `closedSessionsInert` | A closed (or purged) session has rc off, nothing queued or waiting, no pending approval or stop request, and no running turn; a stopping session has no pending approval, no `Stop` hook waiting and no second stop |
| `deviceOpenOnlyWhileOn` | An approval open on devices is pending, in an active session with rc on |
| `launchLimit` | No launch started while `maxLaunched` launches counted |
| `launchedPromptOnlyWhenBound` | A launch's prompt is held while the launch is starting (or bound but not confirmed), and queued or delivered only in the session it was bound to, once confirmed |
| `attachedNotFromDevice` | An active session with rc on was turned on at the PC or bound by the launch, asked for by a paired device, that it is bound to |

Some of 03's invariants hold by construction in the model as much as by the transitions, and the checks say less about them: `atMostOnceEffect` (results are looked up before anything else), `onlyPairedDevices` (the check comes first in `process`), and `launchLimit` (the count is taken where the launch starts). They are still checked, so a later change to the model that breaks them shows.

Results: `quint test lifecycle_test.qnt` passes its 31 scenarios. 50,000 random runs of 40 steps (two runs of 25,000) found no violation of `allInvariants`. They reached every witness but one, some only rarely: a reply refused as `stopped` in 11 runs, a tool run after a device's allow in 4, a reply and a stop with the same send time in 3. The one never reached is `reachDeliveredFromRevoked`, which revocation now rules out. On a busy machine such a run takes most of an hour.

## Findings

- **Sealed pushes and stops (now settled in 03 and 05).** A reply and a stop sent from notifications or Live Activity buttons can arrive the other way round. 03 used to decide "sent before a stop" by channel order only, so the reply, sent first, was queued after the stop. The daemon now refuses it as `stopped` by the device's send time (`sealedStopOvertakesReplyTest`), while the stop's window is open (`stopWindowTest`, `stopWindowRestartTest`). Equal send times can't be told apart: a reply and a stop with the same `sent_at` are not "before" each other (`reachSameTimeOvertake`).
- **Restart step 2 (now settled in 03).** It said to keep sessions that "had `stop_requested` in that state". Read literally, a session that keeps `stop_requested` (and `AwaitingApproval`) while its approval expires breaks `unsyncedInert` and `awaitingIffPending` (`restartKeepingStopRequestedTest`). 03 now says such a session becomes Stopping, as the model does.
- **Revocation and work already accepted (now settled in 03 and 06).** Revoking a device now discards its queued instructions and cancels its starting launches (`revokeTest`).
- **Revocation during a Claude bind not yet confirmed (now settled in 03 and 06).** The launch's prompt is held, not queued, so revocation as first written left it, and the confirmation then queued an instruction from the revoked device, breaking `revokedLeavesNothingQueued`. Revocation now drops that prompt too (`revokeDuringUnconfirmedBindTest`).

## Modeling decisions

- `rcOn` comes from the session's own hook, so the session is synced at once, and its one-line turn runs (`Running`) until its `Stop`. (03 once also called a session unsynced after rc on from off; it now says the same as its transition table.)
- A stop that waited for the PC (`stop_requested`) takes effect at the next `PreToolUse` after the PC allows, not at the allow itself: the allowed tool runs first.
- After a restart the daemon doesn't know the turn: the model keeps `Stopping` for a stop in flight and `Idle` otherwise, with `synced` false, until a hook re-syncs it. A stopping session stays unsynced until its stop is confirmed, or a Codex hook names a newer turn.
- The device's own clock may move forward, stay put or be set back between two of its commands. Its readings are compared only with each other, for `stopped`. A clock set back after a stop makes the daemon refuse instructions sent after it, for the stop's window; one set back between a reply and a later stop lets the reply through, since by send time it isn't before the stop.
- Whether a stop's window is open is ghost state (`windows`), apart from what the daemon keeps, so `noQueuedAfterStop` also catches a daemon that forgets a stop.
- The stops recorded for `stopped` belong to the session: a purge deletes them with it, and a session made again with the id starts without any.
- Handing an instruction to the waiting `Stop` hook is one step: a revocation comes before it (the instruction is discarded) or after it (it was delivered, and stands).
- A delivered instruction is `Delivered` when the hook process takes it; a later hook of its turn marks it seen, and one no hook has shown becomes `Unknown` at the next PC input, rc on, restart or session end. It is never delivered again.
- A reply (`after_seq`) still queued when a turn starts at the PC is discarded, as 05 says.
