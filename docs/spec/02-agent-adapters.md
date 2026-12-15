# 02. Agent adapters

Related ADRs: [0001](../adr/0001-attach-via-hooks.md), [0006](../adr/0006-attachments-as-files.md)

rca never runs an agent itself. It connects to Claude Code and Codex conversations through plugin hooks, and relays between those hooks and the devices. The agent's own permission settings and sandbox stay in force. Sessions in unsafe modes are refused ([06-security](06-security.md#unsafe-modes)).

The hook behaviors described here are checked on real builds of Claude Code and Codex at each milestone. The results, with the versions checked, are recorded in [open-questions](../open-questions.md).

## Common rules

- One agent session (Claude `session_id`, Codex thread ID) is one rca session. Turning rc on again reuses it, and the devices keep its history.
- Instructions from devices are queued per session (FIFO). They are delivered one at a time, only while the agent is waiting in its `Stop` hook. When nothing is waiting, the device is told "queued; will be delivered when the current turn ends (n in queue)", or "the agent is not waiting for remote instructions" when no wait will come ([03-session-lifecycle](03-session-lifecycle.md)).
- Every delivered instruction starts with the prefix `[rca] ` so it can be told apart in the terminal, where Claude Code shows it as "Stop hook error: …" (it is not an error) and the Codex TUI shows it as hook feedback.
- Hooks of sessions that are not connected return immediately with no output. The exception is a session that is stopping, which keeps denying tools until it has stopped.

## Claude Code

The plugin's commands are `/rca:on`, `/rca:off` and `/rca:status`. Plugin commands are namespaced, so `/rca` alone is an unknown command. `/rc` is taken by Claude Code's own Remote Control.

| Hook | Behavior while rc is on |
| --- | --- |
| `UserPromptExpansion` | Receives rca's commands in the terminal. A successful `on` is **not** blocked. It returns `hookSpecificOutput.additionalContext` asking Claude to answer one line without using tools. The turn then ends, and its `Stop` hook starts waiting, so the phone can talk to the session right away. A failed `on`, `off` and `status` return `decision: "block"` with the result, so nothing goes to the model. |
| `UserPromptSubmit` | Handles rca's commands when they arrive here unexpanded (Claude Desktop, `claude -p`). In the terminal the same input arrives after `UserPromptExpansion` with the same `prompt_id`, and that second copy is ignored. Other input is mirrored as a PC prompt (only `source: user`). The same `prompt_id` while a turn is running means more input for the running turn: it is mirrored, but no new turn starts. A new `prompt_id` starts a new turn, which also ends the previous one. Background task notifications (`prompt` starts with `<task-notification>`) are not user input and are not mirrored. **If a `Stop` hook of this session is waiting, the wait ends at once**, so typing at the PC takes control back. |
| `PreToolUse` | Mirrors the tool call (`tool.started`, with a diff for edits, see below). While the turn is stopping, every tool call is denied with `permissionDecision: "deny"` and the reason "Stopped from rca. Do not use more tools; report the current state and finish." It also auto-allows `Read` of this session's own attachment files (see [Attachments](#attachments)). |
| `PostToolUse` | Mirrors the result (`tool.finished`, with an output excerpt). This is also how a PC approval of a request that was handed back to the terminal is observed (see below). |
| `PermissionRequest` | Creates approval #n and waits for a device. The wait lasts `approvalWait` (default 10 min) in turns started at the PC, and `stopWait` (default 7 days) in turns started from a device, where the user is probably away. A device decision is returned as allow or deny. "Allow for this session" returns `updatedPermissions` built from `permission_suggestions`. On timeout, rc off or a lost connection, nothing is returned, and Claude shows its own prompt in the terminal; the approval can no longer be answered from devices. A stop while waiting returns deny. |
| `Stop` | Mirrors the final reply (`last_assistant_message`). The reply of the one-line turn after `on` is not mirrored. If an instruction is queued it is delivered at once. Otherwise the hook waits up to `stopWait` and returns `decision: "block"` with the instruction as `reason`. Timeout, rc off and input at the PC end the wait with no output. |
| `Notification` | Mirrored as a notice. A `permission_prompt` notification is not mirrored while devices can answer the approval, because it duplicates the approval. |
| `SessionEnd` | Closes the session and sets rc off ([03-session-lifecycle](03-session-lifecycle.md)). |

Details:

