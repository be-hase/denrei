# Quint model of the session lifecycle

[lifecycle.qnt](lifecycle.qnt) is a [Quint](https://quint-lang.org) specification of the session lifecycle in [03-session-lifecycle](../spec/03-session-lifecycle.md), with the parts of [02-agent-adapters](../spec/02-agent-adapters.md) (hooks, launching, [launch settings](../spec/02-agent-adapters.md#settings)) and [05-protocol](../spec/05-protocol.md) (commands, approvals, sealed messages) it depends on. It follows the spec text, not the daemon's code. [lifecycle_test.qnt](lifecycle_test.qnt) drives single paths through it step by step.

The cryptographic protocol has its own models: [proverif/](proverif/README.md) checks the handshake, pairing, the channel keys, resumption, sealed messages and revocation with [ProVerif](https://bblanche.gitlabpages.inria.fr/proverif/).

The daemon's parsers of network bytes have bounded proofs: [kani.md](kani.md).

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
    reachRecreated reachResumeBound

# Launch settings: random runs from two launched, idle sessions (initLaunched),
# with the steps of a restart or a settings wake more likely (stepSettings).
quint run lifecycle.qnt --init=initLaunched --step=stepSettings --invariant=allInvariants \
  --max-steps=40 --max-samples=20000 \
  --witnesses reachRebound reachRestartKept reachRestartFailed reachRestartWithdrawn \
    reachDeliveredAfterRebind reachCodexSettingsTaken reachCodexRollback reachCodexDeliveredAfterSettings \
    reachWakeRebound reachWakeForgotten reachWakeLeftRebound reachDeliveredAfterWake

# One invariant, or several with a report of which failed.
quint run lifecycle.qnt --invariants launchLimit attachedNotFromDevice --max-steps=40 --max-samples=20000
```

A violation prints the trace and a seed (`--seed=0x...`) that reproduces it. `quint test` runs the `run` definitions whose names end in `Test`; the others (`restartTestStopped` and `resumeStarted` here, `resumeOn` and `readOldStart` in the record layer's tests) are steps the tests build on.

The checks are random simulation and the scenario tests. `quint verify` (Apalache, which needs Java 21) can't take this model: Quint inlines its helper definitions, and the result is larger than the 20 MB of JSON Apalache accepts. Bounded model checking would need the state split into many variables with fewer helpers.

## What it models

- **Sessions** (`NoSession`, `Active` with `rc`, `Closed`), each with its epoch, sync state, turn (`Idle`, `Running`, `AwaitingApproval`, `Stopping`), turn generation, queue, whether its `Stop` hook waits, `stop_requested`, and its launch. A purge (`purge`) deletes a closed session but keeps its counters, so a session made again with its id starts above them.
- **Hooks**, as actions that may come at any time the spec allows:
  - `rcOn` (also while rc is on: the previous epoch's queue is discarded), `rcOffPc`;
  - `localTurnStart` (input at the PC, which also shows a denial at the PC);
  - `preToolUse` (which re-syncs an unsynced session as running, and applies a stop that waited for the PC's allow);
  - `postToolUse` (a tool a device allowed ran);
  - `permissionRequest` (open on devices, or answerable only at the PC);
  - `approvalDeviceClose`, `terminalAllow`;
  - `finishTurn` (`Stop`, which then waits for a device, or Codex's `Interrupt`, which doesn't);
  - `resyncIdle`, `stopConfirmed`;
  - `codexNewerTurn` (a Codex hook naming a newer turn, which ends the current turn and its stop);
  - `deliver` (an instruction handed to the waiting `Stop` hook: `localTurnStart(device=true)`);
  - `stopWaitEnds`, `localSessionEnd`, `idleClose`.

  Re-syncing hooks may show the same turn (Codex's `turn_id`) or a new one; `preToolUse` stands for any hook that shows a turn running. A `Stop` that shows a delivered instruction's turn marks it as arrived; an `Interrupt` doesn't.
- **Device commands**: `prompt.send` (`handle(Prompt)`), `turn.stop` (`handle(Stop)`), `approval.decide` (`handle(Decide)`), `session.rc_off`, `session.end` (`handle(End)`), `session.close` (`handle(Close)`) and `launch.start`. `session.end` names a launch or a session.
  - **Fields.** Commands carry `command_id`, `sent_at` and the fields 05 binds them with (`epoch` and `after_seq` for replies, `gen` for stops, `digest` for decisions). `sent_at` is both the daemon's corrected time, for staleness and epochs, and the reading of the device's own clock, which moves forward, stays put or is set back between two commands.
  - **Arrival.** Each device keeps an outbox of unconfirmed commands. Over its channel, commands arrive in order, and a reconnect resends the outbox in order; as sealed messages through the relay they arrive in any order.
  - **Checks.** Commands are de-duplicated by `command_id` (results are forgotten after `RESULT_TTL`, longer than `staleThreshold`), refused from unpaired or revoked devices, and rejected when stale (`staleThreshold`) or from before the epoch. Instructions, stops and decisions are also rejected while the session is unsynced (rc off is not), and so are instructions over `queueLimit` or with an `after_seq` before the latest PC turn or naming an event the device couldn't have seen.
  - **Stops.** A stop with `gen` applies only to that turn while it runs; one without discards what is queued even while idle. Every stop that gets that far, one that changes nothing included, is recorded with its sender's `sent_at` for the session. While its window is open an instruction from that sender with an earlier `sent_at` is refused (`stopped`), however it arrived, after the other reasons to refuse it.
    - Each stop's window (the longer of `staleThreshold` and 11 minutes after it was received) is abstracted as a step, `stopWindowEnds`, that may come at any time and ends the windows that began first (windows are equally long).
    - The daemon stores each sender's latest stop for the session; after a restart that one is compared again, for a window from the restart, which covers every earlier stop of the sender. A purge drops them.
- **Approvals**: one open at a time per session, decided by a device (latest, pending, open on devices, matching digest), at the PC (`terminalAllow`, or a denial seen at the next prompt), by a stop, or expired. A device's allow is applied only if the daemon's last check right before it passes; otherwise the request is handed back to the PC. The tool runs as a separate step after the hook's answer (`postToolUse`, or the `PostToolUse` that shows a PC allow).
- **Launches**: `launchStart` (paired devices, fewer than `maxLaunched` counting), `launchBind` (the marked first prompt, for a session the daemon doesn't know: the session is created rc on, its check turn runs, and the launch's prompt is queued; or, as a launch that resumes a conversation, for that conversation's session while it is closed or rc off with no other launch of it starting or bound, which opens it again in a new epoch, as rc on again does. Any launch may resume in the model; which conversation a launch names, and the agent's own check that it doesn't run, are left out), `launchFail`, End (cancelled or ended). A Claude launch can bind before `claude --bg` printed its short id: the prompt stays held and devices are refused for the session until `launchConfirm` (queued, if still in the epoch it was bound in) or `launchMismatch` (rc off, launch failed). End of a bind not yet confirmed cancels the launch; its session only goes rc off.
- **Launch settings** (`launch.settings`, `handle(Settings)`), taken only for a bound launch whose session is connected, synced and idle (no turn, approval, stop or delivery under way, no restart, settings wake or its `exec` in flight), and changing nothing for the same settings. Settings are one value, 0 to 2; a launch starts with 0, and `launch.start` carries the agent (Claude Code or Codex).
  - **Claude: a restart.** The launch is restarting, and what is queued is held. `restartStopped` (`claude stop` ran; a `Stop` hook that waited ends as any wait does, `stopWaitEnds`), then `launchRebind` (the resumed session's marked prompt, from the same session with rc on: the launch takes the new settings, the session keeps its epoch and runs a check turn, and what was queued meanwhile stays queued for that turn's `Stop`). It can fail before the stop (`restartStopFails`: the old settings stay and the waiting `Stop` hook gets what was queued) or past it (`restartFails`: rc off). Meanwhile instructions are queued and nothing is delivered. Before the stop a `SessionEnd` ends the session as always, which withdraws the restart; past it a `SessionEnd` closes nothing (until the rebind's check turn ends; a daemon restart forgets the rebind). rc off (and with it End) and rc on again withdraw a restart. A daemon restart ends one before its stop, which leaves the old process running with the old settings, and fails one past it, with rc off.
  - **Codex: from the next turn.** The launch shows the new settings at once, still to apply, keeping the ones Codex took last for a failure, and a waiting `Stop` hook is released.
    - `codexSettingsWake` sends the settings wake: its marker is taken and its `exec` runs. The model lets it come whenever the session is idle with rc on and no `Stop` hook waiting (the daemon sends it for an instruction, or to re-sync after a daemon restart).
    - `codexSettingsTurn` is its marked prompt starting its check turn: Codex takes the settings. While the `exec` runs, a `Stop` returns at once and a `SessionEnd` closes nothing.
    - `codexSettingsFails` (the turn doesn't start in time) and `codexSettingsExecExits` before the turn go back to the settings Codex took last. The `exec`'s exit ends the turn it started if that is still the current one.
    - `codexWakeTurn` is an ordinary wake, once no settings are to apply and no `exec` runs: sending it and its check turn starting are one step, and its `Stop` waits and gets what is queued.
    - rc off withdraws the marker, and the `exec` exits in its own time. A daemon restart forgets both (nothing identifies the `exec`). Either way the settings stay to apply.
- **Claude wakes** ([02-agent-adapters](../spec/02-agent-adapters.md#waking-a-claude-session)): `claudeWake` is a restart with the settings the launch has, for a confirmed launch whose session needs one (`wakeNeeded`: active with rc on, no `Stop` hook waiting, no stop under way, and either unsynced or idle with something queued). It then goes on as a restart with new settings. Asking for the wake and letting its stop run are separate steps: `restartStopped` (the stop) is enabled for a wake only while the session still needs it and no turn started since the wake began, and for new settings only while the session is idle with no turn since `launch.settings`; otherwise the restart can only end before the stop (`restartStopFails`), which also stands for a wake withdrawn by a hook or a stop of the turn. The rebind's check turn re-syncs the session. A daemon restart forgets a wake whose stop hadn't run; one whose stop ran, and whose check turn hadn't ended (bound back or not), is left (`wakeLeft`, stored in the daemon): the session stays rc on and unsynced, its `SessionEnd` closes nothing until the session re-syncs, and the resumed session can still bind back while it is unsynced. A wake tried again keeps a left one until the session is bound back: refused before its stop, the left wake still stands, and a rebind of what the left wake resumed withdraws the retry.
- **Revocation** (`revoke`), one step: the device's channel closes and its commands are ignored from then on; its queued instructions are discarded in every session, its starting launches cancelled, and a bound launch of its whose first prompt isn't queued yet (a Claude launch not yet confirmed) loses that prompt; bound sessions it launched stay.
- **Compaction** (`session.command` `compact`, [02-agent-adapters](../spec/02-agent-adapters.md#settings)) is a Claude restart with the settings the launch has, taken on the terms of `launch.settings`, so the model has it as `handle(Settings)`. Its stop also waits for the check a wake makes (`claude agents` and the transcript, no background task running), which only refuses stops the model allows, and a refusal ends the restart as a settings restart's failure before the stop does. The `claude -p` that compacts runs between `restartStopped` and the resume, while no process runs the session and with hooks off: it sends no hook and only delays the resume, so it is left out, as is its notice. A compaction that fails still resumes the session.
- **Daemon restart** (`restart`): sessions unsynced, approvals expired (a turn awaiting one goes on as running; a running turn stays running, as the daemon last saw it), queues discarded, unknown deliveries reported, stops kept, starting launches and unconfirmed binds failed, restarts with new settings kept before their stop and ended with rc off after it, Claude wakes forgotten before their stop and left after it, Codex settings wakes forgotten, channels dropped. Sealed commands in flight and stored command results survive.

Left out:

- whether a session's mode is safe (the model has no unsafe modes: the checks at `on`, at binding and before a delivery are not modeled);
- the candidate-directory check of `launch.start`;
- the deadlines (`stopWait`, the 2 minutes to bind, `offSessionCloseAfter`), which are actions that may happen at any time;
- Codex's `sent` delivery state, its `exec` and wake phases and how its turns are identified (a re-syncing hook just shows the same turn or a new one);
- the checks the daemon makes before applying a device's allow (one nondeterministic outcome stands for them);
- worktrees, attachments and cleanup outcomes;
- parallel approvals held behind the open one and the limit of 32 requests waiting on devices;
- launches without a prompt;
- of launch settings: what they are (one number stands for the model, effort and mode) and their checks (`bad_setting`, a Codex session that can't go back to its default); settings given in `launch.start`; the processes of a restart (`claude stop` and its retries, `claude --bg --resume`, a copy it starts, the stop of what was resumed) and the checks at the rebind (directory, unsafe mode), which `restartFails` stands for; markers and the new secret (a rebind or a wake's turn is the current one's marked prompt, from the launch's session); an ordinary wake in flight (its sending and its turn are one step) and its failures; the settings wake's `exec` beyond whether it runs (it may exit at any time);
- of Claude wakes: the instruction that asks for one (any may), the agent's own state (`claude agents`, the transcript's evidence that a `blocked` turn ended: the model trusts the check, and checks only that the daemon's own view still allows the stop), the timing between that check and `claude stop`, the watch of the check turn after a rebind (a lost answer to the marked prompt), the 2-minute timeout racing a resume still to run (`restartFails` stops what was resumed at once), and the wakes found to be in vain (a check turn that never showed running, a `Stop` hook that goes away without waiting: they only stop later wakes), the retries of a failed `claude stop` (`restartStopped` stands for the try that ran), and a crash with `claude --bg --resume` still running; a left wake isn't cleared when the session re-syncs at a `Stop`, as the daemon does, only at the rebind, rc off or the session's end;
- the daemon's close of an ended Claude launch's session whose process is gone with no `SessionEnd` ([03](../spec/03-session-lifecycle.md#transitions), "Ended session close"): its guard rests on Claude Code's own state (`claude agents`, its roster) and on time, so in the model such a session stays open until `localSessionEnd` or `idleClose`;
- local (non-device) clients;
- ids bound to their owner (the model has one owner).

Time is a logical clock; timeouts are actions that may happen at any time.

**Bounds.** A run has at most 12 commands, 2 restarts and a clock of 20 ticks. There are:

- 2 sessions (`s1` first turned on at the PC, `s2` first made by a launch);
- 3 launches (`maxLaunched` = 2);
- a queue limit of 2;
- 3 devices (`d1` and `d2` paired, `d2` revocable, `dx` a stranger who can only try sealed messages);
- settings 0 to 2.

**Random runs.** So that random runs reach deeper states, a device sends commands up to date with what it saw half the time (otherwise with fields out of date, left out or wrong), and names a session with rc on and a launch in progress when there is one; the hooks that end or interrupt a turn are a group of their own. The agent of a `launch.start` and the settings of a `launch.settings` reuse choices the device makes anyway (`allow`, which only `approval.decide` reads, and how far its clock moves): choices of their own make the runs several times slower.

From `init` a run seldom gets to a launched session that is idle and then through a restart. `initLaunched` starts there instead: `d1` launched a Claude Code session on `s1` and a Codex session on `s2`, both bound, their prompts delivered and their turns over, rc on in epoch 1 with their `Stop` hooks waiting. `stepSettings` is `step` with the steps of launch settings and Claude wakes, `launch.settings` and instructions over the channel, and the steps that take a restart or a settings wake on to a delivery, made more likely.

## Invariants

Each invariant 03 lists is a `val` of the same name. Four more, below the table's line, are those of launch settings ([02-agent-adapters](../spec/02-agent-adapters.md#settings)). `allInvariants` is the conjunction of them all.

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
| **Launch settings** | |
| `restartHoldsInstructions` | Nothing is delivered while a session's launch restarts; an instruction queued during a restart (or queued when it began) is delivered only after the rebind, or after a failure before the stop; and one discarded was discarded for a reason 03 gives (rc off or a new epoch, a stop that took effect while it was queued, its device revoked, a PC turn since it was queued for a reply, a daemon restart), not by the restart |
| `restartKeepsSession` | While a restart (or a Claude wake) is in flight its launch is bound to the session, which is active with rc on in the epoch and incarnation it had at `launch.settings` (or the wake); every rebind was to that session in that epoch |
| `restartFailureOff` | After a restart failed past the stop (or was withdrawn), the session isn't rc on in that epoch |
| `settingsRollback` | A launch shows the settings its agent took last, except a Codex launch's settings still to apply; the ones a failed Codex settings wake goes back to are always those Codex took last, however many changes came meanwhile |

`onlyPairedDevices` and `toolsRequireAuthorizedApproval` take a paired device to be one the user paired, and hooks to come from the agent.

- **Pairing.** The first holds against the user's own programs only in a daemon signed with a team identifier, which takes pairing only from the Mac app ([06-security](../spec/06-security.md#control-socket)). In a build without that check any process of the user can pair a device, which then counts as paired here.
- **Local clients.** A build with the `dev-client` feature also takes commands, approval decisions included, from local clients, which the model leaves out.
- **Hooks** are open to any process of the user in every build: the model's hooks stand for the agent's, and a process that sends made-up ones isn't modeled. Nor is a process of the user that writes a device into the data directory's database itself, which no build's check stops.

Some invariants hold by construction in the model as much as by the transitions, and the checks say less about them: `atMostOnceEffect` (results are looked up before anything else), `onlyPairedDevices` (the check comes first in `process`), `launchLimit` (the count is taken where the launch starts), and the first part of `restartHoldsInstructions` (`deliver` checks for a restart). They are still checked, so a later change to the model that breaks them shows.

Results: `quint test lifecycle_test.qnt` passes its 80 scenarios.

- From `init`, 10,000 random runs of 40 steps found no violation of `allInvariants` (about 12 minutes). Of the witnesses for 03's part they reached all but `reachSameTimeOvertake`, which needs more runs, and `reachDeliveredFromRevoked`, which revocation rules out. Some only rarely: a tool run after a device's allow in 1 run, a reply refused as `stopped` in 2. None got as far as a restart or a settings wake.
- From `initLaunched` with `stepSettings`, 20,000 random runs of 40 steps found no violation either (about 12 minutes). Restarts were bound back in 570 runs, kept the old process in 429, failed in 1,613 and were withdrawn in 686; an instruction queued during a restart was delivered after the rebind in 20. Codex took new settings in 871 runs and went back to the previous ones in 1,388, and an instruction was delivered after its settings changed in 24.

## Findings

- **Sealed messages and stops (settled in 03 and 05).** A sealed reply and a sealed stop can arrive the other way round, since the relay keeps no order. Deciding "sent before a stop" by channel order only would queue the reply, sent first, after the stop. The daemon refuses it as `stopped` by the device's send time (`sealedStopOvertakesReplyTest`), while the stop's window is open (`stopWindowTest`, `stopWindowRestartTest`). Equal send times can't be told apart: a reply and a stop with the same `sent_at` are not "before" each other (`reachSameTimeOvertake`).
- **Restart step 2 (settled in 03).** A session that kept `stop_requested` (and `AwaitingApproval`) through a restart while its approval expires would break `unsyncedInert` and `awaitingIffPending` (`restartKeepingStopRequestedTest`). 03 says such a session becomes Stopping, as the model does.
- **Revocation and work already accepted (settled in 03 and 06).** Revoking a device discards its queued instructions and cancels its starting launches (`revokeTest`).
- **Revocation during a Claude bind not yet confirmed (settled in 03 and 06).** The launch's prompt is held, not queued. A revocation that left it would let the confirmation queue an instruction from the revoked device, breaking `revokedLeavesNothingQueued`. Revocation drops that prompt too (`revokeDuringUnconfirmedBindTest`).

- **The restart's 2 minutes (open in 02).** The daemon counts them from `launch.settings`, so with `claude stop` slow (it is tried three times) the timeout can come before the stop has finished. 02 lists the timeout among the failures past the stop. The session is then set rc off while its process may still run with its previous settings, and a later failure of `claude stop` is ignored. No invariant breaks; the model lets `restartFails` come in either phase.

## Modeling decisions

- `rcOn` comes from the session's own hook, so the session is synced at once, and its one-line turn runs (`Running`) until its `Stop`.
- A stop that waited for the PC (`stop_requested`) takes effect at the next `PreToolUse` after the PC allows, not at the allow itself: the allowed tool runs first.
- After a restart the daemon doesn't know the turn: the model keeps `Stopping` for a stop in flight and `Idle` otherwise, with `synced` false, until a hook re-syncs it. A stopping session stays unsynced until its stop is confirmed, or a Codex hook names a newer turn.
- The device's own clock may move forward, stay put or be set back between two of its commands. Its readings are compared only with each other, for `stopped`. A clock set back after a stop makes the daemon refuse instructions sent after it, for the stop's window; one set back between a reply and a later stop lets the reply through, since by send time it isn't before the stop.
- Whether a stop's window is open is ghost state (`windows`), apart from what the daemon keeps, so `noQueuedAfterStop` also catches a daemon that forgets a stop.
- The stops recorded for `stopped` belong to the session: a purge deletes them with it, and a session made again with the id starts without any.
- Handing an instruction to the waiting `Stop` hook is one step: a revocation comes before it (the instruction is discarded) or after it (it was delivered, and stands).
- A delivered instruction is `Delivered` when the hook process takes it; a later hook of its turn marks it seen, and one no hook has shown becomes `Unknown` at the next PC input, rc on, restart or session end. It is never delivered again.
- A reply (`after_seq`) still queued when a turn starts at the PC is discarded, as 05 says.
- A rebind checks that the session is the launch's and has rc on, not its epoch: the epoch stays because every rc off withdraws the restart (`restartKeepsSession` checks that it does).
- A restart's 2 minutes count from `launch.settings`, so `restartFails` may also come before the stop (see Findings).
- `launch.settings` is taken in more states than the daemon takes it: the model keeps no ordinary wake in flight (the daemon is busy while one is), and no cleanup still to do after a withdrawn restart (`stop_pending`). The invariants are checked over these extra runs too.
- Hooks may still arrive while a restart's process is stopped; they change the turn, but nothing is delivered, and the rebind starts a check turn whatever the turn was.

## The record layer (record.qnt)

[record.qnt](record.qnt) models one channel's record layer and its resumption ([05-protocol](../spec/05-protocol.md#records), [06-security](../spec/06-security.md#channel-resumption), [04-transport](../spec/04-transport.md#framing)) over a network that loses, repeats, reorders and delays frames, breaks connections at any time, and carries frames an attacker puts in. [record_test.qnt](record_test.qnt) drives single paths through it, and [record_bugs_test.qnt](record_bugs_test.qnt) shows that each broken variant is caught.

```sh
quint typecheck record.qnt
quint test --max-samples=1 record_test.qnt
quint test --max-samples=1 record_bugs_test.qnt
quint run record.qnt --main=record_ok --invariant=allSafety --backend=rust --max-steps=80 --max-samples=50000
quint run record.qnt --main=record_ok --invariant=recoverable --backend=rust --max-steps=80 --max-samples=20000

# A broken variant (below): the invariant that catches it fails.
quint run record.qnt --main=record_acceptGap --invariant=recordsInOrder --backend=rust --max-steps=80 --max-samples=2000
```

What it models:

- **Records**: a sequence number per direction; an exclusive `ack`; every record kept until the peer acknowledges it; the window, for which a message waits, and the allowance beyond it for ack-only records, past which a side closes its transport; duplicates dropped unread; a gap or a record that doesn't open closing only the transport; an `ack` above what was sent ending the channel; and a message going to the channel's queue in the step that counts it received. Sizes are scaled down: the window holds two messages or eight ack-only records, and the allowance two ack-only records.
- **Resumption**: `r1` to `r4` and `abort`, one attempt at a time. A transport stands for either path, local or internet.
  - **The device** uses the old transport until it sends `r3`, may resume on purpose while that one still works, and sends records on the new one only after `r4`. It gives the channel up only after an `abort` answering `r1` or an authenticated error.
  - **The host** switches at a verified `r3`: it closes the old transport, then sends `r4`, then the records the device hasn't got. It refuses an `r3` that is late or whose channel has ended.
  - `next_h` and `next_d` acknowledge what is below them.
- **The attacker** can put frames on any transport (while fewer than five wait there one way): a copy of any frame sent so far (so also a record sent back to its sender, or a message of another attempt), a forged record or resumption message, or a cleartext `r1` or `abort`. Frames it makes up never authenticate.
- **The host ending the channel** (the daemon stopped, the device was revoked, the 10 minutes passed) is one action; `r1` is then answered with an `abort`.

Left out:

- the handshake that made the channel and the `m1` that may follow an `abort`;
- the checks on `r1` other than whether the host keeps the channel (version, ids, enrollment, signaling);
- keys, lengths, and the record and byte limits;
- messages that authenticate but aren't valid;
- when a side sends an ack-only record or a keepalive (it may at any time);
- the host's own 5 s deadline, and its taking a verified `r3` too late;
- a silent connection noticed by one side first (only a break of both ends, or one side closing first, is modeled);
- connections an attacker opens to the host, and the limits on connections and kept channels;
- an application that falls behind by more than 8 MiB.

A random run has at most 3 messages and 8 records each way and 5 transports. Loss and reordering on a connection that stays open go beyond what the real transports do, except with an attacker on the path.

| Invariant | What it says |
| --- | --- |
| `exactlyOnceInOrder` | Each application got the peer's messages 1, 2, 3 … up to some point: none missing before it, repeated or out of order |
| `recordsInOrder` | The same for records, ack-only ones included: each side took 0, 1, 2 … once each, and the next one it expects (the `ack` it sends) is their number |
| `ackedNotLost` | The channel's queue holds exactly the messages of the records a side took, in their order, as soon as it took them |
| `nonceUnique` | Each sequence number is sealed once, and every record sent is one that was sealed, unchanged |
| `windowBound` | The records kept stay within the window and the allowance, no message is sealed beyond the window, and every message an application sent was sealed (the sender waits, and doesn't drop it) |
| `gapClosesOnlyTransport` | A gap or a record that doesn't open closes the transport it came on, and doesn't end the channel |
| `noProtocolErrors` | Between two sides that follow the protocol, the channel ends only for the host's reasons or an `abort` answering `r1`, never on an authenticated error |
| `noStaleReads` | No side tries to open a record off a transport it has left, or (the device) one it hasn't switched to |
| `r4First` | On a resumed transport the host sends records only after `r4`, the device only after it took `r4` |
| `recoverable` | Where both sides still keep the channel, a calm network from there on brings the device back live on the host's transport with every message of both sides delivered |

`safety` is the conjunction of all but `noProtocolErrors` and `recoverable`, and `allSafety` adds `noProtocolErrors`.

`recoverable` stands in for liveness, and is weaker:

1. From each sampled state where both sides keep the channel it plays one fixed schedule: three rounds in which the device resumes on a fresh transport, the frames of each stream arrive in order, and each side sends what fits its window and acknowledges messages it took. The schedule has transports of its own and no limit on records, so a run that used up its budget isn't a dead end.
2. It then checks delivery, that the channel is live, and the other invariants.

It doesn't show that every fair schedule gets there.

`BUG` picks a broken variant, each a module of its own (`record_ok` is the model as specified):

| Variant | Caught by |
| --- | --- |
| `record_acceptGap`: a record after a gap is taken | `recordsInOrder`, `gapClosesOnlyTransport`, and `exactlyOnceInOrder` when a message is missing |
| `record_acceptDup`: a duplicate is taken | `recordsInOrder`, `exactlyOnceInOrder` |
| `record_reseal`: a record sent again is sealed again, with the current `ack` | `nonceUnique` |
| `record_alterResent`: a record sent again differs from the one sealed | `nonceUnique` |
| `record_windowDrop`: a message that doesn't fit the window is dropped | `windowBound` |
| `record_ignoreWindow`: a message is sealed whatever the window | `windowBound` |
| `record_transportQueue`: a message received waits in a queue of its transport | `ackedNotLost` |
| `record_endOnGap`: a gap ends the channel | `gapClosesOnlyTransport` |
| `record_readOld`: the device reads the old transport after its `r3` | `noStaleReads` |
| `record_recordsBeforeR4`: the host sends records before `r4` | `r4First` |
| `record_keepBelowNext`: `next_h` and `next_d` don't count as acknowledgements | `recoverable` |

Results: the 21 scenarios of `record_test.qnt` pass, and so do the 14 of `record_bugs_test.qnt`, which expect the violations. 100,000 random runs of 80 steps (two of 50,000) found no violation of `allSafety`, and 40,000 (two of 20,000) none of `recoverable`. The runs reached every witness, the rarest being a late `r3` refused (335 runs) and everything delivered after a gap (427); everything was delivered in 5,300. Random runs of each broken variant (2,000 for each invariant) also found the violations of the table.

The last variant shows why `next_h` and `next_d` have to acknowledge. With a full window and the whole ack-only allowance kept on both sides, neither may send the ack-only record the other waits for. A resumption delivers what was kept, but the first side to acknowledge it closes the transport again. The next resumption's `next_h` and `next_d` then cover those records and make room (`capTest`); if they didn't count, the channel would resume again and again without getting further.
