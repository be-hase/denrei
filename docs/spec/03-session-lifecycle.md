# 03. Session lifecycle

Related ADRs: [0024](../adr/0024-the-daemon-runs-device-sessions.md), [0025](../adr/0025-no-agent-plugins.md)

Formal model: [docs/model/lifecycle.qnt](../model/lifecycle.qnt) (how to run it, and what it leaves out: [docs/model/README.md](../model/README.md)). The state and action names below match the model.

A session is one agent conversation that a device started or resumed, which the daemon runs on the host. While the daemon runs it, it is *rc on*: mirrored to devices, which can steer it. Ended, it is *rc off*. Hook names here (`Stop`, `PermissionRequest`, `PreToolUse`) are the events the daemon makes of what the agents report ([02-agent-adapters](02-agent-adapters.md#claude-code)).

## Settings

The lifecycle's deadlines and limits are configuration items ([08-setup-and-operations](08-setup-and-operations.md#configuration)). This document and the model call them by the names in the first column.

| Name | Configuration key | Default | Range | Meaning |
| --- | --- | --- | --- | --- |
| `approvalWait` | `attach.approval_wait` | 7 days | 10 s to 7 days | How long devices can answer an approval in a turn started at the PC (on a Codex thread a terminal shares) |
| `stopWait` | `attach.stop_wait` | 7 days | 10 s to 7 days | How long devices can answer an approval in a turn started from a device |
| `offSessionCloseAfter` | `attach.off_session_close_after` | 7 days | 1 hour to 365 days | How long an ended session (rc off, idle) stays listed before it is closed, from its end on |
| `closedSessionRetention` | `attach.closed_session_retention` | 7 days | 1 hour to 365 days | How long a closed session is kept before it is purged |
| `allowUnsafeModes` | `attach.allow_unsafe_modes` | false | | Lets sessions run in unsafe modes ([06-security](06-security.md#unsafe-modes)) |
| `queueLimit` | `limits.queue_limit` | 5 | 1 to 50 (clamped) | Instructions queued per session |
| `staleThreshold` | `limits.stale_threshold` | 10 min | 10 s to 7 days | How old a device command may be when it arrives |
| `maxLaunched` | `limits.max_launched` | 20 | 1 to 50 | Launches that may count at once ([02-agent-adapters](02-agent-adapters.md#limits)) |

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
  - The other reasons to refuse an instruction (stale, the epoch, the event a reply answers) are checked first.
  - Instructions from other devices are ordered by arrival. Their clocks say nothing about this one's, and a skewed clock would otherwise refuse an instruction sent after the stop.

## States

### Session

| State | Model | Meaning |
| --- | --- | --- |
| (none) | `NoSession` | Denrei has no session of this conversation |
| Active, rc on | `Active`, `rc = true` | Mirrored to devices. Instructions, approvals and stops from devices are accepted |
| Active, rc off | `Active`, `rc = false` | Ended. History is kept, and a launch that resumes the conversation goes on in the same place on devices |
| Closed | `Closed` | A device took it off the list (`session.close`), or it was ended and idle for too long. A launch that resumes its conversation opens it again |

Only a launch turns rc on, for the session it is bound to, and each rc on starts a new **epoch** (`rc_epoch`). Instructions, approval decisions, stops and `session.rc_off` created on a device before the current epoch began are rejected (`old_epoch`).

A session that is rc on takes commands as soon as the daemon has started, and is `synced`, which devices are told. That doesn't mean that its turn is known. A Claude Code process ended with the old daemon, so the session is idle. A Codex thread may run the turn the session shows, another one or none, and the daemon learns which, and whose it is, only once it has opened the thread again and read it ([Daemon restart](#daemon-restart)). Until then the session shows the turn it had. Instructions are queued, and a stop waits: it is sent once that turn is known to run still, is dropped if it is over, and fails if the daemon can't tell ([02-agent-adapters](02-agent-adapters.md#codex-1)). One that went rc off before a restart is again once what was left of its process is dealt with.

### Turn (at most one per session)

| State | Model | Meaning |
| --- | --- | --- |
| Idle | `Idle` | Waiting for input |
| Running | `Running` | The agent is working |
| AwaitingApproval | `AwaitingApproval` | The latest approval is pending |
| Stopping | `Stopping` | A stop was requested but not yet confirmed. All tool calls are denied |

Every new turn increments `turn_gen`. Events from an older generation, such as a late approval from a stopped turn, are ignored.

### Instruction (device → agent)

| State | Meaning |
| --- | --- |
| queued | Accepted. Waiting for the turn to end, in arrival order |
| sent | Claude Code: taken for the process, its write not yet confirmed. Codex: its `turn/start` sent; Codex's answer settles it ([02-agent-adapters](02-agent-adapters.md#codex-1)) |
| delivered | Claude Code: written to the process. Codex: Codex answered with the turn it runs in |
| unknown | Sent, but nothing showed that the agent received it ([Unknown deliveries](#unknown-deliveries)) |
| discarded | Dropped after acceptance: cancelled from a device, a stop, rc off, end, a daemon restart, a turn started at the PC before a reply was delivered, or the revocation of the device that sent it. The device is told why |
| rejected | Not accepted. The device is told why (below) |

Reasons an instruction is rejected:

| Code | Reason |
| --- | --- |
| `rc_off` | The session has ended (or is unknown: `no_session`) |
| `stale` | Older than `staleThreshold` |
| `old_epoch` | Sent before the current epoch began, or a reply (`epoch`, `after_seq`) to an earlier epoch |
| `bad_request` | A reply whose `after_seq` names no event of the session, or with only one of `epoch` and `after_seq`; more than 6 images, or one named twice |
| `newer_turn` | A reply to an event older than the latest turn started at the PC |
| `stopped` | Sent before a stop from the same sender that the daemon took first ([Ordering](#ordering-and-freshness)) |
| `empty` | No text and no attachments |
| `bad_attachment`, `limit` | An image that isn't a ready upload of the sender's, or is used by another session or a launch; or the session's images would exceed 256 MiB ([05-protocol](05-protocol.md#attachments)) |
| `queue_full` | `queueLimit` instructions are already queued |

A launch's prompt is not an instruction until the launch is bound: it is kept with the launch (the model calls it `Held`), and queued only once the launch is bound.

### Approval

| State | Meaning |
| --- | --- |
| pending | Waiting, open on devices. Only the latest approval of a session can be pending |
| allowed / denied | Decided on a device, or denied by a stop |
| at the PC | A terminal that has the Codex thread open answered first (`AtPc` in the model). Codex doesn't say whether it was allowed or denied, so the daemon doesn't know: it is stored as expired, decided by `pc`, and devices get the resolution `pc` ([05-protocol](05-protocol.md#approvalresolved)) |
| expired | Devices had no more time, the turn or the session ended, the connection to Codex was lost, or the daemon restarted; or a device decided, and it isn't known whether that counted, or the daemon withheld its allow on a Codex thread (the turn or the epoch it was for is over), for which devices get the resolution `handed_back` |

Devices can answer an approval for as long as it is pending (`device_open` is stored as 1 meanwhile), and never again after that. The daemon denies what expires unanswered, but for a request in a turn that a terminal began on a Codex thread: that one stays the terminal's to answer, and the tool can still run.

**One answer.** The agent takes the first answer it gets. A Claude Code process has no other client than the daemon, so a device's decision is final as the daemon gives it. A Codex thread's request goes to each of its clients, so a device's decision is shown as allowed or denied, but isn't final until the request's item ends, which tells which answer Codex took ([02-agent-adapters](02-agent-adapters.md#codex-1)):

- as the device decided: the decision stands (also when a terminal gave the same answer first);
- the other way: a terminal was first, and the approval is corrected to one answered at the PC;
- not told, or the turn, the connection or the daemon ended before: it is corrected to expired. The tool may have run.

A stop's denial stays shown as the stop's, also when a terminal allowed the request first.

### Launch

| State | Meaning |
| --- | --- |
| starting | Asked for by a paired device and started; not bound yet. Counts toward `maxLaunched` |
| bound | The session exists, rc on: for Claude Code at once, as the launch starts; for Codex once Codex has started its new thread, or at once for a thread it resumes. Counts toward `maxLaunched` while the session is active with rc on |
| failed | Not started (Codex can't be reached, is too old, or refuses the thread), refused at binding (unsafe mode, or a Codex sandbox Denrei doesn't know), or `starting` across a daemon restart |
| cancelled | Ended from a device before binding; or `starting` when its device was revoked |
| ended | Ended from a device or with `denrei end` after binding, its conversation was cleared (Claude Code), its thread can't be opened again because no turn ran in it (Codex, after a lost connection or a restart), its session was purged, or (Claude Code) it ran as a background session the daemon doesn't run |

A bound Claude launch is also **held** in one place ([02-agent-adapters](02-agent-adapters.md#where-a-claude-code-conversation-is)):

| Held | Meaning |
| --- | --- |
| daemon | The daemon's process runs the conversation. Instructions are delivered between its turns |
| releasing | The daemon let go of its process, ended its launch, or found a process of it left from before a restart, and that process hasn't exited yet. The conversation isn't free: there is no attach hint, and an ended launch's conversation can't be resumed. An instruction is queued and starts a new process once that one has exited |
| released | No process runs it. An instruction starts one (`--resume`) and is its first input, but while the conversation is kept for a terminal it is handed to (`resume.release`, [02-agent-adapters](02-agent-adapters.md#opening-them-at-the-mac)), when it waits in the queue until the hand-off ends. So it does while held `releasing` during a hand-off |
| mac | A process at the Mac has it: a terminal, another program, or the Claude desktop app while it answers or has work of its own under way; an idle one of the app's holds nothing ([02-agent-adapters](02-agent-adapters.md#who-has-it-at-the-mac)). Instructions and `/compact` are queued (`queued_at_mac`) and wait until that is over, and there is no attach hint: opening it again would fork it. Meanwhile the daemon follows the conversation's transcript and shows its turns on devices as the PC's ([02-agent-adapters](02-agent-adapters.md#mirroring)). Over, what waited starts the daemon's process. The attach hint is given only while held `released` |
| leftover | A process the daemon ran before a restart may still have the conversation open: the daemon couldn't end it, or couldn't tell it is that process. Its pid and start time stay stored, so the conversation stays held: there is no attach hint, instructions and `/compact` are refused (`busy`, `leftover_running`), `session.release` answers `leftover` with no command, End leaves it so, a resume is refused, and no process of the daemon's starts for it. The watcher looks the process up again every 2 seconds, and once it is gone the conversation is `released` |

A launch held `daemon` may also be letting go after the turn under way: `session.release` asked for it, or the conversation was opened at the Mac. The process goes when the turn ends, for the Mac only if the conversation is open there still: Claude Code's session records are read again then. Instructions meanwhile are refused (`busy`) after a `session.release`, and queued until the conversation is closed at the Mac when it was opened there.

#### Shown free

Before a Claude launch is shown `released`, the daemon reads Claude Code's session records ([02-agent-adapters](02-agent-adapters.md#where-a-claude-code-conversation-is)): when its process exits (let go of, or ending by itself), when a leftover is dealt with, and when it answers `session.release` for a conversation held `released`. Another process has the conversation open: held `mac`, with no attach hint. The records can't be read: shown `releasing`, with no attach hint, until the watcher's next look has read them. Otherwise: `released`, with the attach hint. No notice says the conversation is free: devices see the session's `launch.held`.

A bound Codex launch is connected to its thread on the resident app-server, or not: let go of after `release_after` idle with nothing running in it, or lost. The next instruction connects and resumes it ([02-agent-adapters](02-agent-adapters.md#codex-1)).

## Transitions

| Transition | Model | From | Effect |
| --- | --- | --- | --- |
| rc off | `rcOffPc`, `handle(RcOff)` | PC / device | `denrei end` (`rcOffPc`), or an older app's `session.rc_off`. Discard queued instructions (tell devices), close approvals on devices, emit `session.disconnected`. The session's launch ends, a turn under way is interrupted, and its process or thread is let go of, as End does; a Codex session goes rc off only once what it runs has ended, as with End |
| Instruction | `handle(Prompt)` | device | Accepted if rc is on, the command is fresh, belongs to the current epoch, wasn't sent before a stop the same device sent and the daemon took ([Ordering](#ordering-and-freshness)), and fits the queue (`queueLimit`). Otherwise rejected with a reason ([Instruction](#instruction-device--agent)) |
| Instruction cancelled | `cancelPrompt` | device | `prompt.cancel`: an instruction still queued is discarded, whichever device sent it, and the others move up. The turn goes on. One being handed over isn't delivered; one already taken stands |
| Stop | `handle(Stop)` | device | If a turn is running or awaiting approval, it becomes Stopping, and a pending approval still open on devices is answered deny (on a Codex thread the daemon runs, once the interrupt is sent: a stop the driver doesn't send, for a turn whose owner isn't settled, fails and leaves the approval open, [02](02-agent-adapters.md#codex-1)). Queued instructions are discarded. What runs in the background goes on, but for the command the turn waits for ([02](02-agent-adapters.md#background-tasks-on-a-device)), and an approval a background subagent asks for stays open ([below](#a-background-subagents-work)). A stop while the turn is already stopping changes nothing, so instructions queued after the first stop stay. Every stop that gets this far, the ones that change nothing included, records its `sent_at` for its sender ([Ordering](#ordering-and-freshness)). A stop naming a turn that has already ended (`gen`) records nothing, since it takes nothing back |
| Approval requested | `permissionRequest` | PC | `PermissionRequest` while rc is on: approval #n, AwaitingApproval. A request devices can't show in full (its input too large), or one beyond the 32 that may wait on devices per session, gets no number, and devices get a notice that it was denied, and why (`approval.denied`). It is denied, but in a turn a terminal started on a Codex thread the daemon sends no answer, and the terminal can still answer it |
| Approval decision | `handle(Decide)` | device | Applied only to the latest approval while `pending` and `device_open`. The agent takes the first answer, a device's or a terminal's ([Approval](#approval)). An allow goes through only if the daemon's last check right before it passes (the files of an edit are as they were shown; for Codex, the same turn still runs and isn't stopping). Otherwise the request closes, and the turn goes on |
| Approval closed on devices | `approvalDeviceClose` | daemon | Timeout (`approvalWait` for PC-started turns, `stopWait` for device-started turns), rc off, a request the agent took back, or a lost connection to Codex. A Claude Code process is answered deny. Codex is answered decline in a turn of the daemon's, and nothing in one a terminal began, which that terminal can still answer |
| Answered at the PC | `terminalAnswers` | PC | A terminal that has the Codex thread open answers first. A pending approval closes on devices as answered at the PC, once Codex says the request is resolved. One that a device decided meanwhile waits for its item's end (below), and for one already expired nothing changes on devices |
| Request's item ends | `itemEnds` | agent | The tool ran or was declined, by the answer the agent took. On a Codex thread this settles a device's decision: it stands, was made at the PC, or isn't known to have counted, which expires it ([Approval](#approval)) |
| Turn starts at the PC | `localTurnStart` | PC | A terminal starts a turn on a Codex thread the daemon has open (`UserPromptSubmit`). Queued instructions are kept, except replies (`after_seq`) to what came before, which are discarded. The wait for an instruction ends, and one offered in it isn't claimed. An approval of the turn before expires, and a stop still to be confirmed counts as confirmed. A prompt with the marker of a launch or a wake of Denrei up to 0.1.4 (`[denrei …]`) starts no turn |
| Claude Code's own turn | `localTurnStart` | agent | Claude Code begins a turn by itself between turns ([below](#a-background-subagents-work)), or a tool call, a request or an end comes of a turn that nothing showed. A turn starts as at the PC; one Claude Code says it begins is of the latest turn's origin. Queued instructions are kept, except replies (`after_seq`) to what came before |
| Turn starts from a device | `deliver`, `ownedOffer`, `ownedClaim`, `ownedRewait` | daemon | The head of the queue is delivered to the session's process or thread between its turns. Only while rc is on. To the process in two steps: the driver is offered the head of the queue (`ownedOffer`; the process counts as busy) and claims it (`ownedClaim`). A stop, or anything else that discards the queue, between the two makes the claim fail and drops the waiter; the driver then waits again (`ownedRewait`), only for the current, started, idle process with no waiter. So does a claim once the conversation was opened at the Mac since the offer, which leaves the instruction queued. Before the claim the driver looks at the Mac ([02-agent-adapters](02-agent-adapters.md#both-at-once)): something there has the conversation, the process goes and the instruction waits, held `mac`; something was said there that the process doesn't know (`missed`), the process is replaced by one that does, which takes the instruction. One that was to go after its turn (opened at the Mac, or released while the offer stood) goes then instead |
| Turn ends | `finishTurn` | agent | `Stop`. An approval the turn still waited for expires, and so does a decision that isn't settled |
| Stop confirmed | `stopConfirmed` | agent | `Stop` while Stopping |
| Launch | `handle(LaunchStart)` | device | Accepted only from a paired device (or a local client when `[launch] dev_local_clients = true`), for a candidate directory, fresh (`staleThreshold`), and while fewer than `maxLaunched` launches count. The launch is `starting`; its prompt is kept with it, not queued. A launch that resumes a conversation is refused while the conversation's session is rc on, a launch of it is starting or bound, any launch of it (one cancelled before it bound included) hasn't finished stopping what it started, or the agent may be running it ([02-agent-adapters](02-agent-adapters.md#resuming-a-conversation)) |
| Bind | `launchBind`, `handle(LaunchStart)` | agent / daemon | Codex: once Codex has started the new thread of a `starting` launch (`launchBind`), or at once for a thread it resumes; the session (`codex:<thread id>`) is created rc on. Claude: at once, as the launch starts (`handle(LaunchStart)`): the session (`claude:<id>`, the id the daemon chose or the resumed conversation's) is created rc on, held `daemon`. A launch that resumes a conversation binds only to that conversation's session; a session the daemon has of it (closed, or rc off with no launch of it starting or bound) is opened again instead: the same id and history, a new epoch, instructions of unknown delivery reported. The launch's prompt is then queued |
| Launch fails | `launchFail` | daemon | Codex: the thread didn't start (Codex can't be reached, is too old, its answer an error, Git's error for a worktree), or an unsafe mode at binding |
| Settings change | `handle(Settings)`, `ownedSettingsTaken`, `ownedSettingsRefused` | device / agent | `launch.settings` for a bound launch ([02-agent-adapters](02-agent-adapters.md#settings)). Claude: at any time, applied in place to the process (or stored for the next one); a setting Claude Code refuses goes back (`ownedSettingsRefused`) to the settings the process runs with, when no other change waits for its answer. Codex: at any time; the settings go with the next turn the daemon starts |
| Compact | `handle(Prompt)` | device | `session.command` `compact` for a bound launch: queued as the instruction `/compact …` and taken on the terms of one. Claude: run by the process as typed. Codex: `thread/compact/start` on the thread, in turn with the instructions ([02-agent-adapters](02-agent-adapters.md#commands-the-daemon-runs)) |
| Claude process starts | `handle(Prompt)`, `ownedObserves`, `ownedStarts` | daemon | An instruction queued for a launched Claude session held `released` or `releasing`, and not kept for a terminal it is handed to: the process is asked for, held `daemon`. Its driver first does what comes before the start (`ownedObserves`: the catch-up of what was written at the Mac), then checks right before the start that it is still to start (the launch's latest run, held `daemon`, no hand-off); not, it doesn't start, and the conversation goes where it was to go. Then the daemon reads Claude Code's session records again, and if no other process has the conversation open (and none can't be read), starts the process with `--resume` (once a process being let go of has exited, and once no process left from before a restart is still to be dealt with), held `daemon`, and the instruction is its first input. Open elsewhere: held `mac`, and the queue waits until it is closed there |
| Handed to a terminal | `handOff`, `handedStarts`, `handedRegisters`, `handedExits`, `handoffEnds`, `handoffTaken` | Mac | `resume.release`: as `session.release`, but during a turn only with an interrupt that names the turn under way. What runs in the background counts as a turn here. What is queued stays. Let go of, or being let go of, the conversation is kept for the hand-off: no process starts, and instructions and `/compact` are queued. Kept while the process that asked for it (`denrei resume`, by its pid and start time, which the agent it runs in its place keeps) lives, until the watcher sees the conversation open in the record of that process or one under it (`handoffTaken`: then held `mac` as for any terminal); a record of another process doesn't end it; when that process can't be told, for a time (30 seconds after the conversation was free, 20 while its process still ends), which ends sooner when the watcher sees a process with the conversation open (`mac`). Over, what is queued starts a process as an instruction does, unless the conversation is open at the Mac. A daemon restart forgets hand-offs |
| Claude process let go | `ownedIdle`, `handle(Release)` | daemon / device | Held `daemon` and idle for `release_after` with no approval open (`ownedIdle`), or `session.release` (`handle(Release)`): at once when idle, after the turn under way, or at once with `interrupt`, which stops the turn. Held `releasing`; the session stays rc on. No notice tells devices: the session shows where the conversation is. When the conversation was opened at the Mac meanwhile, it goes to `mac` whatever the process was let go for. Held `releasing` already, what is queued is dropped. Held `released` already, the daemon reads Claude Code's session records first ([Shown free](#shown-free)): free, the answer gives the attach hint; open elsewhere, held `mac` and no command; unreadable, it answers `releasing`, with no command. Held `mac` or `leftover`, it gives no command |
| Claude process exits | `ownedExited` | agent | A process the daemon let go of has exited: held `released` ([Shown free](#shown-free)), or `mac` if the conversation was opened at the Mac meanwhile, and what is queued waits for it to be closed there. The exit of a process whose conversation has a newer one changes nothing, nor does that of an ended launch's process once its session was connected again (rc on, a new epoch) |
| Opened at the Mac | `macTerminal`, `macAnswers`, `macOpens`, `macCloses` | PC | A Claude Code process the daemon doesn't run has the conversation (an idle one of the desktop app's doesn't): held `daemon` and idle, the process goes at once; during a turn, the turn goes on and the process goes when it ends; held `releasing`, it shows `mac` once the process has exited; held `released`, it shows `mac`. Instructions are queued meanwhile, what was queued already stays queued (also during a hand-off to a terminal), and the daemon shows the Mac's turns on devices. When that process is gone (`macCloses`): `released`, and what is queued starts the daemon's process, which takes it in order (caught up first); gone before the daemon's turn ended, the daemon keeps its process |
| Closed at the Mac for a device | `takeOver`, `takesOverWhenIdle`, `terminalTurn` | device | `session.take_over`, or `launch.start` with `take_over`, of a conversation held `mac` that a terminal has ([02-agent-adapters](02-agent-adapters.md#closing-a-terminal-for-a-device)): the daemon ends Claude Code there, at once when it is idle or the device asks to stop what runs, else once it is idle. Closed, it goes on as when its user closes it (`macCloses`): `released`, and what is queued starts the daemon's process. Not closed, it stays `mac`, and devices are told why |
| Claude process ends | `ownedExited` | agent | The process ends by itself while held `daemon`: the turn is over, approvals expire (denied), a release asked for after the turn is done with, and the session is held `released` ([Shown free](#shown-free)) with the queue discarded, or `mac` if the conversation was opened at the Mac meanwhile, the queue waiting for it to be closed there; rc stays on. Every exit of a process forgets its pid and start time, also when the next process is already asked for A process the daemon let go of may still report, or end mid-turn, before the next one starts: its turn is over, and it waits for nothing |
| End | `handle(End)`, `codexEnds`, `codexEndFails`, `ownedExited` | device / agent | Launched sessions only: Stop, then rc off, then the agent's process is stopped. A `starting` launch is cancelled. Codex: the turn is stopping, what is queued is dropped, approvals close, and the launch is being ended: still bound, its session connected, taking no instruction. Once the turn, commands and subagents of the session are known to have ended (`codexEnds`), the session goes rc off, the launch ends, and the daemon unsubscribes from the thread, which stays in Codex's history; if that can't be told, or something that may be the Mac's is left (`codexEndFails`), the session goes on, devices get `launch.stop_failed`, and End can be asked again ([02](02-agent-adapters.md#codex-1)). Claude: the launch ends and its process is let go of (its input closed, a turn under way interrupted). Held `daemon`, the ended launch is held `releasing` (to `mac` if the conversation was opened at the Mac during the turn, else `released`); held `releasing`, `released`, `mac` or `leftover`, it stays so (`releasing` goes where it was going). The watcher follows an ended launch while its session still shows it: held `mac`, it is `released` once closed at the Mac, and held `released`, `mac` once opened there. A process still to start doesn't start. Once the process has exited (`ownedExited`), the launch is held where it was going, and the turn it was in is over if its session is still as the launch left it (rc off, same epoch) |
| Device revoked | `revoke` | Mac | Its instructions still queued in any session are discarded (reason: the device was revoked); one being handed over isn't delivered. Its `starting` launches are cancelled, and what they started is stopped. A terminal at the Mac that was to be closed for it stays open. Sessions it launched that are bound stay as they are, for the PC and other devices. Its sealed results still to be sent are dropped. All of this is stored in the revocation's transaction ([06-security](06-security.md#revocation)) |
| Device close | `handle(Close)` | device | `session.close` of a session that is rc off, with no launch of it `starting` or `bound` and no stop of Denrei's under way (of its turn, or of its launch's process): close it; a turn it still shows counts as ended. Nothing is stopped ([05-protocol](05-protocol.md#sessionclose)) |
| Idle close | `idleClose` | daemon (hourly) | rc off and idle for `offSessionCloseAfter`, with nothing queued: close it |
| Purge | `purge` | daemon (hourly) | Closed for `closedSessionRetention`: delete the session, its events, its recorded stops and its attachments (attachments also go 30 days after they were stored, [02](02-agent-adapters.md#attachments)). The session's counters are kept: a session made again starts its epoch, turn generation and approval numbers above the highest any purged session reached, so nothing a device kept from before (an approval it showed) matches it |
| Daemon restart | `restart`, `restartKilled` | daemon | [Daemon restart](#daemon-restart). Claude: no process is still to start. A launch, bound or ended, whose process's pid and start time were kept (it may have outlived a daemon that was killed) is held `releasing` (to `released`) until the leftover is dealt with, and so is a bound launch of the same conversation. One whose start time wasn't kept isn't signalled, and is held `released`. A bound launch's session stays rc on; a turn under way is over (`turn.stopped`). Each owned launch is not yet looked for: until the watcher has read the session records for it, or a process of it has started, a conversation let go of shows `releasing` with no attach hint, and `session.release` answers `releasing`. The watcher's first look applies what it sees (open at the Mac: `mac`; closed there, what waited starts a process) |
| Leftover dealt with | `leftoverDone` | daemon | Before any later action of the driver, so a start of the conversation waits for it. The process ended, or was found gone: each launch of the conversation held `releasing` with no process asked for since the restart goes where it was going (`released`, [Shown free](#shown-free)). Not ended, or not known to be that process: those launches are held `leftover`. A later look of the watcher that finds the process gone frees every launch of the conversation held `leftover` the same way. Either way, a turn still shown by a session that went rc off before the restart is over, and the session can be closed. An instruction that comes meanwhile is queued and starts no process. Once the leftover is dealt with: held `released`, a process starts for it; held `mac` (opened at the Mac meanwhile), it waits until it is closed there; held `leftover`, what is queued is dropped (`leftover_running`). A release meanwhile drops what is queued |

### A background subagent's work

In a Claude Code conversation the daemon runs, a background subagent works beside the turn: it goes on when the turn ends or is stopped, its tool calls start no turn, and a stop under way doesn't deny them. A call of its that runs as the turn ends has its `tool.finished` when its result comes; one still without a result as the subagent ends has one with `lost`. So has a call of a subagent the turn waited for, when the turn ends without its result.

What it asks for needs a turn to be shown in. While none runs, its request is shown as a turn that awaits approval, of the latest turn's origin and with a generation of its own. The process still waits for the next instruction, and one sent meanwhile is queued until the request is answered. Once nothing is asked, that turn is over, with no `Stop`, and a process that was to go after the turn goes. A Stop meanwhile has no turn to stop: it changes nothing, and what is asked and what is queued stay. A request made during a turn stays open as the turn ends, however it does, and is then shown the same way.

A turn Claude Code begins by itself, for what ended in the background or a schedule that is due, is a turn like any other: it shows as running from its `system`/`init`, can be stopped, and holds back what is sent until it ends.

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

## Notifications

The daemon tells a device's user when work stands still until they do something ([ADR-0034](../adr/0034-notifications-when-work-waits-for-the-user.md)); [04-transport](04-transport.md#notifications) has the way it goes.

| Reason | Event | It holds while | Sent to |
| --- | --- | --- | --- |
| `approval` | An approval of a launched session opens | That approval is open | Each device with `answer` on |
| `question` | A turn ends normally, having told the agent to have a question answered by the next instruction | No newer turn began, and nothing waits in the queue | Each device with `answer` on |
| `failed` | A turn ends by an error, or its process ends while the turn has no result, or a restart of the daemon cut it | As for `question` | Each device with `answer` on |
| `done` | A turn ends normally without such a question | As for `question` | Each device with `done` on |
| `undelivered` | An instruction the daemon took is discarded, or refused by the agent, and not by the user: a turn began at the Mac, the conversation is open in another program, the agent's process didn't start, the session ended by itself, the daemon restarted | Always | The device that sent it, with `answer` on, once for all of its instructions discarded together |

- **Whose turns.** They are for the turns of a device: one that its instruction started, and one that the agent began by itself after such a turn, for its background work or a schedule. The latter tells an `approval`, a `question` and `failed`, since work stands still there too, but not `done`: the turn before was told as done. A turn that began at the Mac or went on there, and one whose origin isn't known, tell nothing.
- **What the user did tells nothing.** A stop, an End, a session set `rc off`, a cancelled instruction and a revoked device don't. Neither does an outcome that isn't known ([Unknown deliveries](#unknown-deliveries)).
- **Waiting.** The daemon sends 3 s after the event, and only if it still holds then. It looks again before each further try.
- **What replaces what.** The notifications of a session's turns share one `replaces`, so a later one takes the place of an earlier one, an approval's included. Those of a session's discarded instructions share another.
- A restart of the daemon forgets the notifications that wait. It tells of what it did itself, once the daemon has started again: `undelivered` for the instructions it discarded, and `failed` for a turn of Claude Code's that ended with the daemon, unless it was being stopped or only showed what [a background subagent](#a-background-subagents-work) asked for. A turn of Codex's goes on without the daemon ([Daemon restart](#daemon-restart)).

## Unknown deliveries

An instruction is `delivered` once it is written to Claude Code's process, or once Codex answered with its turn. If the input closes first, the connection to Codex is lost before the answer, or the daemon restarts meanwhile, nobody knows whether the agent has it, and devices are told "this instruction may not have arrived" (`prompt.state` `unknown`). The daemon never redelivers it, so it is never run twice. The user can resend it.

## Daemon restart

The Claude Code processes the daemon runs end with it; Codex's threads go on on the resident app-server. Before accepting connections, the daemon:

1. Expires pending approvals: nothing waits for their decision any more. No session is `synced` until a step below settles it.
2. Keeps sessions that were stopping in Stopping, until step 4 or 5 or, for a Codex thread, the end of its turn settles them. One a daemon up to 0.1.4 left with `stop_requested` becomes Stopping too.
3. Discards queued instructions and tells devices why. A device shows each with what it said (`prompt.state` `text`), and can send it again.
4. Recovers launches, as below.
5. Ends the sessions of terminals and desktop apps: Denrei up to 0.1.4 followed them by the agents' hooks, and its database holds them (`Engine::end_attached_sessions`; the model leaves the step out). They are the sessions with no launch the daemon runs. One that was rc on goes rc off, with "it was started at the Mac, where Denrei doesn't drive it; close it there if it is still open, then resume the conversation to go on" (`started_at_mac`). Whatever turn or stop one still showed is over, and it is synced, since nothing reports what it does. The rest of the reply of a Claude Code turn under way, from where its mirroring stopped, is shown when the conversation is resumed ([02-agent-adapters](02-agent-adapters.md#mirroring), catching up). The agent at the Mac isn't touched. Its end counts from then, however long it was idle before, so it stays listed for `offSessionCloseAfter` as any ended session does, and its conversation can be resumed once it is closed there.

**Launches.**

- `starting` launches fail ("the Denrei daemon restarted"), with no automatic retry.
- A Claude launch the daemon ran, bound or ended, whose process's pid and start time it kept: the process may have outlived a daemon that was killed. The launch is held `releasing` until the process is dealt with, before any start of its conversation: one that still has the pid and start time is ended, alone (what it started is left as it is); then the launch is held `released` (`leftover` while it can't be ended or looked up). No owned launch is shown `released` (it is shown `releasing`, with no attach hint) until the watcher has looked for its conversation since the restart, or a process has started for it. One whose start time wasn't kept isn't signalled, and is held `released` at once. A bound launch's session stays rc on (the daemon knows no process runs it), a turn that was under way is over, and devices get a `turn.stopped` notice ("The turn was interrupted: the Denrei daemon restarted."), and a [notification](#notifications) if the turn was a device's and wasn't being stopped. A turn that only showed what a background subagent asked for is over without either: none was cut, and the `background.stopped` notice tells of the subagent ([02-agent-adapters](02-agent-adapters.md#where-a-claude-code-conversation-is)). The next instruction resumes the conversation. An ended launch's session, ended during a turn that nothing has shown to be over, is `stopping` until the process is dealt with, whether it is gone or held `leftover`: nothing reports the turn's end, so it is over then, and the session can be closed.
- A bound Codex launch the daemon runs: its thread stayed on the resident app-server, a turn under way included. Its session stays rc on. A session whose turn was under way is connected again at once, and the turn that runs is followed until it ends (the one it showed only if Codex names it by the id stored with the launch; another is a turn of its own, [02-agent-adapters](02-agent-adapters.md#codex-1)). So is a new thread no turn is known to have run in, since one may have run at the Mac while the daemon was stopped: one Codex resumes is followed as any, and one it can't open ("no rollout found") ends its launch and sets its session rc off ("the Codex thread had no turn yet, and Codex can't open it again; launch a new session"). So is any other session whose thread the daemon had open, since Codex ends the commands left running in a thread no client has open. One being ended goes on being ended. Others stay idle until their next instruction, which connects.
- A bound launch the daemon doesn't run ends, and its session is set rc off: a Claude background session started with `claude --bg` ("it ran as a background session, which Denrei doesn't drive; resume the conversation to go on"), or a Codex session run with `codex exec` ("it ran with codex exec, which Denrei doesn't drive; resume the conversation to go on"). Its process is left running, and nothing of it is left to stop. A `codex exec` may still write its thread without Codex's app-server knowing of it: one known by its stored pid and start time holds the thread, so a resume of it is refused (`busy`), until no process has that pid and start time (looked up right before each resume, and before its launch is pruned, which it isn't while it may run; one that can't be looked up still holds it). It is never signalled.
- A bound launch whose session is gone ends.

## Invariants (checked by the model)

| Invariant | Meaning |
| --- | --- |
| `atMostOnceEffect` | Retrying a device command never causes a second effect |
| `onlyPairedDevices` | Only commands from paired, non-revoked devices have effects |
| `toolsRequireAuthorizedApproval` | A tool run after an approval was allowed by a paired device, or, for a Codex thread's request only, at the PC |
| `awaitingIffPending` | AwaitingApproval ⇔ the latest approval is pending |
| `singleDecision` | An approval is decided once, even if both a device and the PC answer: the daemon answers it once at most, settles once what became of it, and a device's decision that stands is the one the agent carried out |
| `decisionsSettled` | A device's decision is settled with the turn it was made in at the latest |
| `promptsNotDuplicated` | No instruction is queued or delivered twice |
| `queueCurrentEpoch` | Queued instructions exist only while rc is on and belong to the current epoch |
| `noQueuedAfterStop` | After a stop, no instruction sent before it is still queued: by channel order, and for the stopping device's own instructions also by its send time, however they arrived, while the stop's window lasts (a reply with the same send time as the stop is not before it) |
| `revokedLeavesNothingQueued` | A revoked device has no queued instructions and no starting launches |
| `closedSessionsInert` | A closed session runs nothing, and one that is rc off only waits to stop |
| `pendingOnlyWhileOn` | An approval is pending, and so open on devices, only while rc is on |
| `launchLimit` | A launch never starts while `maxLaunched` launches count |
| `launchedPromptOnlyWhenBound` | The real prompt of a launch is delivered only after the launch is bound |
| `connectedOnlyByLaunch` | A session is connected only while a launch that a paired device asked for is bound to it |
| `boundConnected` | A bound launch has its session: active, rc on, and in the epoch it bound in |
| `releasedInert` | A conversation the daemon let go of, or open at the Mac, runs nothing in Denrei: no turn, approval, stop, waiting process or settings change waiting for an answer, and nothing queued but what waits for the Mac to close it, or for a hand-off to a terminal to end |
| `lettingGoOnlyMidTurn` | The daemon keeps a process it is to let go of (opened at the Mac, `session.release` after the turn) only during the turn under way (or until a failed claim's driver waits again), and nothing is queued for one it lets go of after the turn |
| `freeHasNoProcess` | A launch held `released` or `mac`, bound or ended, has no process of the daemon's, running, about to start, or left from before a restart; for a bound one, neither has its conversation |
| `leftoverBeforeStart` | No process of the daemon's runs a conversation while a process left of it from before a restart is still to be dealt with, and a conversation has at most one such leftover |
| `macCommandOnlyWhenReleased` | Devices are told a conversation is free (a release's `released`), and see the attach hint, only while it is held `released` with no process of the daemon's (running, still to start or left from before a restart), looked for since the last restart, and last seen closed at the Mac; when they are told, no other process has it open |
| `knownWriterNotReleased` | A conversation is shown `released` only if the daemon has read its session records since its last restart and didn't see it open at the Mac the last time it looked: neither its bound launch nor an ended one while the session shows it |
| `leftoverHeld` | A conversation held `leftover` has a process left from before a restart that the daemon couldn't end, and no process of the daemon's runs for it |
| `releasingEnds` | A launch held `releasing`, bound or ended, has its process still running or about to start, or a leftover still to be dealt with, so its end always comes; a bound one has nothing queued or waiting meanwhile (an instruction makes it `daemon` again), but what waits for the Mac it goes to, or for a hand-off to a terminal to end |
| `handedAlone` | While the agent that `denrei resume` runs for a hand-off kept for it is up, its session record written or not, no process of the daemon's runs the conversation (for a hand-off asked for since the daemon's last restart) |
| `noTurnAtMac` | No instruction starts a turn of the daemon's process while the conversation is known to be open at the Mac: an offer that stood when it was opened there isn't claimed |
| `knowsWhatTheMacSaid` | No instruction is given to a process of the daemon's that doesn't know what was said at the Mac before (but for what is said there after the look right before it is written) |
| `stopsAtMacOnlyWhenAsked` | What runs in a terminal at the Mac is stopped only when a device asks for that |
| `closesOnlyForPaired` | A terminal at the Mac waits to be closed only for a device that is still paired |
| `daemonIdleWaits` | The daemon's process, its turn over, waits for the next instruction, or its driver is about to wait again after a failed claim: no instruction is left without a taker |
| `settingsRollback` | The settings a Claude launch shows are the ones its process took last, except while a change waits for Claude Code's answer. A Codex launch's are the ones its next turn names |
| `endedStopEnds` | A session that is rc off and still stopping, which can't be closed, has something that ends the stop: its Codex thread, its process, or a leftover still to be dealt with |
| `endingStaysBound` | A Codex launch being ended is still bound, its session connected, with nothing queued: it isn't shown as ended while its agent may run on |