- `PermissionRequest` input has no `tool_use_id`. An approval is linked to a tool call when exactly one call that has had `PreToolUse` but no `PostToolUse` yet matches in tool name, input and `agent_id`.
- If a request was handed back to the terminal and the user allows it there, a `PostToolUse` with the linked `tool_use_id` follows. If the user denies it, **no hook fires** and the turn is interrupted. The daemon learns about it from the next `UserPromptSubmit`, closes the approval as "decided at the PC" and treats the turn as ended. Instructions queued meanwhile stay queued until the next `Stop`.
- Parallel `PermissionRequest`s: only one approval can be open on devices at a time. Later ones are held, oldest first. When the open one is decided from a device, the next held one is shown if the same turn is still running. Any other ending (timeout, rc off, a new turn, `SessionEnd`) hands all held requests to the terminal. The wait time counts from when each hook arrived.
- Hooks from subagents (input has `agent_id`): their tool calls are mirrored at a lower detail level. Stops and approvals apply to them as well.
- Slash commands typed at the PC while the `Stop` hook waits are only queued by Claude Code, and no hook fires for them. The reply to `/rca:on` therefore says: "To disconnect, press Esc to leave the wait, then `/rca:off`."
- `continue: false` is never used to stop, because it skips the `Stop` hook and would leave the session unreachable.
- Hook timeouts in `hooks/hooks.json`: `PermissionRequest` and `Stop` are 691200 s (8 days), longer than the longest configurable wait (7 days). The others are 10–30 s. Each long hook has a `statusMessage` such as "rca: waiting for your phone (Esc to leave)".
- After rc on, a `permission_mode` of `bypassPermissions` in any hook input turns rc off and notifies the devices, unless `allowUnsafeModes` is set.
- Claude Code "channels" (MCP push into a running session) could deliver instructions to an idle session. Organizations can disable them. If they are available they are a better path for idle sessions, so this stays an open question rather than a requirement.

## Codex

The plugin uses skills: `$rca:on`, `$rca:off`, `$rca:status`. Each skill sets `allow_implicit_invocation: false`, so the model never invokes one by itself. The repository's Codex marketplace is `.agents/plugins/marketplace.json` (Codex prefers it to `.claude-plugin/marketplace.json`, which lists the Claude Code plugin), so `codex plugin marketplace add be-hase/rca` and `codex plugin add rca@rca` install `plugins/codex`.

