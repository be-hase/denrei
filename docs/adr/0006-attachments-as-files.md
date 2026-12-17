# ADR-0006: Images reach the agent as files referenced by path

- Status: Accepted
- Date: 2026-12-14

## Context

Instructions reach a running session as the text result of a hook (`Stop` with `decision: "block"`). Hooks can't add image content blocks to the conversation. Both agents can look at image files: Claude Code with `Read`, Codex with `view_image`.

## Decision

The device uploads downscaled images to the daemon, which stores them in a private attachments directory. The delivered instruction lists their absolute paths and asks the agent to view them. denrei's `PreToolUse` hook allows `Read` of exactly those paths for that session. Where the agent offers native image input (`codex exec --image` at launch), it is used.

## Consequences

- Works the same for both agents and for sessions started at the PC.
- The agent spends one tool call to see each image, and the image appears in the transcript as a file read.
- Whether reads outside the project prompt in every permission mode must be checked (Q4).
- Attachments are deleted 7 days after their session closes, and after 30 days at the latest.
