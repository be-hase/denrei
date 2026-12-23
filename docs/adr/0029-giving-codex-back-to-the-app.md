# ADR-0029: Giving a Codex conversation back to the ChatGPT app

- Status: Accepted
- Date: 2026-12-24
- Adds to [ADR-0028](0028-going-on-in-a-copy.md) and [ADR-0024](0024-the-daemon-runs-device-sessions.md) (when an idle Codex thread is let go)

## Context

A device goes on with a conversation once the ChatGPT app has quit. There was no way back: the daemon keeps an idle thread for 10 minutes and Codex for one more, and until then the app only says that the conversation is open in another app, to be closed there, with **Try Again** beside it. Nothing at the Mac shows what "there" is.

Letting go sooner always would cost what keeping it is for. While the daemon has a thread, a terminal's turns show on devices as they run, with their approvals, and an instruction starts at once instead of loading the thread and its MCP servers first.

The app tells nobody that it couldn't open a thread. It does write it to its log, with the thread's id, as the conversation is shown and at each Try Again.

## Decision

- **Trying to open it there is the sign.** The daemon reads the app's log for those lines, and lets go of that thread, if it is idle or once its turn is over. Try Again then opens it.
- **Only that thread.** Letting go of every idle thread as the app comes to the front was tried first. It needs nothing of the app's, but takes conversations away that nobody asked for, and its user couldn't tell why.
- **A device's next instruction takes the conversation back**, if the app hasn't opened it.
- **Nothing to press but what the app offers, and no setting.**

## Consequences

- The log isn't documented, and neither is `thread_unload_delay_secs`. If either changes, the thread is let go of after `release_after`, or by End on the device, as it was.
- The first try always fails, as it is what tells. It takes about two seconds until the next one works.
- During a turn of a device's, Try Again goes on failing until the turn is over.
