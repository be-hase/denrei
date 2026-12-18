# ADR-0008: Minimal plaintext in Live Activities

- Status: Accepted
- Date: 2026-12-14

## Context

Alert notifications can be end-to-end encrypted, because a Notification Service Extension decrypts them on the device. Live Activity updates go straight to ActivityKit, and no extension can decrypt them. Their content passes through the push gateway and APNs in plaintext, and appears on the lock screen.

## Decision

Live Activities carry only a user-chosen session label, the agent, the state and timers by default (the "minimal" level). A "standard" level adds the directory name and the name of the running tool ([08-notifications](../spec/08-notifications.md#content)). Commands, paths, prompts and replies never go into a Live Activity. Details stay in encrypted notifications and in the app.

## Consequences

- The lock screen shows that something needs attention, but not what.
- Default labels are neutral ("Session 1"); the user can rename sessions.
- Approving from a Live Activity is not offered (it would mean approving without seeing the command). It offers Stop and Open.