Codex runs plugin hooks only after the user trusts them (at TUI start or with `/hooks`, and in the desktop app's hook review screen). Trust is stored per hook with a hash of its definition, so the hooks have to be trusted again after a plugin update changes them. `rca doctor` asks `codex app-server` for its hooks (`hooks/list`) and warns when the plugin is not installed or any of its hooks is not trusted.

Codex runs hooks as children of its app-server: one in the same process (`codex exec`, and the TUI unless it uses a resident app-server), a resident one shared by TUIs, or the subprocess the desktop app manages. They get that app-server's environment, which is the terminal's only when the app-server was started from it. Because `rca` is a single native binary, the plugin's launcher only has to find it, trying in order `RCA_BIN`, `PATH`, `~/.local/bin`, `/opt/homebrew/bin`, `/usr/local/bin`, `~/.cargo/bin` and the copy inside the Mac app (`/Applications/RCA for Mac.app/Contents/Helpers/rca`, or the same under `~/Applications`). No runtime manager lookup is needed. If it finds none, the hook exits 0 and prints nothing.

Differences from Claude Code:

| Hook | Difference |
| --- | --- |
| `UserPromptSubmit` | rca's skills arrive as `$rca:on` (TUI) or as a link to `SKILL.md` (desktop app; only a prompt that is nothing but a link to a skill file of an `rca` plugin counts). Codex has no `UserPromptExpansion`, so each input is handled once, without the `prompt_id` de-duplication of Claude Code. Input with the same `turn_id` as the running turn is more input for that turn. |
| `PreToolUse` / `PostToolUse` | Same. Tools include `Bash` (`tool_input.command`), `apply_patch` (`tool_input.command` holds the patch, which is shown as a diff), `view_image` and MCP tools. `tool_use_id` looks like `exec-<uuid>`. `tool_response` is plain text: the command's output for `Bash`, and for `apply_patch` a text that starts with `Exit code: N`, which decides `ok` (the hook client keeps that line when it cuts the text down). |
| `PermissionRequest` | Same, but there is no `tool_use_id` and no `permission_suggestions`. A request to rerun a command outside the sandbox follows its own `PreToolUse`, and its `tool_input` adds `description` (the model's reason) to the call's input, so it is linked to a call whose input fields it all carries. Codex rejects `updatedPermissions`, so devices are offered only Allow and Deny, and the app says that Allow applies to that request only; an "allow for this session" that arrives anyway is applied as allow-once, recorded and shown as a plain allow, and the result says "no session-wide rule is available for this request; allowed once". If the organization's rules require a human approval for a command, Codex still asks at the PC after an allow. A request handed back goes to Codex, whose policy decides it there: by its automatic review (`auto_review`) or by asking at the PC. The app shows it as handed back to the PC. |
| `Stop` | Same. With `decision: "block"`, Codex continues the same `turn_id` with `reason` as feedback (shown in the rollout as a `<hook_prompt>` user item), and the next `Stop` has `stop_hook_active: true`. |
| `Interrupt` | Codex only (Esc, the stop button in the desktop app, or `turn/interrupt` on the app-server). A running turn ends, a stopping turn is confirmed stopped, an idle wait just ends, and open approvals are closed on devices. |
| `SessionEnd` | Arrives about a minute after the TUI closes (`reason: "other"`). The resident app-server keeps the thread. |
| `Notification` | Not available. |

- Hook timeouts: Codex accepts 691200 s for `PermissionRequest` and `Stop`, and clamps `Interrupt` and `SessionEnd` to 3 s, so the plugin sets 3 s for those. Hook inputs have `turn_id` in place of `prompt_id`, and `model`.
- Codex's `permission_mode` reflects only the approval policy (`never` → `bypassPermissions`). To detect a session without a sandbox, the daemon reads the latest `turn_context` from the rollout file (`transcript_path`, last 8 MiB): its `sandbox_policy.type`, `permission_profile` and `file_system_sandbox_policy`. It reads the rollout the current hook names, and does this on `on`, at each turn start, on each `PermissionRequest`, when the `Stop` hook starts waiting, before offering an instruction to the waiting hook and again right before it is handed over, and right before an allow from a device is returned; the result is cached while the file (path, inode, size and modification time) stays the same. `danger-full-access`, a disabled permission profile, or unrestricted file-system access counts as unsafe: `on` is refused, and a connected session is turned off with a `session.unsafe_mode` notice. If the file can't be read or has no sandbox settings, the check passes and `codex.sandbox_unknown` is logged.
- Switching conversations in the TUI (`/new`, `/resume`) fires no hook. The old session stays rc on, but no wait will come. Instructions for it get "Codex is not waiting for remote instructions".
- **Delivery path** ([Q3](../open-questions.md), resolved). Instructions for a session whose `Stop` hook waits are returned as `Stop` hook feedback (`decision: "block"`, `reason` = `[rca] ` + the text). Codex acts on it like a user request and continues the same turn, so the turn, its approvals and a stop all work as for Claude Code, and nothing is needed besides the hook. `codex queue --thread <id> --message <text> --resume` starts a real user turn instead (`UserPromptSubmit` fires, as for input at the PC), but only while a resident app-server holds the thread; it is used only to wake idle threads of sessions launched from a device (below).

## Launching sessions from a device

A device can start a new session in a directory that the user has already used with that agent. Candidates are the working directories found in Claude Code's and Codex's session history that still exist, newest first. Free-form paths are not accepted. The chosen directory is checked again (`realpath`) right before the launch.

### Claude Code

- Started with `claude --bg "[rca <launch id>] rca launch check. Do not use tools; reply only 'ready'."` in the chosen directory, or with `--worktree` when the user picked a worktree.
- `--bg` sessions run under Claude Code's background supervisor. They don't inherit the environment, and `--session-id` can't be set. The marker in the first prompt is therefore how the daemon recognizes them. `UserPromptSubmit` with the marker binds the launch: if it is `starting` and the session is not in an unsafe mode, the session is created rc on and the real prompt and attachments are queued. Anything else blocks.
- The bind turn is not mirrored. Its `Stop` hook receives the real prompt.
- If the daemon can't be reached, the hook client blocks a marked prompt instead of letting it run unattended.
- A launch that is not bound within 2 minutes fails, and the daemon runs `claude stop <short id>`.
- "End" from a device stops the current turn, sets rc off and runs `claude stop`. The app shows `claude attach <short id>` so the session can be continued at the PC.

### Codex

- Started with `codex exec --skip-git-repo-check [--worktree] [-s workspace-write] "<marked confirmation>"`. The sandbox flag is added only when the user's `~/.codex/config.toml` doesn't set `sandbox_mode`, so the session doesn't end up read-only.
- Binding works as for Claude. The bind turn's `Stop` hook returns at once so that `exec` exits, and the thread stays on the resident app-server (`phase = resident`).
- Later instructions for an idle thread whose `Stop` hook isn't waiting: the daemon sends a marked resume confirmation with `codex queue --thread <id> --message "[rca-wake <id>] ..." --resume`, then delivers the real instruction in that turn's `Stop` hook. Only one wake is in flight per thread. A wake that doesn't start a turn within 2 minutes is withdrawn.
- After a daemon restart, leftover `exec` processes (identified by the marker in their command line) are terminated, and a wake is sent to re-sync bound sessions.
- The app shows `codex resume <thread id>` for continuing at the PC.

### Limits

- At most `maxLaunched` (default 5) device-launched sessions may be starting or connected at the same time. The app lists them and can end several at once.
- A launch whose command reached the daemon more than `staleThreshold` (default 10 min) after the user tapped Launch is refused.

## Mirroring

| Source | Event |
| --- | --- |
| `UserPromptSubmit` (PC input) | `message.user {origin: pc}` |
| Instruction delivered from a device | `message.user {origin: device, device}` |
| `PreToolUse` | `tool.started {tool_use_id, name, input, summary, diff?}` |
| `PostToolUse` | `tool.finished {tool_use_id, ok, excerpt?, image?}` |
| `PermissionRequest` | `approval.requested {...}` ([05-protocol](05-protocol.md)) |
| `Stop` | `message.assistant {final: true, markdown}` |
| Transcript tail | `message.assistant {final: false, markdown}` for assistant text between tool calls |
| `Notification`, state changes | `notice {...}`, `session.updated {...}` |

- **Diffs.** For `Edit` and `MultiEdit` the daemon reads the target file at `PreToolUse` time and computes a unified diff with 3 lines of context. For `Write` the diff is against the current file, if any. For Codex `apply_patch` the patch itself is used. Diffs over 256 KiB are replaced by a per-file summary (`+n −m`).
- **Output excerpts.** For `Bash`, the last 40 lines (at most 8 KiB) of combined output. For other tools a short summary. Excerpts are masked like all other text.
- **Images produced or read by the agent.** When `Read` or `view_image` reads an image file, or a tool result contains an image, the daemon attaches a downscaled JPEG (long edge 1024 px) to `tool.finished`.
- **Transcript tail.** Claude's `transcript_path` (JSONL) and Codex's rollout are read incrementally from the last offset for assistant text blocks. These formats are not stable contracts. If parsing fails, intermediate text is skipped and the final reply from `Stop` is still shown.
- Mirroring at subagent level is condensed to one line per tool.

## Attachments

Hook results can carry only text, so images reach the agent as files ([ADR-0006](../adr/0006-attachments-as-files.md)).

- The device downsizes images before upload (07). The daemon stores each file under `~/Library/Application Support/rca/attachments/<session or launch>/<id>.<ext>` (directory `0700`) after checking its size, type and SHA-256.
- The delivered instruction ends with a block such as:

  ```
  [rca] Attached images (view them before answering):
  - /Users/me/Library/Application Support/rca/attachments/claude-1234/01J....jpg
  ```

- Claude reads them with `Read`. rca's `PreToolUse` hook allows `Read` of exactly the listed paths for that session, so no permission prompt appears even though they are outside the project. Codex reads them with `view_image`.
- For Codex there is also a native image input: `codex exec --image` at launch, and `localImage` in the app-server protocol. `Stop` hook feedback carries only text, so instructions delivered there list the files for `view_image`; `--image` is used for the first prompt of a session launched from a device.
- Attachments are deleted 7 days after their session closes, and at the latest after 30 days.

## Coexistence

The plugins of rca and of other hook-based bridges can be installed side by side. Their hooks do nothing for sessions they don't own. One session should not be connected to two bridges at once, because both would wait in `Stop`. `rca doctor` warns when it finds another bridge's plugin.
