# ADR-0030: With no permission mode chosen, Claude Code runs in the terminal's

- Status: Accepted
- Date: 2026-12-25
- Amends [ADR-0024](0024-the-daemon-runs-device-sessions.md) (every process is started in a mode the daemon names)

## Context

New session offers Default for the permission mode, "as Claude Code is set up on the Mac". The daemon ran it as `manual` whatever the Mac was set up with, so that Claude Code's configuration never picked a mode by itself.

At a terminal Claude Code starts in `auto` unless its settings name another mode. In print mode, which the daemon uses, it starts in `default` (manual). So the same Claude Code on the same Mac asked for approvals on the phone that it didn't ask for at the terminal, and Default didn't do what it said.

## Decision

Default is the mode a terminal of the Mac would start in.

- The process is still started in `default`. Before the first instruction the daemon asks it for its settings (`get_settings`), works out the terminal's mode from them, and sets it.
- With no mode in the settings it is `auto`, Claude Code's documented built-in default at a terminal, which print mode doesn't report. Claude Code refuses it where auto mode isn't available, and the session stays in `manual`.
- `bypassPermissions` is never taken from the configuration, and whatever can't be told is `manual`.
- The mode found is kept with the launch and shown to devices as if it had been chosen. A conversation doesn't change its mode because the configuration did.
- Launches that ran with none before this keep `manual`, which is what they ran in.

## Alternatives

- **Leaving the flag out.** Claude Code then takes `defaultMode` from its settings, `bypassPermissions` included, but not the terminal's built-in `auto`: it would still differ where nothing is set, which is the usual case.
- **Keeping `manual` and saying so in the app.** Safer by default, but each new session differs from the terminal until the user finds the setting, and approvals that are always allowed train the user to allow them.

## Consequences

Few approvals come to the device by default: Claude Code's classifier decides on most calls. Who wants to be asked picks Ask in New session, which the app remembers, or sets `defaultMode` on the Mac.

If Claude Code changes its built-in default at a terminal, denrei has to follow.
