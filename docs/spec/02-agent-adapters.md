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

Codex runs hooks as children of its app-server: one in the same process (`codex exec`, and the TUI unless it uses a resident app-server), a resident one shared by TUIs, or the subprocess the desktop app manages. They get that app-server's environment, which is the terminal's only when the app-server was started from it. Because `rca` is a single native binary, the plugin's launcher only has to find it. It tries fixed places first, in order `RCA_BIN`, the copy inside the Mac app (`/Applications/RCA for Mac.app/Contents/Helpers/rca`, then the same under `~/Applications`), `~/.local/bin`, `/opt/homebrew/bin`, `/usr/local/bin` and `~/.cargo/bin`, and `PATH` last. Only an absolute path to an executable regular file counts, and a directory counts only if it is absolute (empty and relative `PATH` entries, or an unset `HOME`, are skipped rather than read as `/`), so a project's own `bin/rca` can't run as the hook. The Claude Code plugin's launcher works the same way. No runtime manager lookup is needed. If it finds none, the hook exits 0 and prints nothing.

Differences from Claude Code:

| Hook | Difference |
| --- | --- |
| `UserPromptSubmit` | rca's skills arrive as `$rca:on` (TUI) or as a link to `SKILL.md` (desktop app). A link counts only when the whole prompt is exactly one Markdown link `[label](path)` with an absolute path, and that path, resolved, is the `SKILL.md` of a skill of the plugin the hook runs from (`PLUGIN_ROOT`, also resolved); a label that names a skill (`$rca:off`) must name that same skill; the hook client checks this and names the command in the input for the daemon. Codex has no `UserPromptExpansion`, so each input is handled once, without the `prompt_id` de-duplication of Claude Code. Input with the same `turn_id` as the running turn is more input for that turn. |
| `PreToolUse` / `PostToolUse` | Same. Tools include `Bash` (`tool_input.command`), `apply_patch` (`tool_input.command` holds the patch, which is shown as a diff), `view_image` and MCP tools. `tool_use_id` looks like `exec-<uuid>`. `tool_response` is plain text: the command's output for `Bash`, and for `apply_patch` a text that starts with `Exit code: N`, which decides `ok` (the hook client keeps that line when it cuts the text down). |
| `PermissionRequest` | Same, but there is no `tool_use_id` and no `permission_suggestions`. A request to rerun a command outside the sandbox follows its own `PreToolUse`, and its `tool_input` adds `description` (the model's reason) to the call's input, so it is linked to a call whose input fields it all carries. Codex rejects `updatedPermissions`, so devices are offered only Allow and Deny, and the app says that Allow applies to that request only; an "allow for this session" that arrives anyway is applied as allow-once, recorded and shown as a plain allow, and the result says "no session-wide rule is available for this request; allowed once". The approval carries the request's `cwd`, which the app shows, and points out when it is outside the session's directory (compared by path components as written, so a subdirectory is inside and a symlink into the project counts as outside). If the organization's rules require a human approval for a command, Codex still asks at the PC after an allow. A request handed back goes to Codex, whose policy decides it there: by its automatic review (`auto_review`) or by asking at the PC. The app shows it as handed back to the PC. |
| `Stop` | Same. With `decision: "block"`, Codex continues the same `turn_id` with `reason` as feedback (shown in the rollout as a `<hook_prompt>` user item), and the next `Stop` has `stop_hook_active: true`. Another trusted `Stop` hook can still end the turn and drop that feedback, so a delivered instruction is only `sent` at first (see Delivery path). |
| `Interrupt` | Codex only (Esc, the stop button in the desktop app, or `turn/interrupt` on the app-server). A running turn ends, a stopping turn is confirmed stopped, an idle wait just ends, and open approvals are closed on devices. Codex runs the hook after the turn is detached, so a newer turn may already be running: an `Interrupt` whose `turn_id` names an earlier turn than the current one is ignored before it changes anything (its `permission_mode` and rollout included). `turn_id`s are UUIDv7, so their order is their start order; one that names a newer turn is that turn's, which the daemon didn't see start: it starts that turn and ends it. A `Stop` of a turn an `Interrupt` ended, handled late, ends nothing. Input whose `turn_id` names an earlier turn (its hook handled late) starts and settles nothing, an rca command included: what came after it stands. Likewise a `$rca:on` typed before the latest `$rca:off` (by `turn_id`, or within one turn by the order the hooks reached the daemon), handled after it because its sandbox read took longer, leaves rc off. A turn the daemon didn't see start is known by the `turn_id` of its first hook, its `Stop` included. |
| `SessionEnd` | Arrives about a minute after the TUI closes (`reason: "other"`). The resident app-server keeps the thread. |
| `Notification` | Not available. |

- Hook timeouts: Codex accepts 691200 s for `PermissionRequest` and `Stop`, and clamps `Interrupt` and `SessionEnd` to 3 s, so the plugin sets 3 s for those. Hook inputs have `turn_id` in place of `prompt_id`, and `model`.
- **Sandbox.** Codex's `permission_mode` reflects only the approval policy (`never` → `bypassPermissions`), and no hook input carries the sandbox (checked in 0.177.4: not `SessionStart`, `UserPromptSubmit`, `PermissionRequest` or the tool hooks). So the daemon reads the latest `turn_context` from the rollout file the current hook names (`transcript_path`, the last 8 MiB, read backwards): its `sandbox_policy.type`, `permission_profile` and `file_system_sandbox_policy`. The file is opened without blocking and read only if it is a regular file, and the read happens off the engine lock with a 2-second limit, so a bad path can't stall the daemon. Reads of one rollout run one at a time (sandbox reads apart from transcript reads), and at most 8 rollout and transcript reads run at once: one that doesn't finish keeps its place until it does, so the reads after it wait within their own limit rather than pile up. It is read for `on` and for every hook of a connected session (any hook that shows an unsafe or unverifiable sandbox turns rc off before it is handled), and again right before an instruction is offered to the waiting `Stop` hook, right before it is handed over, and right before a device's allow is returned to the waiting `PermissionRequest`. `danger-full-access`, a disabled permission profile, or unrestricted file-system access counts as unsafe, and so does a restricted file system whose rules allow writing from `/` down: a writable `root` entry, a writable path that is `/` once `//`, `.` and `..` are resolved by its text, the working directory when that is `/`, or a writable entry of a kind rca can't classify. Only settings known to keep a sandbox count as one: `sandbox_policy.type` `workspace-write` or `read-only`, a `managed` permission profile with `restricted` file-system access, and a `restricted` `file_system_sandbox_policy`; any other value (such as `external-sandbox`) can't be verified. **The check fails closed**: a session whose sandbox can't be verified (no rollout, as with `--ephemeral`; a file that can't be read; no `turn_context` with sandbox settings; a newest `turn_context` that can't be parsed, which an older one doesn't stand in for; a setting rca doesn't know, or one that is there in another shape; a read that takes too long, or can't start in time) is treated like one without a sandbox, and `codex.sandbox_unknown` is logged. A last line still being written (no newline yet) is left out. `on` is refused ("rca can't verify this Codex session's sandbox (for example an --ephemeral session), so remote control stays off"), and a connected session is turned off with a `session.unsafe_mode` notice. A device's allow counts only after the last read: until then it isn't recorded or shown as decided, and it goes through only while rc is still on from the same `on`, its turn is still the current one (not ended by an interrupt), the read was of the session's current rollout, the sandbox holds, the hook's wait hadn't ended by the end of the read, and the decision was recorded. A turn stopped meanwhile gets a denial with the stop message. Otherwise the request is handed back (`approval.resolved` `handed_back`) and Codex asks at the PC; so it is too when the hook goes away during the read.
- Switching conversations in the TUI (`/new`, `/resume`) fires no hook. The old session stays rc on, but no wait will come. Instructions for it get "Codex is not waiting for remote instructions".
- **Delivery path** ([Q3](../open-questions.md), resolved). Instructions for a session whose `Stop` hook waits are returned as `Stop` hook feedback (`decision: "block"`, `reason` = `[rca] ` + the text). Codex acts on it like a user request and continues the same turn, so the turn, its approvals and a stop all work as for Claude Code, and nothing is needed besides the hook. Once the hook client has taken it, the instruction is `sent`, not yet `delivered`: Codex may still drop it if another `Stop` hook ends the turn. The session's next hooks settle it, against the `turn_id` of the `Stop` hook that took it. A `PreToolUse`, `PostToolUse` or `PermissionRequest` of that turn, or its next `Stop` with `stop_hook_active: true`, shows Codex went on with it: `delivered`. A `UserPromptSubmit` of another turn, that turn's `Stop` without `stop_hook_active`, or `SessionEnd` shows it didn't: `discarded`, with a reason, and the user can send it again. Hooks of other turns (a late one from an earlier turn) settle nothing. An `Interrupt` leaves it `unknown`. `codex queue --thread <id> --message <text> --resume` starts a real user turn instead (`UserPromptSubmit` fires, as for input at the PC), but only while a resident app-server holds the thread; it is used only to wake idle threads of sessions launched from a device (below).

