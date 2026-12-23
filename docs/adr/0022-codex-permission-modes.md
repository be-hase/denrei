# ADR-0022: Codex permission modes in Claude Code's names, and never full access

- Status: Accepted, amended by [ADR-0024](0024-the-daemon-runs-device-sessions.md) on 2026-12-23: the daemon starts each turn of a launched Codex thread itself, and names the mode with every `turn/start` (approval policy, reviewer, sandbox and collaboration mode), so no `exec` flag, wake or `thread/settings/update` sets it; the names and "never full access" stand; and by [ADR-0025](0025-no-agent-plugins.md) on 2026-12-23: no hook answers a request or checks the sandbox
- Date: 2026-12-21

## Context

A device chooses a launched session's permission mode with `launch.start` and `launch.settings`. Claude Code takes its mode as a flag (`--permission-mode`). The Codex app offers three: asking for approval, an automatic review of approvals, and full access; and a plan mode beside them. Codex itself, as of 0.179.0:

- `codex exec` takes the approval policy and reviewer as `-c` overrides (`approval_policy`, `approvals_reviewer`) and has `--approve-for-me`, which sets the policy `on-request`, the reviewer `auto_review` and the sandbox `workspace-write`, and can't be combined with `-s`.
- A launched session's later turns run on Codex's local app-server (`codex queue`, `codex exec resume --remote`). The thread keeps the approval policy and reviewer it was started with. `exec resume --remote` refuses approval overrides ("--remote does not support config override"), and `codex queue` takes none.
- Under `exec` and on the local app-server alike, a turn with the policy `on-request` fires the `PermissionRequest` hook and waits for its answer. A hook's answer comes before the reviewer's; only a hook that answers nothing lets the automatic review decide. The hook's input doesn't say which reviewer the thread has.
- Plan mode is a collaboration mode. No flag of `exec` sets it, and the stable `turn/start` has no field for it. The app-server's experimental `thread/settings/update` sets it on a thread, with the approval policy, reviewer, model and effort, for its later turns.

## Decision

- **One set of names.** Codex takes `manual`, `plan` and `auto`, Claude Code's names for what they match, so one picker serves both agents. `launch.models` lists the modes each agent takes (`permission_modes`), in the order of the agents' own apps, which devices keep, so the app doesn't keep the list itself.
- **`manual` asks the device.** `-c approval_policy="on-request" -c approvals_reviewer="user"`, with `-s workspace-write` unless the configuration already sets `read-only` or `workspace-write`: the `PermissionRequest` hook waits for the device, and a configured full access doesn't apply. `plan` gets the same flags.
- **`auto` is Codex's automatic review.** `--approve-for-me`, and the daemon answers no `PermissionRequest` hook of a session whose thread runs it, so the review decides. denrei doesn't build a review of its own.
- **Approvals follow the mode Codex took**, stored with the launch: the launch flags, or an update Codex answered. A mode chosen but not applied yet doesn't count. One whose update went unanswered is unknown, and approvals go to the device until a later update is answered: a device that is asked when the review would have decided costs a tap, while a review deciding when a person should have been asked doesn't show.
- **`plan` and every later mode change go through `thread/settings/update`**, on Codex's local app-server, before the settings wake's `exec resume --remote`. It is the one way to set plan mode, and to change a thread's approvals after its start.
- **No full access.** `danger-full-access` and the policy `never` aren't offered, and any other mode for Codex is refused, `allow_unsafe_modes` or not. A launch with no mode chosen runs with the user's configuration; one in full access fails the sandbox check at binding, which `allow_unsafe_modes` turns off.

## Consequences

- `thread/settings/update` is experimental. A Codex that changes or drops it fails the mode change (a `launch.settings_failed` notice, the session keeps what it had), and a launch in `plan` then runs, and shows, `manual`.
- The update waits for the thread to be idle, but another client of the thread (the Codex app at the Mac) can start a turn or change the thread's settings between the update and the wake's turn. denrei doesn't see that: such a change stands until the next update from a device, and approvals follow the mode denrei applied.
- With `allow_unsafe_modes` set, the launch flags are the only thing keeping a launched Codex session sandboxed: the checks at binding and at every hook are off, so a launch with no mode chosen takes the configuration's full access, and a thread changed at the Mac afterwards isn't refused.
- In `auto` the device isn't asked: what the review allows runs, within the sandbox the daemon still checks at every hook, and the device sees it as tool calls.
- A Codex session can't go back to the user's own approval settings once it has a mode, as for its model and effort: the thread keeps what it was given.
- A session Codex runs at the Mac isn't launched, so it has no mode from a device: the mode is the user's there, as Claude Code's is.
