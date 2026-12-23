# ADR-0026: Going on from a device with a conversation the Mac has open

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
- Every record of a transcript names what started the process that wrote it (`entrypoint`).

## Decision

- **An idle process of the Claude desktop app holds nothing.** It is left alone, and what a device sends goes to the daemon's process as if the app weren't there. Nobody has to do anything. Ending the app's process was not done: on screen the app starts it again, so a device would be stuck again, and it may show an error.
- **One that may start a turn by itself does hold the conversation:** a background command, a monitor or a schedule of its own would have it take a turn without knowing what a device added. That is read from the transcript, which says when each started and ended. What can't be read in time holds.
- **While the app answers, a device's instructions wait** and go once it is done, in order. No question is asked, and nothing at the Mac is stopped.
- **The daemon's own process is checked too.** It forks the conversation just as well when the app took a turn since. So right before each instruction is written, the daemon reads who has the conversation and what was written to it since its process last knew all of it. If the Mac said anything, the process is replaced by one that knows it, which adds under a second.
- **Both answering at once is told, not prevented.** The app's user can send while a device's turn runs, and nothing outside the app can stop that. Both turns finish, and Claude Code goes on from what was written last. The daemon finds the split in the transcript, shows what was said at the Mac, and says so in a notice.

## Consequences

- A conversation shown in the desktop app can be used from a device at any time but during the app's own turn.
- The app's window can show an older state of the conversation until it is brought to the front.
- What the daemon knows of the app rests on files Claude Code doesn't document: the session records' `entrypoint` and `status`, and the transcript's records of background tasks and schedules. A value the daemon doesn't know counts as holding the conversation.
- When the app can't read the transcript in time, it keeps its process, and its user's next message forks the conversation. The daemon sees that split only if its own process still runs.