## Launching sessions from a device

A device can start a new session in a directory that the user has already used with that agent ([05-protocol](05-protocol.md#launching)). The daemon starts the agent's own command for it, and the new session is connected from its first prompt. Launch commands come only over a channel, never in a sealed push.

### Candidates

Candidates are the working directories found in the agent's own session history, newest first:

- Claude Code: the transcripts under `~/.claude/projects/` (or `$CLAUDE_CONFIG_DIR/projects/`). For each project directory the newest transcript gives the directory (the `cwd` of its first record that has one) and the time it was last used (its modification time).
- Codex: the rollouts under `~/.codex/sessions/` (or `$CODEX_HOME/sessions/`), newest first: the `cwd` of each rollout's `session_meta`, and the rollout's modification time. The newest 2,000 rollouts are read.

A directory is a candidate only if it still exists, is a directory and isn't `/` or the home directory. Directories the agents made for worktrees (under a `.claude/worktrees/` directory, or under `$CODEX_HOME/worktrees/`) are left out. `git` says whether the directory is in a Git work tree (a `.git` in it or above it). The history is read off the engine lock, with a 5-second limit. Free-form paths are not accepted: `launch.start` names a candidate, which is looked up again in the history and then resolved (`realpath`) right before the agent starts; the agent starts in the resolved directory, which must still be a directory.

### Launch ids and markers

Each launch gets an id of 8 random lowercase letters and digits (base32). The first prompt of a launched session carries a **marker**, `[rca <launch id>]`, and a Codex resume confirmation carries `[rca-wake <wake id>]` (same form). A prompt is *marked* when it starts with either form. Marked prompts are rca's own: they are never mirrored, and a `UserPromptSubmit` with a marked prompt that doesn't match what the daemon expects (an unknown, failed, used or withdrawn id, another agent, a session the daemon already has) is blocked (`decision: "block"`) so the model never sees it. If the daemon can't be reached, the hook client blocks a marked prompt instead of letting it run unattended.

**Binding.** A `UserPromptSubmit` whose prompt carries the marker of a `starting` launch of that agent, for a session the daemon doesn't know yet, binds the launch. The session must not be in an unsafe mode, and a Codex session's sandbox must verify, as for `on` ([06-security](06-security.md#unsafe-modes)); otherwise the prompt is blocked, the launch fails and the agent is stopped as below. On success the daemon creates the session with surface `launched`, created by the device, rc on (epoch 1), and queues the launch's prompt as its first instruction, under the `command_id` of `launch.start` (its `prompt.state` events follow). The session's `cwd` is the hook's (for a worktree, the worktree's directory). The bind turn is like the turn after `on`: it is not mirrored, its tool calls are denied ("rca launch check: no tools"), and its reply is not shown. The real prompt is never delivered before the launch is bound.

A launch that is not bound within 2 minutes fails ("not confirmed in time"), and the daemon stops what it started.

### Claude Code

- Started with `claude --bg [--worktree] "[rca <launch id>] rca launch check. Do not use tools; reply only 'ready'."`, in the chosen directory, with stdin closed. `--worktree` is accepted only for a Git directory: in any other, `claude --bg --worktree` still prints an id and the session fails before its first hook.
- `--bg` prints `backgrounded · <short id>` on stdout and exits 0. The short id is the first 8 characters of the session id; the daemon keeps it for `claude stop` and `claude attach`. When `--bg` exits otherwise, the launch fails at once with the first line of its error output (for example "Workspace not trusted. Run `claude` in <dir> once and accept the trust prompt, then retry.": Claude Code refuses `--bg` in a directory whose workspace trust wasn't accepted).
- `--bg` sessions run under Claude Code's background service. They don't get the environment of the command that started them (they get the service's), and `--session-id` is ignored. The marker in the first prompt is therefore how the daemon recognizes them, and they reach the daemon only at the default control socket path ([01-architecture](01-architecture.md#local-control-socket)).
- With `--worktree` the session runs in `<dir>/.claude/worktrees/<name>`.
- The bind turn's `Stop` hook receives the real prompt at once, or waits like any `Stop` of an rc on session when there is none.
- If the launch fails after `--bg` succeeded, the daemon runs `claude stop <short id>`.
- **End**: the daemon stops the current turn (tools are denied from then on), sets rc off (which releases a waiting `Stop` hook) and runs `claude stop <short id>`. `claude stop` keeps the conversation (and a worktree): `SessionEnd` arrives and closes the session, and `claude attach <short id>` opens it again at the PC.
- **Open on Mac**: `claude attach <short id>` opens the running session in a terminal. It stays connected: typing there ends the wait for the device, as at any PC.

### Codex

- Started with `codex exec --skip-git-repo-check [--worktree] [-s workspace-write] -C <dir> "[rca <launch id>] rca launch check. Do not use tools; reply only 'ready'."`, in the chosen directory, with stdin closed. The sandbox flag is added only when `$CODEX_HOME/config.toml` doesn't set `sandbox_mode`, so the session doesn't end up read-only. `--worktree` is accepted only for a Git directory; the session then runs in a worktree under `$CODEX_HOME/worktrees/`.
- `exec` runs its own app-server, and the hooks of its turn are its children, with the daemon's environment. The bind turn's `Stop` hook returns at once with no output, so that `exec` exits (`phase = exec` until then). If `exec` exits before the launch is bound, the launch fails with the last line of its error output (for example "Not logged in").
- After `exec` exits the thread is idle and not held by any process (`phase = resident`). Instructions for a launched Codex session whose `Stop` hook isn't waiting are delivered by **waking** it: the daemon makes sure Codex's local app-server daemon runs (`codex app-server daemon start`, which does nothing when it already runs), then sends `codex queue --thread <thread id> --message "[rca-wake <wake id>] rca resume check. Do not use tools; reply only 'ready'." --resume` from the session's directory. The local app-server resumes the thread and runs the message as a user turn (`UserPromptSubmit` fires). That turn is handled like the bind turn (not mirrored, no tools), and its `Stop` hook receives the first queued instruction; later `Stop` hooks wait as usual, on the local app-server. Hooks there get that app-server's environment.
- One wake is in flight per session. A wake that doesn't start a turn within 2 minutes is withdrawn: its marker is no longer accepted, the instructions stay queued, devices get a `launch.wake_failed` notice, and the next instruction sends a new wake. When `codex queue` reports that it could not resume the thread, the wake fails the same way at once. A message `codex queue` queued but couldn't resume stays in Codex's queue and runs at the thread's next resume, where its stale marker is blocked.
- **End**: the daemon stops the current turn, sets rc off (which releases a waiting `Stop` hook), and terminates `exec` if it still runs. The thread stays in Codex's history; the session stays rc off until it closes as idle ([03-session-lifecycle](03-session-lifecycle.md)).
- **Open on Mac**: `codex resume <thread id>`. End the session first: while rc is on, its `Stop` hook may be waiting on the local app-server.

### Limits

- At most `maxLaunched` (default 5) launches may be counting at once: those `starting`, and those bound whose session is active with rc on. A `launch.start` beyond that is refused (`limit`). The app lists launched sessions and can end several at once.
- A `launch.start` whose `sent_at` (corrected by the channel's clock offset) is more than `staleThreshold` (default 10 min) before the daemon reads it is refused (`stale`), as are other device commands.
- `attachments` in `launch.start` are refused (`unsupported`) until attachments arrive (M10). A missing or empty `prompt` launches a session that waits for its first instruction.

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
- **Transcript tail.** Claude's `transcript_path` (JSONL) and Codex's rollout are read incrementally from the last offset for assistant text blocks. The read happens before the hook, off the engine lock (only regular files, with a 2-second limit, one at a time per file, like the rollout's sandbox reads), and is applied only if the offset is still the session's; otherwise the next hook reads again. For `on`, the last exchange and the starting offset are read the same way; without that read, mirroring starts at the end of the file as the next hook finds it. These formats are not stable contracts. If parsing fails, intermediate text is skipped and the final reply from `Stop` is still shown.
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
