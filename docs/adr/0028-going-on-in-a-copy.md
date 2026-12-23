# ADR-0028: Going on in a copy of a Codex conversation another app has open

- Status: Accepted
- Date: 2026-12-24
- Amends [ADR-0024](0024-the-daemon-runs-device-sessions.md) (Codex threads the desktop app holds)

## Context

The daemon runs Codex threads on the user's resident app-server, which the terminal shares. The ChatGPT app, in which the Codex app is, runs an app-server of its own, and a thread has one writer: a conversation the app has open can't be resumed from a device. Checked on 2026-12-24 with Codex 0.180.0 and the app's own `codex` (0.180.0-alpha.5), and read from the app's bundle:

- The app lets a thread go as it quits, as the thread is archived, or once it was out of view for 3 hours or ten others were seen since. Showing another conversation doesn't free it. Nothing outside the app can ask it to let go.
- Whoever has a thread open keeps `$CODEX_HOME/thread-writer-locks/<thread>.lock` open, and removes it as it lets go. A Codex that is killed leaves the file, and the next one takes the thread all the same. The resident app-server has such files too.
- Another app-server can read the thread and what was said in it, during a turn too. It shows a running turn as `interrupted` with no end.
- `thread/fork` of it works, during a turn too, in a few hundredths of a second whatever its length: the copy's file names the original's and a place in it. The copy takes turns at once and is listed as any thread. With `lastTurnId` it ends with a turn that is over. The original then can't be deleted while the copy is there; archiving it works.
- The copy has the original's name, approval policy and sandbox, `never` and `danger-full-access` included, and its developer instructions, but the configuration's model. A goal, what runs in the background and a turn under way stay with the original.

What a device sent to such a conversation came back undelivered.

## Decision

- **Continue in a Copy.** A device goes on in a fork that the daemon runs as any session of its own. The original stays in the app, with what goes on there. They are two conversations from then on, and nothing merges them.
- **The app isn't touched.** Ending its app-server would break every conversation open in it, and removing a lock file would give a thread two writers. The files are only looked at.
- **Who has a thread is seen before anything is sent.** The daemon looks for the process that has the lock file open. That tells a file left behind from one in use, the resident app-server from another, and which app it is. It is a hint for what devices are shown; Codex decides, as the thread is resumed.
- **What was written is never lost.** An instruction is refused at once, and stays in the composer, rather than being queued for an app that may be open for days. It goes with the copy as its first instruction, and leaves the composer once the copy is there.
- **The approvals and the sandbox are those of a new session**, never the original's: the mode the device chose, else the user's configuration, read from a thread that isn't kept. The model and effort are the original's unless the device chose others.
- **A turn that runs in the original isn't in the copy.** With it, the model would take it for interrupted, and might do its work a second time beside it. Devices are told before and after. A conversation in its first turn isn't copied.
- **The original's session on the device ends** once the copy is there, and says where it went on. Nothing could be done with it here, and it would take one of the places for sessions. Its conversation can be resumed once it is free.
- **Nothing is asked.** A copy changes nothing of the original and loses nothing, so one tap makes it.

- **It can be read meanwhile.** Opening such a conversation from a device binds its session without opening the thread, and the daemon shows what the app writes in the rollout. A copy is only made by the button that says so. At first New Session made one as the conversation was launched, and its user took it for something that happened by itself; the terminal and the app itself show such a thread to read, and offer the fork beside it.

## Consequences

- The app doesn't have what is said in the copy, unless its user opens the copy there.
- An original with a copy can be archived in the app but not deleted, until the copy is.
- The lock files, and how a running turn reads from another app-server, aren't documented by Codex. If they change, devices are told only as Codex refuses the thread.
- When the app uses the resident app-server, its threads are shared as the terminal's are, and nothing of this shows.
