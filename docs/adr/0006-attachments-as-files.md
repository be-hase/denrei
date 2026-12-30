# ADR-0006: Images reach the agent as files referenced by path

- Status: Accepted, amended on 2026-12-15 ([Q3](../open-questions.md#q3-codex-delivery-path)): Codex's native image input isn't used either; and by [ADR-0025](0025-no-agent-plugins.md) on 2026-12-23: only Claude Code's reads are checked; and by [ADR-0037](0037-stills-of-videos-from-our-own-program.md) on 2026-12-30: videos come as files too, with stills
- Date: 2026-12-14

## Context

Instructions reach a running session as the text result of a hook (`Stop` with `decision: "block"`). Hooks can't add image content blocks to the conversation. Both agents can look at image files: Claude Code with `Read`, Codex with `view_image`.

## Decision

The device uploads downscaled images to the daemon, which stores them in a private attachments directory. The delivered instruction lists their absolute paths and asks the agent to view them. denrei's `PreToolUse` hook allows `Read` of exactly those paths for that session. Where the agent offers native image input (`codex exec --image` at launch), it is used.

Amended: Codex's native input isn't used. The prompt of `codex exec` is the launch's check turn, not its first instruction, and `Stop` hook feedback and `codex queue` carry only text. So every instruction, to either agent, lists its files to read, and Codex reads them with `view_image` ([02-agent-adapters](../spec/02-agent-adapters.md#attachments)).

## Consequences

- Works the same for both agents and for sessions started at the PC.
- The agent spends one tool call to see each image, and the image appears in the transcript as a file read.
- Whether reads outside the project prompt in every permission mode must be checked ([Q4](../open-questions.md#q4-reading-attachments-without-a-prompt)).
- An hourly cleanup, while the daemon runs, deletes attachments with their session (7 days after it closes by default, `attach.closed_session_retention`) or once they are 30 days old. An upload not used by a session is deleted after an hour without activity, once no starting or bound launch holds it.
