# ADR-0001: Attach to agents through plugin hooks; don't run agents

- Status: Accepted
- Date: 2026-12-14

## Context

There are two ways to control Claude Code and Codex remotely:

1. Run the agents inside the daemon through the Claude Agent SDK, Codex SDK or Codex app-server, and give the phone a structured stream.
2. Leave the agents where the user runs them (terminal, Claude Desktop, the Codex desktop app), and connect through the hooks their plugins can register.

Running the agents in the daemon would mean that sessions started at the PC can't be continued remotely, and that the desktop apps are out of reach: the desktop Codex runs its own embedded app-server, which other clients can't join. Hooks cover the terminal and the desktop apps of both agents. They provide what remote control needs: holding `Stop` to deliver instructions, holding `PermissionRequest` for approvals, and denying in `PreToolUse` to stop. New sessions can be started with `claude --bg` and `codex exec` and connected through the same hooks.

Handing work from the PC to the phone and back is a core requirement.

## Decision

denrei connects through plugin hooks for both agents and never runs an agent itself. Sessions launched from a device are started as ordinary agent processes (`claude --bg`, `codex exec`) and connected through the same hooks.

## Consequences

- PC sessions can be continued on the phone and taken back by typing at the PC.
- The user's permission settings, sandbox and organization policies apply unchanged.
- Instructions can be delivered only when the agent is waiting in its `Stop` hook. An idle session whose wait has ended can't be reached until the next turn (Q2 in open-questions).
- The design depends on hook behavior that isn't a formal contract. Each milestone checks it against the current versions.
- The phone UI is built from hook inputs and transcripts rather than from an SDK stream.
