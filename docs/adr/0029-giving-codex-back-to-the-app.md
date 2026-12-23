# ADR-0029: Giving a Codex conversation back to the ChatGPT app

- Status: Accepted
- Date: 2026-12-24
- Adds to [ADR-0028](0028-going-on-in-a-copy.md) and [ADR-0024](0024-the-daemon-runs-device-sessions.md) (when an idle Codex thread is let go)

## Context

A device goes on with a conversation once the ChatGPT app has quit. There was no way back: the daemon keeps an idle thread for 10 minutes and Codex for one more, and until then the app only says that the conversation is open in another app, to be closed there. Nothing at the Mac shows what "there" is.

Letting go sooner always would cost what keeping it is for. While the daemon has a thread, a terminal's turns show on devices as they run, with their approvals, and an instruction starts at once instead of loading the thread and its MCP servers first.

## Decision

- **The user turning to the app is the sign.** denrei for Mac sees the ChatGPT app come to the front, and input while it is there. The daemon then lets go of idle threads at once, and of the others after their turn.
- **Not the app being in front alone.** It may be left in front while its user is out with the iPhone, where every instruction would then load the thread anew.
- **A device's next instruction takes the conversation back**, if the app hasn't opened it.
- **Nothing to press, and no setting.** As with Claude Code, a conversation is where its user is.

Not done: a menu item that hands a conversation over. It would have to be found first, by someone who sees only the app's message.

## Consequences

- With denrei for Mac not running (the daemon alone), a thread is let go of after `release_after`, or by End on the device.
- It relies on `thread_unload_delay_secs`, which Codex doesn't document. Without it, the app has to wait for a minute.
- An app of another name or bundle ID isn't noticed.
