# Quint model of the session lifecycle

[lifecycle.qnt](lifecycle.qnt) is a [Quint](https://quint-lang.org) specification of the session lifecycle in [03-session-lifecycle](../spec/03-session-lifecycle.md), with the parts of [02-agent-adapters](../spec/02-agent-adapters.md) (launching, [the daemon's Claude Code processes](../spec/02-agent-adapters.md#where-a-claude-code-conversation-is), [launch settings](../spec/02-agent-adapters.md#settings)) and [05-protocol](../spec/05-protocol.md) (commands, approvals, sealed messages) it depends on. It follows the spec text, not the daemon's code. [lifecycle_test.qnt](lifecycle_test.qnt) drives single paths through it step by step.

The cryptographic protocol has its own models: [proverif/](proverif/README.md) checks the handshake, pairing, the channel keys, resumption, sealed messages and revocation with [ProVerif](https://bblanche.gitlabpages.inria.fr/proverif/).

The daemon's parsers of network bytes have bounded proofs: [kani.md](kani.md).

## Running it

Quint 0.33 (`npm install -g @informalsystems/quint@0.33.0`, or `mise use npm:@informalsystems/quint@0.33.0`). From this directory:

```sh
quint typecheck lifecycle.qnt
quint test lifecycle_test.qnt

# Random simulation from an empty daemon: every invariant, and how often runs
# reach each situation.
quint run lifecycle.qnt --invariant=allInvariants --max-steps=25 --max-samples=10000 \
  --witnesses reachLaunchBound reachLaunchPromptDelivered reachLimit reachRetryAfterEffect reachResumeBound \
    reachOwnedExit reachReleasingExit reachHandedOff

# From a Claude session in its first turn and an idle Codex session (initLaunched).
quint run lifecycle.qnt --init=initLaunched --invariant=allInvariants --max-steps=40 --max-samples=10000 \
  --witnesses reachDelivered reachDeviceAllow reachDeviceAllowRan reachPcAllow reachPcDeny reachStopApplied \
    reachStoppedRefusal reachSameTimeOvertake reachLaunchBound reachLaunchPromptDelivered reachLimit \
    reachRetryAfterEffect reachUnknownDelivery reachDeliveredFromRevoked \
    reachRecreated reachResumeBound reachReleasedIdle reachAtMac reachOwnedExit reachReleasingExit \
    reachLeftover reachClaimFailed reachHandedOff

# From there too, with their commands, approvals, settings changes and releases
# more likely (stepLaunched).
quint run lifecycle.qnt --init=initLaunched --step=stepLaunched --invariant=allInvariants \
  --max-steps=40 --max-samples=20000 \
  --witnesses reachReleasedIdle reachRelease reachReleaseAfterTurn reachReleaseInterrupt reachAtMac reachMacAfterTurn \
    reachOwnedExit reachTurnInterrupted reachDeliveredAfterRelease reachClaudeSettingsMidTurn reachClaudeSettingsRefused \
    reachCodexSettingsTaken reachCodexSettingsAhead reachCodexEnding reachCodexEnded reachCodexEndFailed \
    reachReleasingExit reachQueuedAtMac reachStartAfterMac reachReleasedToMac reachStartWhileReleasing reachStaleExit \
    reachOpenElsewhere reachEndedExit reachRestartReleasing \
    reachEndedFree reachEndedAtMac reachLeftover reachLeftoverGone reachLeftoverStays reachLeftoverGoneLater \
    reachQueuedForLeftover reachStartAfterLeftover reachReleaseUnscanned reachScanned reachScanReleased \
    reachUnreadable reachFoundOpen reachStartUnreadable \
    reachClaimFailed reachRewaited reachClaimAtMac reachMacAtWrite reachMissed reachSplit reachTookOver reachStoppedAtMac \
    reachHandedOff reachHandedRegistered reachQueuedForHandoff reachHandoffTakenUp reachStartRefused reachHandoffTaken \
    reachDeviceAllow reachDeviceAllowRan reachPcAllow reachPcDeny reachStopApplied reachUnknownDelivery

# Approvals: from a turn of each session that waits for one (initAsking), the Codex
# session's begun by the daemon or by a terminal, with their answers more likely (stepAsking).
quint run lifecycle.qnt --init=initAsking --step=stepAsking --invariant=allInvariants \
  --max-steps=20 --max-samples=40000 \
  --witnesses reachDeviceAllow reachDeviceAllowRan reachPcAllow reachPcDeny reachPcAfterExpiry reachPcBeforeDevice \
    reachDecisionUnknown reachStopApplied

# One invariant, or several with a report of which failed.
quint run lifecycle.qnt --invariants launchLimit connectedOnlyByLaunch --max-steps=40 --max-samples=20000
```

A violation prints the trace and a seed (`--seed=0x...`) that reproduces it. `quint test` runs the `run` definitions whose names end in `Test`; the others (`restartTestStopped`, `resumeStarted` and `claudeLaunchStarting` among them here, `resumeOn` and `readOldStart` in the record layer's tests) are steps the tests build on.

The checks are random simulation and the scenario tests. `quint verify` (Apalache, which needs Java 21) can't take this model: Quint inlines its helper definitions, and the result is larger than the 20 MB of JSON Apalache accepts. Bounded model checking would need the state split into many variables with fewer helpers.

## What it models

- **Sessions** (`NoSession`, `Active` with `rc`, `Closed`), each with its epoch, turn (`Idle`, `Running`, `AwaitingApproval`, `Stopping`), turn generation, queue, whether its process or thread waits for an instruction, and its launch. Every session is made, and opened again, by a launch. A purge (`purge`) deletes a closed session but keeps its counters, so a session made again with its id starts above them.
- **What the drivers report** of a Claude process or a Codex thread, as actions that may come at any time the spec allows:
  - `preToolUse` (a call of the turn);
  - `permissionRequest` (open on devices);
  - `approvalDeviceClose` (the time to answer ran out, or the agent took the request back);
  - `itemEnds` (the call an approval was for ran, or was declined, by the answer the agent took);
  - `finishTurn` (the turn is over, and the process or thread waits for an instruction), `stopConfirmed`;
  - `localTurnStart` (a turn no device started: a terminal's on a Codex thread the daemon has open, or one Claude Code begins by itself between turns);
  - `terminalAnswers` (a terminal that has the Codex thread open answers a request first: Codex has taken no answer yet);
  - `rcOffPc` (`denrei end`, the process going on as another conversation (`/clear`) or showing an unsafe mode, or a thread that can't be opened again).

  Of a Claude session they come only while a process of the daemon's runs it, one being let go of included. What a process at the Mac does isn't reported, so a Claude session has no `terminalAnswers`, and its `localTurnStart` is Claude Code's own.
- **The daemon's own steps**: `deliver` (an instruction given to the waiting process or thread: `localTurnStart(device=true)`) and `idleClose`.
- **Device commands**: `prompt.send` (`handle(Prompt)`), `turn.stop` (`handle(Stop)`), `approval.decide` (`handle(Decide)`), `session.rc_off`, `session.end` (`handle(End)`), `session.close` (`handle(Close)`), `session.release` (`handle(Release)`) and `launch.start` (`handle(LaunchStart)`). `session.end` names a launch or a session.
  - **Fields.** Commands carry `command_id`, `sent_at` and the fields 05 binds them with (`epoch` and `after_seq` for replies, `gen` for stops, `digest` for decisions). `sent_at` is both the daemon's corrected time, for staleness and epochs, and the reading of the device's own clock, which moves forward, stays put or is set back between two commands.
  - **Arrival.** Each device keeps an outbox of unconfirmed commands. Over its channel, commands arrive in order, and a reconnect resends the outbox in order; as sealed messages through the relay they arrive in any order.
  - **Checks.** Commands are de-duplicated by `command_id` (results are forgotten after `RESULT_TTL`, longer than `staleThreshold`), refused from unpaired or revoked devices, and rejected when stale (`staleThreshold`) or from before the epoch. So are instructions over `queueLimit` or with an `after_seq` before the latest PC turn or naming an event the device couldn't have seen.
  - **Stops.** A stop with `gen` applies only to that turn while it runs; one without discards what is queued even while idle. Every stop that gets that far, one that changes nothing included, is recorded with its sender's `sent_at` for the session. While its window is open an instruction from that sender with an earlier `sent_at` is refused (`stopped`), however it arrived, after the other reasons to refuse it.
    - Each stop's window (the longer of `staleThreshold` and 11 minutes after it was received) is abstracted as a step, `stopWindowEnds`, that may come at any time and ends the windows that began first (windows are equally long).
    - The daemon stores each sender's latest stop for the session; after a restart that one is compared again, for a window from the restart, which covers every earlier stop of the sender. A purge drops them.
- **Approvals**: one open at a time per session, decided by a device (latest, pending, matching digest), answered by a terminal on a Codex thread (`terminalAnswers`), denied by a stop, or closed unanswered (`approvalDeviceClose`, rc off, the end of the turn). A device's allow is applied only if the daemon's last check right before it passes.
  - **Two sides.** An approval has the daemon's state, which devices are shown (`state`), what the daemon answered the agent (`answer`), and the agent's side: whose answer it took, the first one (`took`, `tookAllow`), and whether the tool ran. A Claude process takes the daemon's answer as it is given. Codex takes it as the request's item ends (`itemEnds`), unless a terminal answered before that.
  - **Closed unanswered**, or with an allow that fails the check, it is expired, and the daemon denies it. In a turn a terminal began on a Codex thread it answers nothing: the request stays the terminal's, which can allow it, and the tool runs, for as long as the turn does.
  - **A device's decision on a Codex thread** isn't final (`final`) until the item ends. It stands if the item ended that way, becomes `AtPc` if it ended the other way, and expires if the end doesn't tell (`itemEnds` with `told` false), or the turn ends, a new one starts, rc goes off or the daemon restarts before.
- **Launches**: `launch.start` (paired devices, fewer than `maxLaunched` counting) and End (cancelled or ended).
  - **Codex** launches start, and bind by `launchBind` (Codex has started the thread on the resident app-server, for a session the daemon doesn't know: the session is created rc on and idle, and the launch's prompt is queued; or, as a launch that resumes a conversation, for that conversation's session while it is closed or rc off with no other launch of it starting or bound, which opens it again in a new epoch), or fail (`launchFail`). The daemon's client of the thread then waits for instructions between turns, with no time limit: `deliver` is its `turn/start`, one instruction at a time. The daemon is one client of a thread at a time, as it runs one process of a Claude Code conversation at a time: a later connection waits for the one before it to end, so the end of one is never the next one's. End of a bound one takes two steps: asked for (`codexEnd`: the launch is `ending`, still bound, its session connected and taking no instruction, its turn stopping), then confirmed (`codexEnds`: rc off, the launch ended) or not (`codexEndFails`: the session goes on, `launch.stop_failed`; it stands for an End that left what may be the Mac's too). End of a thread let go of with nothing running, which asks nothing of Codex, is both in a row. `ending` survives a restart.
  - **Claude** launches bind as `launch.start` is handled, to the session of their conversation on the same terms (or are refused): rc on in a new epoch, the launch's prompt queued, and the daemon's process started.
  - Any launch may resume in the model; which conversation a launch names, and the agents' own checks that it doesn't run, are left out.
- **Where a Claude conversation is** ([02-agent-adapters](../spec/02-agent-adapters.md#where-a-claude-code-conversation-is)): a bound Claude launch is `held` by the daemon's process (`Daemon`), being let go of (`Releasing`: the process is told to go and hasn't exited yet; `releasingTo` says where the conversation goes then), let go of (`Released`), open at the Mac (`Mac`), or held by a process left from before a restart that the daemon couldn't end, or couldn't tell is that process (`Leftover`). The launch has the command for the Mac only while it is `Released`: open at the Mac it isn't offered again (opening it a second time would fork the conversation), nor while a leftover holds it.
  - **Processes** are numbered as the daemon asks for them, across launches (`latestRun`, `firstRun`), and `live` holds the one that runs a conversation. The daemon runs one process of a conversation at a time: one it asks for is `starting` until the one before it has exited. Its driver then does what comes before the start (`ownedObserves`: the catch-up, which takes a while, and anything may happen meanwhile), and the process starts after that (`ownedStarts`), checked again right before: no longer held `Daemon` (let go of meanwhile) or kept for a hand-off to a terminal (`reserved`), it doesn't start, and the conversation goes where it was to go (`startsRefused`). Then the daemon reads the session records again: the conversation open in a terminal at the Mac (or by a leftover the driver couldn't end), nothing starts, the session shows `Mac`, and what is queued waits until it is closed there. A process that doesn't start (its directory changed, it couldn't be run) is gone as one that ends by itself. Started, it runs with the launch's settings.
  - **The process** waits between turns, with no time limit, and takes the queued instructions one at a time. Its driver is offered the first one (`ownedOffer`: the waiter is marked as delivering it, and the process counts as busy) and then claims it (`ownedClaim`: off the queue, and written to the process); `deliver` is the two in one step. Anything that drops what is queued between the two (a stop) withdraws the offer: the claim fails and drops the waiter, and the driver waits again (`ownedRewait`: only for the current process, idle, with no waiter). So does a claim once the conversation was seen open at the Mac since the offer (`macOpen`), which leaves the instruction queued. One kept for a turn that is to end (opened at the Mac, or released during a turn, while the offer stood) has no turn coming, so it goes as the driver waits again, as at the end of a turn. An instruction for a conversation let go of, or being let go of, is queued and asks for a process (held `Daemon` again; a release asked for before is done with). While a process left from before a restart is still to be dealt with, it is queued and asks for none: it waits for the leftover step.
  - **Letting go** goes through `Releasing`: the process's input closes, and the conversation is free (or the Mac's) once it has exited (`ownedExited`). For whatever reason the process goes, a conversation known to be open at the Mac (`macOpen`) goes to the Mac, never to `Released`. `ownedIdle`: idle (no turn, nothing queued, no approval open). `session.release`: let go of already, it reads the session records and answers `released` (the command for the Mac is the session's attach hint, shown while it is `released`), or `mac` if another process has the conversation open, or `releasing` if they can't be read; not looked at since a restart, `releasing`; open at the Mac or held by a leftover, `mac` or `leftover`, with no command; being let go of, `releasing`; otherwise what is queued is dropped and the process goes at once when no turn of it is under way, during a turn when it ends (`releaseAfterTurn`, instructions refused meanwhile), or with `interrupt` at once, the turn stopped. No notice says when it is done: devices see the session's state. Before a conversation is shown `released` (its process exited while being let go of or ended by itself, or the leftover step settles it), the daemon reads the session records (`readRecords`, fail-closed): another process has it open, it is the Mac's; they can't be read, it stays shown `releasing` (`unscanned`) until the watcher's next look; otherwise it is `released`. A turn of a process being let go of isn't the next process's: a release, or the Mac, while the next one is still to start lets go at once. A process let go of before it started starts only to go, or doesn't start.
  - **A process being let go of** can still report: its interrupted turn's `Stop` ends that turn and waits for nothing. A turn it ends without reporting is over as it exits. The exit of an older run of the launch (let go of while the next one waited to start) changes nothing else; the exit of a launch that ended (rc off, End) frees the conversation (`Releasing` goes to where it was to go), and ends the turn it was in and closes its approvals, if its session is still as the launch left it.
  - **The Mac.** `macTerminal` opens or closes the conversation in a terminal at the Mac, at any time; the daemon sees it only by looking. `recordsReadable` makes the session records unreadable, or readable again, at any time: every read fails closed, and the watcher looks only while they can be read. Unreadable right before a start, nothing starts: what is queued is dropped, as for a process that doesn't start. `macOpens` (the watcher sees it open): an idle process goes at once, and what is queued waits; during a turn the turn goes on (`macOpen`) and the process goes when it ends; being let go of, it goes to the Mac once the process has exited; let go of already, the session shows `Mac`. `macCloses`: `Released`, and what waited starts the daemon's process (`takeUpQueued`), to be delivered in order; closed there before the daemon's turn ended, the daemon keeps the process, also when the watcher hasn't seen it closed (`turnOver` reads the records again); while it is being let go of, it is `Released` once the process has exited. The watcher follows the session's launch while it is bound, or ended and still the session's current launch (`placeOf`): what it sees of a launch that ended moves it between `Released` and `Mac`, or changes where it goes, as for a bound one. `seenOpen` is what the daemon last saw (by the watcher, or the check right before a start). A restart keeps it, since what was seen open isn't known closed until someone looks again, and `looked` says whether the daemon has looked since its last restart. After a restart the watcher's first look is `ownedScan` (below). The watcher can't tell a process of the daemon's whose pid it doesn't know yet from a terminal's, so it doesn't look at a conversation whose process is still to start with none of its launch's before it; nor at one held `Leftover`, whose process it follows by itself. A leftover the driver couldn't end counts as open there for a conversation the Mac has. While the Mac has it, or `macOpen`, or it goes to the Mac, instructions are queued (`queuedAtMac`, up to `queueLimit`) and wait until it is closed there. `macAnswers`: the Claude desktop app, whose idle process isn't in the model since it holds nothing, takes a turn between two looks, so the daemon's process doesn't know of it (`missed`); so may a terminal that is closed again. Right before a claim the driver looks at both: open at the Mac, the process goes and the instruction waits; something missed, the process is replaced and the next one takes it. `takeOver`: a device goes on with it, and the daemon closes the terminal, at once when it is idle or the device asks to stop what runs there (`terminalTurn`), else once it is idle (`takesOverWhenIdle`), unless that device is revoked first; what waited is then taken up as after `macCloses`. A terminal that can't be told for sure, is suspended, doesn't go or comes back is left out.
  - **Handing it to a terminal.** `handOff` is the Mac's `resume.release` (`denrei resume`): as `session.release`, but during a turn it changes nothing. Let go of, or being let go of, the conversation is kept for the hand-off (`reserved`): for as long as the process that asked for it lives (`holder`), or for a time when that process can't be told. Meanwhile no process of the daemon's starts for it, and instructions are queued (`queuedForHandoff`) and wait. The world's side is `handTerm`: `denrei resume` waits (1); told the conversation is free while it is kept for it, it runs the agent in its place (`handedStarts`, 2), whose session record the daemon can't see until it is written (`handedRegisters`, 3: open at the Mac); it exits at any time (`handedExits`). `handoffEnds`: the watcher finds the process gone, or the time is up, and what waited is taken up (`takeUpQueued`), which also waits while the hand-off lasts. A hand-off kept for a time ends when the watcher sees the conversation open at the Mac. One kept for a process ends when the watcher sees its own agent's record (`handoffTaken`: the process it is kept for, or one under it, as a wrapper runs one), and the conversation is then the Mac's as any terminal's; another terminal's record doesn't end it. The model takes it that an agent writes its record within the time a hand-off is kept for. A restart forgets hand-offs.
  - **Its end.** `ownedExited` while held: the process ended by itself; the turn is over, its approvals close, and rc stays on; the conversation is `Released`, and what is queued is dropped, or the Mac's if it was opened there during the turn, and what is queued waits for it to be closed there. rc off and End end the launch, and let go of the process: held, the conversation is `Releasing` until the process has exited, going to `Released`, or to `Mac` if it was opened there during the turn. Otherwise where it is stays as it is: open at the Mac it stays `Mac`, with no command, until the watcher sees it closed there. A process still to start starts only to go, or doesn't start (with the conversation open at the Mac, the conversation is the Mac's). What the process still reports is taken as before.
  - **Stops** interrupt the turn, as for any session (`handle(Stop)`, then `stopConfirmed`).
  - **Resuming** a conversation is refused while a launch of it that ended still holds it: its process being let go of, or a leftover not known to be gone.
- **Launch settings** (`launch.settings`, `handle(Settings)`), taken for a bound launch, whose session is connected, and changing nothing for the same settings. Settings are one value, 0 to 2; a launch starts with 0, and `launch.start` carries the agent (Claude Code or Codex).
  - **Claude: in place**, at any time, a turn under way included. The launch shows the new settings at once, and the daemon's process is sent the change (`changes`): it takes it (`ownedSettingsTaken`) or refuses it (`ownedSettingsRefused`), and the launch then shows the settings the process runs with, unless a later change is still to be answered (see Findings). With no process the settings are stored, and the next process starts with them.
  - **Codex: from the next turn**, at any time, a turn under way included. The launch shows the new settings at once, and the next turn the daemon starts (`deliver`) names them, so the thread takes them then; a turn under way goes on with what it started with.
- **Revocation** (`revoke`), one step: the device's channel closes and its commands are ignored from then on; its queued instructions are discarded in every session, and its starting launches cancelled; bound sessions it launched stay.
- **An instruction cancelled** (`cancelPrompt`), one step: any paired device takes one queued instruction out of the queue, and the others keep their order. Offered to the driver and not claimed yet, it isn't delivered (`cancelTest`).
- **Compaction** of a Claude session (`session.command` `compact`, [02-agent-adapters](../spec/02-agent-adapters.md#commands-the-daemon-runs)) is an instruction to its process, so the model has it as `handle(Prompt)`, refused as an instruction is. Codex's compaction isn't modeled.
- **Daemon restart** (`restart`, `restartKilled`): approvals expired (a turn awaiting one goes on as running; a running turn stays running, as the daemon last saw it), queues discarded, unknown deliveries reported, stops kept, starting launches failed, channels dropped. A bound Codex launch's session stays connected: its thread stayed on the app-server, a turn under way is followed until it ends, and an idle one waits for its next instruction. A launch bound to a session the daemon didn't know stands for a new thread (`fresh`); with no turn since it bound, Codex has no rollout of it, so the launch ends and its session goes rc off. The daemon asks Codex for such a thread (it opens it, and Codex refuses one with no rollout); the model takes Codex's answer from the turns it has, in one step, since nothing runs at the Mac during its restart: a turn run at the Mac while the daemon was down, which Codex's answer would tell, isn't modeled, nor is how the daemon stores that a turn ran (the model's generation since the bind stands for it). Of the daemon's Claude processes none is still to start, the drivers' offers and waits are gone, and runs are numbered anew.
  - **Stopped** (`restart`), the daemon ended its processes. **Killed** (`restartKilled`), a process that ran may still run. One known by its pid and start time is a leftover of its launch (bound or ended), and stays one across a further restart until the driver has dealt with it. One whose start time isn't known isn't signalled: it runs on as a process that isn't the daemon's, which the model has keep the conversation open as a terminal at the Mac does.
  - Each conversation is let go of: `Releasing` (to `Released`) while a leftover of the conversation is still to be ended, else `Released` (one being let go of too). What the daemon knew of the terminals is gone: each launch it ran is `unscanned`, and one let go of shows `releasing`, with no command for the Mac (a release answers `releasing`), until the watcher has read the session records for it or a process of it has started (the check right before reads them). The watcher's first look (`ownedScan`) applies what it sees as `macOpens` or `macCloses` would, and does a release asked for meanwhile; found closed there, what waited starts the daemon's process. It stays rc on, and a turn under way is over (devices get `turn.stopped`).
  - **The leftover step** (`leftoverDone`): the driver deals with leftovers before anything else (`leftoverDue`), so a start waits for it. The leftover ended or found gone, each launch of the conversation still `Releasing` with no process asked for goes where it was to go (after the read before `released`; a release a device asked for meanwhile is done). An instruction queued meanwhile then starts a process if the conversation is `Released`, waits if it is the Mac's, and is dropped if it is held `Leftover`. A release meanwhile drops what is queued, and an instruction after it is the one that counts. One the driver couldn't end, or couldn't tell is that process, isn't the daemon's any more but keeps its stored pid and start time: those launches are held `Leftover`. Then instructions are refused (`busy`), a release answers `leftover` with no command, End leaves it `Leftover`, a resume is refused, and no process of the daemon's starts for it. A later check (the watcher's) that finds it gone is the same step with `gone`: each launch held `Leftover` goes where it was to go. A session that went rc off before the restart with a stop still to be confirmed is over with the step, gone or not (at the restart, with no leftover of it): nothing reports the end of its turn, and the session can be closed then. No process of the conversation is asked for while the step is due.
  - A bound Claude launch that ran as a background session of an earlier version (`owned` false; the tests start one from `initLegacy`) ends, and its session goes rc off. Sealed commands in flight and stored command results survive.

Left out:

- whether a session's mode is safe (the model has no unsafe modes: the checks at binding and before a delivery are not modeled);
- the sessions of terminals that a database of denrei up to 0.1.4 holds, and the step that ends them as the daemon starts;
- the candidate-directory check of `launch.start`;
- the deadlines (`stopWait`, `offSessionCloseAfter`, `release_after`), which are actions that may happen at any time;
- Codex's `sent` delivery state and how its turns are identified;
- of a Codex thread the daemon runs: what outlives its turns (commands and subagents, whose they are, and how the driver ends them, which `codexEnds` stands for), its connection to the app-server (letting go of an idle thread, connecting again, a resume refused because the Codex app has the thread, which drops what is queued), the read of the thread before each instruction (an instruction offered while a turn of the Mac's runs stays queued, as an offer withdrawn does) and a turn of the Mac's that takes an instruction in the moment after it, whose owner the user message that opened it tells (until then nothing is answered in it for the Mac, and no device's stop of it is sent; such a stop fails and leaves its approval open, where the model's stop always takes and denies it at once, so the model's stop of a Codex thread stands for one that is sent);
- the checks the daemon makes before applying a device's allow (one nondeterministic outcome stands for them), and the time between a device's decision and that final check, in which a stop or rc off withholds an allow. `handleDecide` with `checkOk` stands for the check and the record that come before the driver answers, for both agents, and `toolsRequireAuthorizedApproval` covers what the driver answers (`answer`). Codex saying that a request is resolved before its item ends isn't a step of its own: a device that decides after a terminal, before the daemon hears of it, is `handleDecide` and then `terminalAnswers`. Only the session's latest request can be answered by a terminal, and a request Codex asks again after a restart is a new one;
- worktrees, attachments and cleanup outcomes;
- requests devices can't show in full, which are denied at once, or left to the terminal in a Codex turn begun there, with nothing recorded;
- parallel approvals held behind the open one and the limit of 32 requests waiting on devices;
- launches without a prompt;
- of launch settings: what they are (one number stands for the model, effort and mode) and their checks (`bad_setting`, a Codex session that can't go back to its default); settings given in `launch.start`; a Claude process's control requests (a change is one request, answered as a whole) and a mode it changes itself; a Codex turn that refuses its settings (its instruction is dropped, and the launch keeps them);
- what a Claude process acknowledges: which instructions written to each run it hasn't acknowledged (a claim writes one in a step), and the answer to a settings change folded into the start of a queued process (a change with no process is stored, and the next process starts with it);
- of the daemon's Claude processes: the time a process takes to start once it can (its start and its first wait are one step), its stream beyond the reports above, and of what a process being let go of still sends, all but the end of its turn; the grace before it is killed (it exits at some time); background tasks and subagents: what one asks for between turns, shown as a turn that awaits approval and is over once that is answered, is `preToolUse`, `permissionRequest`, the decision and `finishTurn` with nothing between the last two, and a request that stays open as a turn ends is an expired one and a new one here; questions and plan approvals, which are approvals here; Claude Code's session records, the watcher's interval and pids (the model has whether a terminal at the Mac has the conversation open, which the watcher and the check before a start read at once, so a terminal that opens it between that check and the start isn't modeled); a turn that runs at the Mac and in the daemon at once; what a leftover from a killed daemon still does beyond keeping the conversation (its exit on its own, which the leftover step finds as gone), what it started (only the leftover's own process is signalled, never a group, and it counts as gone once no process has its pid and start time; what it started that outlived it is left alone), and the watcher's interval in checking one the driver couldn't end; the conversation cleared (`/clear`), which is `rcOffPc`;
- local (non-device) clients;
- ids bound to their owner (the model has one owner).

Time is a logical clock; timeouts are actions that may happen at any time.

**Bounds.** A run has at most 12 commands, 2 restarts and a clock of 20 ticks. There are:

- 2 sessions, made by launches;
- 3 launches (`maxLaunched` = 2);
- a queue limit of 2;
- 3 devices (`d1` and `d2` paired, `d2` revocable, `dx` a stranger who can only try sealed messages);
- settings 0 to 2.

**Random runs.** So that random runs reach deeper states, a device sends commands up to date with what it saw half the time (otherwise with fields out of date, left out or wrong), and names a session with rc on and a launch in progress when there is one (for a `launch.start`, a session that isn't on, and until something was launched only a `launch.start`); the steps that end or interrupt a turn are a group of their own. The agent of a `launch.start`, the settings of a `launch.settings` and the `interrupt` of a `session.release` reuse choices the device makes anyway (`allow`, which only `approval.decide` reads, and how far its clock moves): choices of their own make the runs several times slower.

From `init` a run seldom gets to a launched session and then through a release, the Mac or a settings change. `initLaunched` starts there instead: `d1` launched a Claude Code session on `s1`, which the daemon runs, and a Codex session on `s2`, both bound, rc on in epoch 1, and their prompts delivered; the Claude session's first turn runs, and the Codex session's is over, the daemon's client of its thread waiting. `stepLaunched` is `step` with the steps of settings changes, `launch.settings`, `session.release`, End, instructions, stops and decisions over the channel, approvals and the turns no device starts, the daemon's processes starting, exiting and going idle, the Mac opening and closing the conversation and the daemon seeing it, the offer of an instruction and the wait again after a failed claim (the claim itself is not made more likely, so that more comes between an offer and its claim), the leftover step, and the steps that take a turn or a settings change on, made more likely.

## Invariants

Each invariant 03 lists is a `val` of the same name. The others, below the table's line, are those of launched sessions ([02-agent-adapters](../spec/02-agent-adapters.md#where-a-claude-code-conversation-is), [Settings](../spec/02-agent-adapters.md#settings)). `allInvariants` is the conjunction of them all.

| Invariant | As modeled |
| --- | --- |
| `atMostOnceEffect` | No `command_id` has more than one effect |
| `onlyPairedDevices` | Every effect came from a device paired and not revoked when the daemon handled it |
| `toolsRequireAuthorizedApproval` | The daemon answers allow only for an allow from a paired device that wasn't revoked, a terminal's answer counts only for a request of a Codex launch, and a tool runs only if the answer the agent took, one of these two, allows it |
| `awaitingIffPending` | An active session is `AwaitingApproval` exactly when its latest approval is pending; only the latest approval of an active session is ever pending, and only for its current turn |
| `singleDecision` | The daemon answers an approval once at most and settles its state once; a device's decision that stands is what the agent did (its tool was let run, or not), and one shown as answered at the PC took a terminal's answer |
| `decisionsSettled` | A device's decision that isn't final is of a session with rc on, and of the turn that runs |
| `promptsNotDuplicated` | No instruction is queued twice or delivered twice, or is in two places in the queues |
| `queueCurrentEpoch` | Every queued instruction is in its session's queue, and every queue entry belongs to an active session with rc on, in its current epoch |
| `noQueuedAfterStop` | Nothing queued (from any device) when a stop took effect is still queued; no instruction is queued that came over the channel the stop came over, in the same epoch, and was sent before it; and no instruction let in while the stop's window was open is one the stopping device sent earlier by its clock, however it arrived |
| `revokedLeavesNothingQueued` | A revoked device has no queued instruction and no starting launch |
| `closedSessionsInert` | A closed (or purged) session has rc off, nothing queued or waiting, no pending approval and no turn; one that is rc off has no turn but one stopping; a stopping session has no pending approval and waits for no instruction |
| `pendingOnlyWhileOn` | A pending approval, which is open on devices, is in an active session with rc on |
| `launchLimit` | No launch started while `maxLaunched` launches counted |
| `launchedPromptOnlyWhenBound` | A launch's prompt is held while the launch is starting, and queued or delivered only in the session it was bound to |
| `connectedOnlyByLaunch` | An active session with rc on is bound to a launch that a paired device asked for |
| **Launched sessions** | |
| `boundConnected` | While a launch of either agent is bound, it is its session's only one, and the session is active with rc on, in the epoch it was bound in |
| `releasedInert` | A Claude conversation the daemon let go of, open at the Mac, or held by a leftover, has no turn, approval or stop, nothing queued, no process waiting for an instruction and no settings change waiting for an answer; nothing is queued but what waits for the Mac to close it, or for a hand-off to a terminal to end |
| `freeHasNoProcess` | A Claude launch held `Released` (shown so, with the command for the Mac, once looked at since a restart), bound or not, has no process of its own that runs, is still to start or is left from before a restart; a bound one has no process of the daemon's for the conversation at all. One held `Mac` has no process of the daemon's that runs or is still to start, and no leftover the driver is still to deal with (one it couldn't end may be the process at the Mac). `Leftover` isn't free |
| `leftoverHeld` | A Claude launch held `Leftover` has a leftover of its conversation that the driver couldn't end, and no process of the daemon's runs, is still to start or is asked for |
| `leftoverBeforeStart` | No process of a conversation runs while a leftover of it isn't known to be gone, none is asked for (no run, none starting, none held `Daemon`) while the driver's step is due, a conversation has one leftover at most, and the step is due only for a leftover |
| `macCommandOnlyWhenReleased` | Devices are told the conversation is free (a release's `released` result), and see the command for the Mac (the session's attach hint while it shows `released`), only while it is `Released` with no process of the daemon's and the daemon has looked at it since its last restart and last saw nothing open there; when they are told, no other process has it open either: never while it is open at the Mac already, held by a leftover, or not looked at since a restart |
| `knownWriterNotReleased` | A conversation is shown `Released` (its launch, bound or ended, while the session shows it, held `Released` and looked at since the restart) only if the daemon has read its session records since its last restart and didn't see it open at the Mac the last time it looked |
| `releasingEnds` | A Claude launch being let go of, bound or not, has a process that will end it (its latest runs, is still to start, or is a leftover still to be ended), and a bound one takes nothing meanwhile: nothing queued (but instructions waiting for the leftover step, for the Mac it goes to, or for a hand-off to end) or waiting, nothing to let go of after a turn, no settings change waiting, no approval, and no turn but one stopping |
| `lettingGoOnlyMidTurn` | `macOpen` and `releaseAfterTurn` are set only while the daemon's current process runs a turn (which takes no instruction), or its driver is still to claim an offer or to wait again after a failed claim; a session with `releaseAfterTurn` has nothing queued |
| `daemonIdleWaits` | The daemon's running process, idle, waits for the next instruction, so what is queued for it is delivered without a wake: it is never left without a waiter, but while its driver, whose claim failed, is still to wait again |
| `handedAlone` | While the agent `denrei resume` runs for a hand-off kept for its process is up (`handTerm` 2 or 3: its session record written or not), no process of the daemon's runs the conversation; for a hand-off asked for since the last restart ([Q25](../open-questions.md#q25-a-hand-off-to-a-terminal-across-a-daemon-restart)) |
| `noTurnAtMac` | No instruction is delivered to the daemon's process while `macOpen` (the conversation seen open at the Mac during a turn or an offer) |
| `endedStopEnds` | An active session that is rc off with its turn stopping, which `session.close` refuses, has something that ends the stop: a Codex thread, a process of the daemon's that runs, or a leftover the driver is still to deal with |
| `endingStaysBound` | A Codex launch being ended is bound, its session active with rc on, and nothing is queued for it |
| `settingsRollback` | A Claude launch whose process runs shows the settings the process took last, except while changes are not yet answered (a Codex launch shows those its next turn names) |

`onlyPairedDevices` and `toolsRequireAuthorizedApproval` take a paired device to be one the user paired.

- **Pairing.** The first holds against the user's own programs only in a daemon signed with a team identifier, which takes pairing only from the Mac app ([06-security](../spec/06-security.md#control-socket)). In a build without that check any process of the user can pair a device, which then counts as paired here.
- **Local clients.** A build with the `dev-client` feature also takes commands, approval decisions included, from local clients, which the model leaves out.
- **The database.** A process of the user that writes a device into the data directory's database itself, which no build's check stops, isn't modeled.

Some invariants hold by construction in the model as much as by the transitions, and the checks say less about them: `atMostOnceEffect` (results are looked up before anything else), `onlyPairedDevices` (the check comes first in `process`) and `launchLimit` (the count is taken where the launch starts). They are still checked, so a later change to the model that breaks them shows. That nothing is delivered while the Mac has a conversation follows from `releasedInert` and `lettingGoOnlyMidTurn` (`deliver` and `ownedOffer` need a waiting process), and both check it too; an instruction offered before the watcher saw the conversation open at the Mac isn't claimed (`noTurnAtMac`), and the process goes to the Mac as its driver waits again. That no process starts while a terminal at the Mac has the conversation open, with its record written, holds by construction (`ownedStarts` reads it), and so does one process of a conversation at a time (`live` holds one). `handedAlone` is the case the records can't show: a terminal's agent that hasn't written its record yet.

Results: `quint test lifecycle_test.qnt` passes its 178 scenarios. The four simulations above found no violation of `allInvariants`, in 4 to 10 minutes each on a loaded machine:

- From `init`, 10,000 random runs of 25 steps. A launch bound in 2,073 of them, a resume bound in 1 and a launch's prompt was delivered in 99; the launch limit was reached in 217, a Claude process ended by itself in 93, and the Mac handed a conversation to a terminal in 1,253.
- From `initLaunched` with `step`, 10,000 random runs of 40 steps. A stop took effect in 100, a conversation was resumed in 193 and a session made again after a purge in 148, and a killed daemon left a process in 2,255. An instruction refused as `stopped` and one with the same send time as a stop weren't reached (`sealedStopOvertakesReplyTest` and `sameSendTimeTest` take them). `reachDeliveredFromRevoked`, an instruction delivered after its device was revoked, should never be, and wasn't.
- From `initLaunched` with `stepLaunched`, 20,000 random runs of 40 steps.
  - The daemon let go of an idle conversation in 776 and `session.release` let go of one in 283; a conversation was opened at the Mac in 101, an instruction waited for the Mac in 331 and started the daemon's process once it was closed there in 656, a Claude process ended by itself in 4,228, and a killed daemon left one in 3,036.
  - The Mac handed a conversation to a terminal in 15,467, the terminal's agent wrote its record in 629 and ended the hand-off with it in 16, an instruction waited for a hand-off in 1,455 and started the daemon's process once it ended in 593, and a start checked right before didn't happen in 243.
  - Claude took settings mid-turn in 102 and refused them in 62. A Codex launch showed settings its next turn was still to take in 1,535, and a Codex turn took new settings in 14. A Codex launch was being ended in 2,389, its End was confirmed in 822 and failed in 781.
  - A claim failed in 12, and its driver waited again in 5. The driver found a conversation open at the Mac right before a write in 1; one the watcher saw open there since the offer (`reachClaimAtMac`) and a process that had missed what was said at the Mac (`reachMissed`) weren't reached, and the tests take both.
- From `initAsking` with `stepAsking`, 40,000 random runs of 20 steps. A device allowed an approval in 2,021, and the tool ran by that in 591; it ran by a terminal's allow in 2,926, in 747 of them after the approval had expired on devices; a terminal denied one in 10,341. A device's decision was corrected to one at the PC in 62, and expired unsettled in 1,920.

## Findings

- **Sealed messages and stops (settled in 03 and 05).** A sealed reply and a sealed stop can arrive the other way round, since the relay keeps no order. Deciding "sent before a stop" by channel order only would queue the reply, sent first, after the stop. The daemon refuses it as `stopped` by the device's send time (`sealedStopOvertakesReplyTest`), while the stop's window is open (`stopWindowTest`, `stopWindowRestartTest`). Equal send times can't be told apart: a reply and a stop with the same `sent_at` are not "before" each other (`reachSameTimeOvertake`).
- **Revocation and work already accepted (settled in 03 and 06).** Revoking a device discards its queued instructions and cancels its starting launches (`revokeTest`).
- **Two settings changes in flight (settled in 02).** A Claude process answers the changes sent to it in order. Putting the settings back to those before the refused change is wrong: with a second change sent before the first is refused, that shows the first change's previous settings, and once the second is taken the launch shows settings the process doesn't run with, breaking `settingsRollback` (`claudeSettingsRefusedLiterallyTest`). 02 and the model put back the settings the process runs with after a refusal, unless a later change is still to be answered (`claudeSettingsTwiceTest`).
- **Ending a conversation open at the Mac (settled in 03).** rc off or End while a terminal at the Mac has the conversation open ends the launch with no process of the daemon's to let go of. Making the conversation `Released` then shows it free, and gives devices the command for the Mac, while the terminal still writes it: that breaks `knownWriterNotReleased`. 03 and the model keep it `Mac` until the watcher sees it closed, and the watcher follows an ended launch while its session shows it (`claudeEndAtMacTest`). For the same reason a process let go of goes to the Mac whenever the conversation was opened there meanwhile, whatever it was let go of for (`releaseInterruptAtMacTest`, `claudeEndMacOpenTest`).
- **What a restart forgets of the terminal (settled in 03).** A conversation open at the Mac, or let go of with the terminal opened since, is `Released` after a restart. Shown so at once, devices see it free, with the command for the Mac, while a terminal may still write it. Forgetting `seenOpen` at the restart would let `knownWriterNotReleased` hold without saying anything there; with `seenOpen` kept, showing `released` before the watcher has looked breaks it and `macCommandOnlyWhenReleased`. 03 and the model show such a conversation `releasing`, and answer a release so, until the watcher has looked or a process of it has started (`restartWhileReleasingToMacScanTest`, `restartReleaseBeforeScanTest`, `restartReleaseBeforeScanAtMacTest`, `restartOpenAtStartTest`).
- **Showing `released` between looks (settled in 02 and 03).** The watcher looks at intervals, so a terminal can open the conversation after its last look. Showing it `released` when a process let go of exits, when the leftover step settles, or when a release is answered, on what the watcher last saw, tells devices it is free while that terminal writes it: that breaks `macCommandOnlyWhenReleased`. The daemon reads the session records at each of those points, and records it can't read keep the conversation `releasing` (`claudeReleaseExitFoundOpenTest`, `claudeReleaseAgainFoundOpenTest`, `claudeReleaseAgainUnreadableTest`, `killedRestartFoundOpenTest`, `killedRestartUnreadableTest`).
- **Instructions while a leftover is dealt with (settled in 03).** After a killed daemon's restart, a process for a conversation whose leftover the driver is still to deal with can't start until the leftover is dealt with, and the leftover may stay. An instruction meanwhile is queued and asks for no process; once the leftover is dealt with, it starts one if the conversation is free and is dropped if the leftover stays or the Mac has the conversation (`killedRestartInstructionTest`, `killedRestartInstructionStaysTest`, `killedRestartInstructionMacTest`).

## Modeling decisions

- After a restart the model keeps `Stopping` for a stop in flight on a Codex thread, and its turn as the daemon last saw it, since the thread runs on in the app-server. A Claude session is idle, since its process ended with the old daemon.
- The device's own clock may move forward, stay put or be set back between two of its commands. Its readings are compared only with each other, for `stopped`. A clock set back after a stop makes the daemon refuse instructions sent after it, for the stop's window; one set back between a reply and a later stop lets the reply through, since by send time it isn't before the stop.
- Whether a stop's window is open is ghost state (`windows`), apart from what the daemon keeps, so `noQueuedAfterStop` also catches a daemon that forgets a stop.
- The stops recorded for `stopped` belong to the session: a purge deletes them with it, and a session made again with the id starts without any.
- Giving an instruction to a Codex thread is one step: a revocation comes before it (the instruction is discarded) or after it (it was delivered, and stands). To the daemon's process it is two, the offer and the claim, as the daemon's driver takes them.
- A delivered instruction is `Delivered` when the driver takes it; a later report of its turn marks it seen, and one nothing has shown becomes `Unknown` as the next turn starts at the PC, as a launch opens the session again, as it closes, at a restart, or when the daemon's process goes with its turn. It is never delivered again.
- A reply (`after_seq`) still queued when a turn starts at the PC is discarded, as 05 says.
- A Claude process starts and waits for an instruction in one step, once the one before it has exited. Its exit is a step of its own, which may come at any time while it runs; the exit of a process that ended with the daemon is the restart, and that of a leftover is the leftover step.
- A failed claim drops the waiter only if it is still the current process's; the driver of a process let go of meanwhile waits for nothing.
- rc off ends the session's launch. What its process still reports (the end of the interrupted turn) is taken as before.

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
