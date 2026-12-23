# ADR-0016: Approvals of PC-started turns wait until the user is at the Mac

- Status: Superseded by [ADR-0025](0025-no-agent-plugins.md) on 2026-12-23: denrei holds no approval of a terminal's session
- Date: 2026-12-20

## Context

denrei holds an approval in the agent's `PermissionRequest` hook while devices can answer it ([ADR-0001](0001-attach-via-hooks.md)). Meanwhile the agent's own prompt isn't shown: the terminal or desktop app shows only the hook's status. So the approval is answered on one side at a time, and the daemon has to decide when to hand it to the PC.

In a turn started from a device the user is probably away, and devices keep the approval for `stopWait`. In a turn started at the PC the user was at the Mac when they typed the prompt, but often leaves while the turn runs. A fixed wait for that case is wrong both ways: short, the approval goes to the terminal while the user is away; long, a user who stayed at the Mac waits on the hook's status with no way to answer there.

Showing the prompt on both sides at once, as an agent's built-in remote control can, needs a way to answer the agent's own prompt from outside. Hooks have none. Running the agent in a pseudo-terminal of denrei's would give one, for terminal sessions only, and depends on the prompt's layout; it leaves the desktop apps out.

## Decision

- **Whether the user is at the Mac decides.** In a turn started at the PC, an approval stays with devices until there is keyboard, mouse or trackpad input at the Mac after it opened, then goes to the PC at once. The daemon reads the time since the last input in the login session (CoreGraphics) every second. It needs no permission, and works the same for the terminal and the desktop apps.
- **Every approval held goes with it.** Input at the Mac hands the open approval and those held behind it to the PC together, since the user is there for all of them.
- **`approvalWait` bounds it**, at 7 days by default, as `stopWait` does for device-started turns. `attach.return_on_input = false` turns the input check off, for a Mac where something else produces input, and for end-to-end checks.

## Consequences

- A user who leaves the Mac during a turn answers on the phone however long they are away. A user at the Mac gets the agent's prompt as soon as they touch it.
- A user at the Mac who doesn't touch it sees the hook's status ("denrei: waiting for a decision from your device") until they do, or answer on a device.
- Input on any app counts: a user at the Mac working in another app gets the approval at the PC, and can no longer answer it on the phone.
- Where the time since the last input can't be read (outside a login session), input at the Mac changes nothing: devices keep the approval until `approvalWait`.
- A Mac that produces input on its own (a mouse jiggler, remote desktop software) hands every such approval to the PC at once, as if the user were there.
