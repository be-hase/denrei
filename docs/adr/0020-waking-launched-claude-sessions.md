# ADR-0020: Waking launched Claude sessions by restarting them, for an instruction

- Status: Accepted
- Date: 2026-12-21

## Context

A Claude Code session launched from a device runs under Claude Code's background service (`claude --bg`), with nobody at a terminal. The daemon hands it instructions only through a `Stop` hook that waits for them. When no hook waits, an idle background session sends no hook, so nothing changes until someone uses it at the Mac:

- After a restart of the daemon, which is common (an update, a login, denrei for Mac restarting it), every session is unsynced until its next hook, and the hook that waited has returned. Every instruction from the phone was refused with "try again in a moment", which never came true.
- A `Stop` hook that ended without taking what was queued (its process went away, or an older plugin's hook didn't wait) left the session idle with instructions queued for good.

A Codex thread can be woken by `codex queue --resume`, which starts a turn. Claude Code has no command that starts a turn in a running background session. It can stop one (`claude stop`) and resume it under the same id with a prompt (`claude --bg --resume`), which the daemon already does to change a session's settings.

## Decision

- **A wake is a restart with the session's own settings.** The daemon stops the session's process and resumes it with a marked prompt that binds it back, as for new settings ([02-agent-adapters](../spec/02-agent-adapters.md#waking-a-claude-session)). The check turn re-syncs the session, and its `Stop` delivers what is queued.
- **Only when the agent is idle, right before the stop.** `claude stop` would end a turn that still runs, and Claude Code has no stop that acts only on an idle session. So right before each `claude stop` try, in the same place of the runner, the daemon reads `claude agents --json --all`, and the engine lets the stop run only if the agent is idle, the session still needs the wake and no turn started since it began. A hook of the session or a stop of its turn before then withdraws the wake. Only background entries that are `done` or `stopped` count as idle, and `blocked` only with positive evidence from the session's transcript that the turn ended (its last message is the assistant's, calls no tool, and ended the turn), since `blocked` is also a turn waiting at a permission prompt. A turn running, a terminal open at the Mac, an entry that names no session but may be running, a transcript whose end is damaged, or anything the daemon can't read leaves the session as it is, and devices are told why. Each retry of a failed `claude stop` is checked the same way. What is left is the time the check itself takes.
- **Only for an instruction from a device that would be taken.** The daemon doesn't wake launched sessions when it starts, nor when a hook's wait ends. After a restart of the Mac every launched session would be resumed, used or not, and a session whose hooks don't wait could make the daemon restart it over and over. A wake is tried again only by the next instruction, and only one that passes the checks an instruction must pass (fresh, its rc epoch, not overtaken by a stop, its images the device's). After a wake whose check turn never shows running, or whose session's `Stop` hook then goes away without waiting, the session isn't woken again until a `Stop` hook waits for an instruction and takes it.
- **The instruction that asks for it is refused while the session is unsynced.** An unsynced session keeps nothing queued (`unsyncedInert`). The refusal says the session is being resumed, and the user sends the instruction again once it is back. A session that is synced, idle and has instructions queued keeps them, and the wake delivers them.
- **A wake is stored once its stop is let run.** Before that a restart of the daemon forgets it: nothing was stopped. After it, and until the check turn's `Stop`, the launch keeps that it is waking, with the new secret: the session stays rc on and unsynced, the stopped process's `SessionEnd` doesn't close it, and the resumed session's marked prompt still binds it back. A wake tried again after the restart keeps that secret and what was stored, until it lets its own stop run. A failure after the stop sets rc off, as for a restart with new settings; a timeout while the resume may still run stops what it resumed only once `--bg --resume` answers.

## Consequences

- A launched Claude session survives a restart of the daemon: the first instruction after it is refused while the session is resumed, which takes the time of `claude stop`, `claude --bg --resume` and a check turn (seconds, and a short model call). The next one is delivered.
- Each wake starts a new process for the session. Permission rules allowed "for this session" at the Mac may not survive it, as for a settings change.
- A turn that was being stopped when the daemon restarted gets no wake until the stop is confirmed; until a hook of the session arrives, instructions for it are refused as unsynced.
- What `claude agents` prints, and how Claude Code writes its transcripts, are Claude Code's, not denrei's. A state or a transcript the daemon doesn't know reads as "can't tell", so a change there stops wakes rather than ending turns.
- A turn that starts at the Mac in the moment between the check and `claude stop` can still be ended. Claude Code has no stop that acts only on an idle session, so this can't be closed; the check runs in the same place of the runner as the stop, so that moment is as short as the check.
- A restart with new settings doesn't ask `claude agents`. Its session is synced, so the daemon hears each turn start before the model runs, and its `Stop` hook usually still waits, which `claude agents` may show as a turn running.
- A `claude --bg --resume` still running when the daemon stops (or crashes) isn't waited for. The stop that the daemon's start runs for a restart it gave up may come first, and leave what the resume then starts running in the background. Its marked prompt is refused, so it runs no turn, but its process stays until `claude stop` or the next End. Closing this would need the daemon to know, across its own restart, when that resume is over.
- Terminal sessions turned on at the PC are not woken: they can't be resumed without the terminal they run in.
