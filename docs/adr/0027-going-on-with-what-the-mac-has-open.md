# ADR-0027: Going on from a device with a conversation the Mac has open

- Status: Accepted
- Date: 2026-12-23
- Amends [ADR-0024](0024-the-daemon-runs-device-sessions.md) (one place at a time for Claude Code) and [ADR-0025](0025-no-agent-plugins.md) (what can't be taken over)

## Context

A Claude Code conversation is in one place at a time: while a process the daemon doesn't run has it open, a device can neither start it nor resume it, and what it sends waits ([ADR-0024](0024-the-daemon-runs-device-sessions.md)). Used for a while, that is too strict. The Claude desktop app starts a process for a conversation as it shows it, so one that was merely looked at is "in use", for as long as the app stays on it.

What two processes on one conversation do to it was measured with Claude Code 2.1.357, and what the desktop app does was read from its log and its bundle, on 2026-12-23:

- A process that sits idle beside another, and exits last, by itself or by `SIGTERM`, harms nothing: the next `--resume` has every turn.
- A process that takes a turn without knowing what another wrote since forks the conversation. The next `--resume` goes on from the branch written last, and the other one's turns are lost to the model, though they stay in the file.
- The desktop app, before its user's next message, reads whether another program wrote to the conversation, and if so starts a new process, which goes on from the newest message. It shows the other program's turns when the conversation is opened, or its window comes to the front.
- An idle desktop process that is ended is started again at once while its conversation is on screen, and looks like a crash when it was used in the last 10 minutes.
- Claude Code in a terminal never reads what others wrote, so what is typed there later forks the conversation. `SIGTERM` ends it in under a second, idle, during a turn, waiting for an approval or with a command in the background, which ends with it. It removes its session record and prints the command that resumes the conversation. Suspended with Ctrl-Z, it doesn't act on the signal.
- Every record of a transcript names what started the process that wrote it (`entrypoint`).

## Decision

- **An idle process of the Claude desktop app holds nothing.** It is left alone, and what a device sends goes to the daemon's process as if the app weren't there. Nobody has to do anything. Ending the app's process was not done: on screen the app starts it again, so a device would be stuck again, and it may show an error.
- **One that may start a turn by itself does hold the conversation:** a background command, a monitor or a schedule of its own would have it take a turn without knowing what a device added. That is read from the transcript, which says when each started and ended. What can't be read in time holds.
- **While the app answers, a device's instructions wait** and go once it is done, in order. No question is asked, and nothing at the Mac is stopped.
- **The daemon's own process is checked too.** It forks the conversation just as well when the app took a turn since. So right before each instruction is written, the daemon reads who has the conversation and what was written to it since its process last knew all of it. If the Mac said anything, the process is replaced by one that knows it, which adds under a second.
- **Both answering at once is told, not prevented.** The app's user can send while a device's turn runs, and nothing outside the app can stop that. Both turns finish, and Claude Code goes on from what was written last. The daemon finds the split in the transcript, shows what was said at the Mac, and says so in a notice.
- **A terminal has to be closed, and the user says so.** It would fork the conversation with the next thing typed there, so the daemon never goes on beside it. A device offers one tap, **Continue Here**, that has the daemon end Claude Code in that terminal. When it is idle that is all: nothing is lost but a prompt typed and not sent, which the app says. While it works, the app asks whether to stop what runs or to wait until it is done. A device never closes one by just sending an instruction.
- **Only what the user was shown is ended.** The device names the process it was shown, by an opaque name. Right before the signal the daemon reads anew that the record is of Claude Code in a terminal, of this conversation, and that the process with the record's pid is the user's own, started in the second the record says, and runs Claude Code in a terminal, by its program's path. In any doubt it signals nothing and says that it has to be closed at the Mac: another program's (an editor, the Agent SDK, `claude rc`), one of two terminals, a suspended one.
- **One `SIGTERM`, to that process alone.** Never its group, never `SIGKILL`, and never a second time by itself: one that doesn't go, or that a wrapper starts again, is told.
- **The Mac says so.** The terminal shows Claude Code's own command to go on there. It doesn't say why it closed, so denrei for Mac posts a notification that the conversation went on on the device.

- **Looking comes first** (added on 2026-12-24). A past conversation that the Mac has open is opened on a device to be read, with nothing closed there, and shows what goes on. **Continue Here** is then chosen in the session, with what is going on in sight. Until then, picking one asked at once whether to stop what runs at the Mac, before a word of it could be seen. It costs one more tap when the terminal is idle.

## Consequences

- Whoever left a conversation open at the desk doesn't have to go back. A device can end what runs in a terminal of the Mac's user, who paired it and can already run anything there through it.
- A terminal window or pane whose own command was `claude` closes with it.
- A short time remains between the last look at the process and the signal, in which it may end and its pid go to another; macOS has no handle that names one process for good. A turn typed in that moment is interrupted: Claude Code gives no way to be ended only while idle.

- A conversation shown in the desktop app can be used from a device at any time but during the app's own turn.
- The app's window can show an older state of the conversation until it is brought to the front.
- What the daemon knows of the app rests on files Claude Code doesn't document: the session records' `entrypoint` and `status`, and the transcript's records of background tasks and schedules. A value the daemon doesn't know counts as holding the conversation.
- When the app can't read the transcript in time, it keeps its process, and its user's next message forks the conversation. The daemon sees that split as long as it remembers what its own process said last: not after a restart.
