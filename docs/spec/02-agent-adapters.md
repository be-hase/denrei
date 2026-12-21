# 02. Agent adapters

Related ADRs: [0001](../adr/0001-attach-via-hooks.md), [0006](../adr/0006-attachments-as-files.md)

denrei never runs an agent itself. It connects to Claude Code and Codex conversations through plugin hooks, and relays between those hooks and the devices. The agent's own permission settings and sandbox stay in force. Sessions in unsafe modes are refused ([06-security](06-security.md#unsafe-modes)).

The hook behaviors described here are checked on real builds of Claude Code and Codex at each milestone. The results, with the versions checked, are recorded in [open-questions](../open-questions.md).

## Common rules

- One agent session (Claude `session_id`, Codex thread ID) is one denrei session. Turning rc on again reuses it, and the devices keep its history.
- Instructions from devices are queued per session (FIFO). They are delivered one at a time, only while the agent is waiting in its `Stop` hook ([03-session-lifecycle](03-session-lifecycle.md)). The result of `prompt.send` tells the device which case applies:

  | Result message | When |
  | --- | --- |
  | "delivering" | A `Stop` hook is waiting and takes it now |
  | "queued; will be delivered when the current turn ends (n in queue)" | A turn is running or stopping |
  | "queued; resuming the Codex session to deliver it" | A launched Codex session is idle and is woken ([Codex](#codex-1) under launching) |
  | "queued, but the agent is not waiting for remote instructions; it will be delivered when its next turn ends" | The session is idle and no `Stop` hook is waiting: it was left with Esc, its wait timed out, or the conversation was switched |

- Every delivered instruction starts with the prefix `[denrei] ` so it can be told apart in the terminal, where Claude Code shows it as "Stop hook error: …" (it is not an error) and the Codex TUI shows it as hook feedback.
- Hooks of sessions that are not connected return immediately with no output. There are two exceptions: a session that is stopping keeps denying tools until it has stopped, and reads of denrei's attachment files are checked in every session ([Attachments](#attachments)).
- The waits use the settings `approvalWait` and `stopWait` ([03-session-lifecycle](03-session-lifecycle.md#settings) lists them with their configuration keys and limits).

## Plugins and the hook launcher

Each plugin's hooks run its `bin/denrei-hook <event>`, a small shell script that finds the `denrei` binary and runs `denrei hook --agent claude|codex <event>`. Hooks may run without the terminal's environment (Codex runs them as children of its app-server, [Codex](#codex)), so the launcher doesn't depend on `PATH` alone. Because `denrei` is a single native binary, no runtime manager lookup is needed. The launcher tries, in order:

1. `DENREI_BIN`
2. the copy inside the Mac app, `/Applications/denrei for Mac.app/Contents/Helpers/denrei`, then the same under `~/Applications`
3. `~/.local/bin/denrei`, `/opt/homebrew/bin/denrei`, `/usr/local/bin/denrei` and `~/.cargo/bin/denrei`
4. each `PATH` entry

Only an absolute path to an executable regular file counts. A directory counts only if it is absolute: empty and relative `PATH` entries, or an unset `HOME`, are skipped rather than read as `/`. So a project's own `bin/denrei` can't run as the hook. If the launcher finds none, it reads its input, exits 0 and prints nothing, and the agent behaves as if the plugin weren't there. `denrei doctor` reports which binary the launchers would run.

The commands and skills themselves (`plugins/claude/commands/*.md`, `plugins/codex/skills/*/SKILL.md`) hold no logic. Their text reaches the model only when the hook let the input through: after a successful `on`, together with the hook's added context, or when the hook didn't run at all (no binary found, or the plugin's hooks not running or, for Codex, not trusted). For `off` and `status` that text says that denrei could not handle the command.

### Plugin versions

Each plugin has a version, in its manifest (`.claude-plugin/plugin.json`, `.codex-plugin/plugin.json`). Its launcher holds the same version and passes it to `denrei hook` as `DENREI_PLUGIN_VERSION`, an environment variable, so a `denrei` that doesn't know it runs the hook as before. The hook client sends it with the hook (`plugin` in the hook request, [01-architecture](01-architecture.md#local-control-socket)), and the daemon keeps the version of each agent's latest hook, in memory, with its time.

- **What the daemon needs.** The daemon has a minimum plugin version (`MIN_PLUGIN_VERSION` in `denrei-daemon`, 0.1.0 today): the oldest plugin whose hooks it serves in full. It is raised only when the hooks change in a way the daemon needs, such as a hook event it relies on or something more the launcher passes, not with every release of the plugins. A test checks that each launcher's version is its manifest's, and that neither is below the minimum.
- **No version.** A hook that reports none, or one that isn't `MAJOR.MINOR.PATCH` (a `-` or `+` suffix aside), counts as 0.1.0: the launchers pass the version from 0.1.0 on. A `denrei` older than the daemon between the launcher and the daemon (one `DENREI_BIN` names, say) doesn't send it either.
- **What is shown.** When the latest hook of an agent came from a plugin below the minimum, `denrei status` and `denrei doctor` say so, naming the plugin, its version and the minimum, and the Mac app's menu says "Update denrei's Claude Code plugin" or "Update denrei's Codex plugin". `denrei doctor` also shows the version of each agent's latest hook ([08-setup-and-operations](08-setup-and-operations.md#denrei-doctor)). Sessions started before the plugin was updated keep its old hooks, so the latest hook may come from either until they are restarted.
- **Never in the way.** A hook is served the same whatever version it reports: the version is only shown.

## Claude Code

The plugin's commands are `/denrei:on`, `/denrei:off` and `/denrei:status`. Plugin commands are namespaced, so `/denrei` alone is an unknown command. `/rc` is taken by Claude Code's own Remote Control.

| Hook | Behavior while rc is on |
| --- | --- |
| `UserPromptExpansion` | Receives denrei's commands in the terminal (`command_name` is `denrei:on`, `denrei:off` or `denrei:status`). A successful `on` is **not** blocked. It returns `hookSpecificOutput.additionalContext` asking Claude to answer one line without using tools. The turn then ends, and its `Stop` hook starts waiting, so the phone can talk to the session right away. A failed `on`, `off` and `status` return `decision: "block"` with the result as `reason`, so nothing goes to the model. |
| `UserPromptSubmit` | Handles denrei's commands when they arrive here unexpanded (Claude Desktop, `claude -p`). In the terminal the same input arrives after `UserPromptExpansion` with the same `prompt_id`, and that second copy is ignored. Other input is mirrored as a PC prompt (only `source: user`). The same `prompt_id` while a turn is running means more input for the running turn: it is mirrored, but no new turn starts. A new `prompt_id` starts a new turn, which also ends the previous one. Background task notifications (`prompt` starts with `<task-notification>`) are not user input and are not mirrored; one that arrives between turns starts a turn (see [Subagents and background tasks](#subagents-and-background-tasks)). **If a `Stop` hook of this session is waiting, the wait ends at once**, so typing at the PC takes control back. |
| `PreToolUse` | Mirrors the tool call (`tool.started`, with a diff for edits, see below). While the turn is stopping, every tool call is denied with `permissionDecision: "deny"` and the reason "Stopped from denrei. Do not use more tools; report the current state and finish." It also allows `Read` of this session's own attachment files, and denies reads of other files in the attachments directory (see [Attachments](#attachments)). |
| `PostToolUse` | Mirrors the result (`tool.finished`, with an output excerpt). This is also how a PC approval of a request that was handed back to the terminal is observed (see below). |
| `PermissionRequest` | Creates approval #n and waits for a device. In turns started from a device, where the user is probably away, the wait lasts `stopWait` (default 7 days). In turns started at the PC, it lasts until the user uses the Mac: the daemon checks every second for keyboard, mouse or trackpad input in the login session since the approval opened (`returnOnInput`; the time since the last input, from CoreGraphics), and hands the approval to the PC at the first. `approvalWait` (default 7 days) bounds it. A device decision is returned as allow or deny. "Allow for this session" returns `updatedPermissions` built from `permission_suggestions`. On timeout, input at the Mac, rc off or a lost connection, nothing is returned, and Claude shows its own prompt in the terminal; the approval can no longer be answered from devices. A stop while waiting returns deny. |
| `Stop` | Mirrors the final reply (`last_assistant_message`). The reply of the one-line turn after `on` is not mirrored. If an instruction is queued it is delivered at once. Otherwise the hook waits up to `stopWait` and returns `decision: "block"` with the instruction as `reason`, unless a background subagent still runs: then it returns at once with no output (see [Subagents and background tasks](#subagents-and-background-tasks)). Timeout, rc off and input at the PC end the wait with no output. |
| `SubagentStart` / `SubagentStop` | Keep the session's list of running subagents, which devices show. No output. |
| `Notification` | Mirrored as a notice (`agent.<notification_type>`). A `permission_prompt` notification is not mirrored while devices can answer the approval, because it duplicates the approval. An `idle_prompt` is mirrored only between turns, while no `Stop` hook waits and no background subagent runs. |
| `SessionEnd` | Closes the session and sets rc off ([03-session-lifecycle](03-session-lifecycle.md)). |

Details:

- `PermissionRequest` input has no `tool_use_id`. An approval is linked to a tool call when exactly one call that has had `PreToolUse` but no `PostToolUse` yet matches in tool name, input and `agent_id`.
- If a request was handed back to the terminal and the user allows it there, a `PostToolUse` with the linked `tool_use_id` follows. If the user denies it, **no hook fires** and the turn is interrupted. The daemon learns about it from the next `UserPromptSubmit`, closes the approval as "decided at the PC" and treats the turn as ended. Instructions queued meanwhile stay queued until the next `Stop`.
- Parallel `PermissionRequest`s: only one approval can be open on devices at a time.
  - Later ones are held, oldest first. At most 32 requests wait on devices per session; more are handed to the terminal at once.
  - When the open one is decided from a device, the next held one is shown if the same turn is still running.
  - Any other ending (timeout, rc off, a new turn, `SessionEnd`) hands all held requests to the terminal.
  - The wait time counts from when each hook arrived.
- Hooks from subagents (input has `agent_id`): their tool calls are mirrored at a lower detail level. Stops and approvals apply to them as well.
- Slash commands typed at the PC while the `Stop` hook waits are only queued by Claude Code, and no hook fires for them. The reply to `/denrei:on` therefore says: "To disconnect, press Esc to leave the wait, then `/denrei:off`."
- `continue: false` is never used to stop, because it skips the `Stop` hook and would leave the session unreachable.
- Hook timeouts in `hooks/hooks.json`: `PermissionRequest` and `Stop` are 691200 s (8 days), longer than the longest configurable wait (7 days), so the daemon's deadline always ends the wait first. `UserPromptExpansion`, `UserPromptSubmit`, `PreToolUse` and `PostToolUse` are 30 s, and `SubagentStart`, `SubagentStop`, `Notification` and `SessionEnd` 10 s. The long hooks show a `statusMessage`: "denrei: waiting for a decision from your device" (`PermissionRequest`) and "denrei: waiting for your phone (Esc to leave)" (`Stop`).
- A `permission_mode` of `bypassPermissions` refuses `on` ("denrei: not turned on. This session bypasses permission prompts (bypassPermissions), …"). After rc on, the same mode in any hook input turns rc off with a `session.unsafe_mode` notice to the devices. Both apply unless `attach.allow_unsafe_modes` is set ([06-security](06-security.md#unsafe-modes)).
- Claude Code "channels" (MCP push into a running session) could deliver instructions to an idle session. Organizations can disable them. Where they are available they could also reach a session with no waiting `Stop` hook, so this stays an open question rather than a requirement.

## Codex

The plugin uses skills: `$denrei:on`, `$denrei:off`, `$denrei:status`. Each skill sets `allow_implicit_invocation: false`, so the model never invokes one by itself. The repository's Codex marketplace is `.agents/plugins/marketplace.json` (Codex prefers it to `.claude-plugin/marketplace.json`, which lists the Claude Code plugin), so `codex plugin marketplace add be-hase/denrei` and `codex plugin add denrei@denrei` install `plugins/codex`.

Codex runs plugin hooks only after the user trusts them (at TUI start or with `/hooks`, and in the desktop app's hook review screen). Trust is stored per hook with a hash of its definition, so the hooks have to be trusted again after a plugin update changes them. When `codex` is on `PATH`, `denrei doctor` asks `codex app-server` for the hooks of the current directory (`hooks/list`) and warns when the plugin is not installed or any of its hooks is not trusted. Hooks can differ by project, since a project can have its own `.codex` hooks.

Codex runs hooks as children of its app-server: one in the same process (`codex exec`, and the TUI unless it uses a resident app-server), a resident one shared by TUIs, or the subprocess the desktop app manages. They get that app-server's environment, which is the terminal's only when the app-server was started from it. The plugin's launcher therefore looks for `denrei` in fixed places first ([Plugins and the hook launcher](#plugins-and-the-hook-launcher)).

Differences from Claude Code:

| Hook | Difference |
| --- | --- |
| `UserPromptSubmit` | denrei's skills arrive as `$denrei:on` (TUI) or as a link to `SKILL.md` (desktop app). A link counts only when the whole prompt is exactly one Markdown link `[label](path)` with an absolute path, and that path, resolved, is the `SKILL.md` of a skill of the plugin the hook runs from (`PLUGIN_ROOT`, also resolved). A label that names a skill (`$denrei:off`) must name that same skill. The hook client checks the link and names the command in the input for the daemon. Codex has no `UserPromptExpansion`, so each input is handled once, without the `prompt_id` de-duplication of Claude Code. Input with the same `turn_id` as the running turn is more input for that turn. |
| `PreToolUse` / `PostToolUse` | Same. Tools include `Bash` (`tool_input.command`), `apply_patch` (`tool_input.command` holds the patch, which is shown as a diff), `view_image` and MCP tools. `tool_use_id` looks like `exec-<uuid>`. `tool_response` is plain text: the command's output for `Bash`, and for `apply_patch` a text that starts with `Exit code: N`, which decides `ok` (the hook client keeps that line when it cuts the text down). |
| `PermissionRequest` | Same, but there is no `tool_use_id` and no `permission_suggestions` (details below the table). |
| `Stop` | Same. With `decision: "block"`, Codex continues the same `turn_id` with `reason` as feedback (shown in the rollout as a `<hook_prompt>` user item), and the next `Stop` has `stop_hook_active: true`. Another trusted `Stop` hook can still end the turn and drop that feedback, so a delivered instruction is only `sent` at first (see [Delivery path](#delivery-path)). |
| `Interrupt` | Codex only (Esc, the stop button in the desktop app, or `turn/interrupt` on the app-server). A running turn ends, a stopping turn is confirmed stopped, an idle wait just ends, and open approvals are closed on devices. Codex runs the hook after the turn is detached, so a newer turn may already be running (see **Turn order** below the table). |
| `SessionEnd` | Arrives about a minute after the TUI closes (`reason: "other"`). The resident app-server keeps the thread. |
| `Notification` | Not available. |
| A subagent's hooks | A subagent's `PreToolUse`, `PostToolUse` and `PermissionRequest` come in its parent's session, with the subagent's own `turn_id`, its `agent_id`, and its own rollout as `transcript_path`. As a hook with `agent_id` arrives, before anything is read for it, the daemon makes it a hook of the session's turn at that moment, which waits for the subagent: its `turn_id` is read as that turn's, so one handled after that turn ended is a late hook of it like any other. The session's rollout stays its own agent's. A subagent's sandbox is read from its own rollout, the one its tools run in, and its hooks are checked against that alone (the session's is checked from its own agent's hooks, and before each delivery): one that is off or can't be verified sets rc off as for the session's, and an allow of a subagent's request is checked against that rollout right before it is handed over. `SubagentStart` and `SubagentStop` come the same way and are handled as for Claude Code, but the plugin doesn't register them ([Q17](../open-questions.md#q17-codex-subagent-hooks-in-the-plugin)). |

- **Approvals.** A Codex `PermissionRequest` differs from Claude Code's in these ways:
  - **Linking.** A request to rerun a command outside the sandbox follows its own `PreToolUse`, and its `tool_input` adds `description` (the model's reason) to the call's input. So it is linked to a call whose input fields it all carries.
  - **Allow once only.** Codex rejects `updatedPermissions`, so devices are offered only Allow and Deny, and the app says that Allow applies to that request only. An "allow for this session" that arrives anyway is applied as allow-once, recorded and shown as a plain allow, and the result says "no session-wide rule is available for this request; allowed once".
  - **Working directory.** The approval carries the request's `cwd`, which the app shows, and points out when it is outside the session's directory (compared by path components as written, so a subdirectory is inside and a symlink into the project counts as outside).
  - **Organization rules.** If the organization's rules require a human approval for a command, Codex still asks at the PC after an allow.
  - **Handed back.** A request handed back goes to Codex, whose policy decides it there: by its automatic review (`auto_review`) or by asking at the PC. The app shows it as handed back to the PC.
- **Turn order.** `turn_id`s are UUIDv7, so their order is their start order.
  - An `Interrupt` whose `turn_id` names an earlier turn than the current one is ignored before it changes anything (its `permission_mode` and rollout included).
  - An `Interrupt` whose `turn_id` names a newer turn is that turn's, which the daemon didn't see start: it starts that turn and ends it.
  - A `Stop` of a turn an `Interrupt` ended, handled late, ends nothing.
  - Input whose `turn_id` names an earlier turn (its hook handled late) starts and settles nothing, a denrei command included: what came after it stands.
  - Likewise a `$denrei:on` typed before the latest `$denrei:off` (by `turn_id`, or within one turn by the order the hooks reached the daemon), handled after it because its sandbox read took longer, leaves rc off.
  - A turn the daemon didn't see start is known by the `turn_id` of its first hook, its `Stop` included.
- Hook timeouts: Codex accepts 691200 s for `PermissionRequest` and `Stop`, and clamps `Interrupt` and `SessionEnd` to 3 s, so the plugin sets 3 s for those. Hook inputs have `turn_id` in place of `prompt_id`, and `model`.
- Switching conversations in the TUI (`/new`, `/resume`) fires no hook. The old session stays rc on, but no wait will come. Instructions for it are queued with "queued, but the agent is not waiting for remote instructions; it will be delivered when its next turn ends" ([Common rules](#common-rules)).

#### Sandbox

Codex's `permission_mode` reflects only the approval policy (`never` → `bypassPermissions`), and no hook input carries the sandbox (checked in 0.177.4: not `SessionStart`, `UserPromptSubmit`, `PermissionRequest` or the tool hooks). So the daemon reads the sandbox from the rollout file. None of the reads or checks below happen when `attach.allow_unsafe_modes` is set ([06-security](06-security.md#unsafe-modes)).

- **What is read.** The latest `turn_context` from the rollout file the current hook names (`transcript_path`, the last 8 MiB, read backwards): its `sandbox_policy.type`, `permission_profile` and `file_system_sandbox_policy`. A last line still being written (no newline yet) is left out.
- **How it is read.** The file is opened without blocking and read only if it is a regular file. The read happens off the engine lock with a 2-second limit, so a bad path can't stall the daemon. Reads of one rollout run one at a time (sandbox reads apart from transcript reads), and at most 8 rollout and transcript reads run at once: one that doesn't finish keeps its place until it does, so the reads after it wait within their own limit rather than pile up.
- **When it is read.** It is read for `on` and for every hook of a connected session (any hook that shows an unsafe or unverifiable sandbox turns rc off before it is handled). It is read again right before an instruction is offered to the waiting `Stop` hook, right before it is handed over, and right before a device's allow is returned to the waiting `PermissionRequest`.
- **Unsafe.** `danger-full-access`, a disabled permission profile, or unrestricted file-system access counts as unsafe. So does a restricted file system whose rules allow writing from `/` down: a writable `root` entry, a writable path that is `/` once `//`, `.` and `..` are resolved by its text, the working directory when that is `/`, or a writable entry of a kind denrei can't classify.
- **Sandboxed.** Only settings known to keep a sandbox count as one: `sandbox_policy.type` `workspace-write` or `read-only`, a `managed` permission profile with `restricted` file-system access, and a `restricted` `file_system_sandbox_policy`. Any other value (such as `external-sandbox`) can't be verified.
- **The check fails closed.** A session whose sandbox can't be verified is treated like one without a sandbox, and `codex.sandbox_unknown` is logged. That covers:
  - no rollout, as with `--ephemeral`
  - a file that can't be read
  - no `turn_context` with sandbox settings
  - a newest `turn_context` that can't be parsed, which an older one doesn't stand in for
  - a setting denrei doesn't know, or one that is there in another shape
  - a read that takes too long, or can't start in time

  `on` is refused ("denrei can't verify this Codex session's sandbox (for example an --ephemeral session), so remote control stays off"), and a connected session is turned off with a `session.unsafe_mode` notice.
- **A device's allow** counts only after the last read. Until then it isn't recorded or shown as decided. It goes through only while all of these hold:
  - rc is still on from the same `on`
  - its turn is still the current one (not ended by an interrupt)
  - the read was of the session's current rollout
  - the sandbox holds
  - the hook's wait hadn't ended by the end of the read
  - the decision was recorded

  A turn stopped meanwhile gets a denial with the stop message. Otherwise the request is handed back (`approval.resolved` `handed_back`) and Codex asks at the PC; so it is too when the hook goes away during the read.

#### Delivery path

[Q3](../open-questions.md) is resolved. Instructions for a session whose `Stop` hook waits are returned as `Stop` hook feedback (`decision: "block"`, `reason` = `[denrei] ` + the text). Codex acts on it like a user request and continues the same turn, so the turn, its approvals and a stop all work as for Claude Code, and nothing is needed besides the hook.

Once the hook client has taken it, the instruction is `sent`, not yet `delivered`: Codex may still drop it if another `Stop` hook ends the turn. The session's next hooks settle it, against the `turn_id` of the `Stop` hook that took it:

- **`delivered`**: a `PreToolUse`, `PostToolUse` or `PermissionRequest` of that turn, or its next `Stop` with `stop_hook_active: true`, shows Codex went on with it.
- **`discarded`**, with a reason: a `UserPromptSubmit` of another turn, that turn's `Stop` without `stop_hook_active`, or `SessionEnd` shows it didn't. The user can send it again.
- **`unknown`**: an `Interrupt` leaves it so.
- Hooks of other turns (a late one from an earlier turn) settle nothing.

`codex queue --thread <id> --message <text> --resume` starts a real user turn instead (`UserPromptSubmit` fires, as for input at the PC), but only while a resident app-server holds the thread. It is used only to wake idle threads of sessions launched from a device (below).

## Subagents and background tasks

A session shows devices what runs besides its turn (`background` and `subagents` in [`session.updated`](05-protocol.md#events-daemon--device)), while rc is on. Both lists are kept in memory, from the hooks of the current rc epoch, and are emptied when rc goes off or the session ends. Each has at most 16 entries (background subagents listed first, so that none is left out), and a description or type is cut to 200 characters.

- **Subagents.** `SubagentStart` adds the subagent (`agent_id`, `agent_type`), unless a newer turn began after it arrived, and `SubagentStop` removes it. When a turn ends, a subagent that isn't one of its background tasks is over too.
- **Background tasks (Claude Code).** A `Stop` has `background_tasks`: what the turn left running, each with `id`, `type` (`shell` or `subagent`), `status`, `description` and, for a subagent, `agent_type`. The ones with status `running` are the session's background tasks until the next `Stop`. A background subagent's `id` is its `agent_id`, and its `SubagentStop` removes it from both lists.
- **A background subagent ends the wait.** Claude Code takes up a finished background task only once no `Stop` hook runs: the result arrives as a `UserPromptSubmit` whose `prompt` is a `<task-notification>` (with `<task-id>`, `<status>` and `<summary>`) and a new `prompt_id`, and the agent goes on with it in a turn of its own. So while a background subagent runs, the `Stop` hook returns at once instead of waiting. An instruction sent meanwhile is queued and delivered at the `Stop` of the turn the result starts. A background shell doesn't end the wait, since one may run for good (a server) and the hook would never wait again; its result is taken up after the next instruction.
- **The agent's own turns.** Between turns, a background subagent's work starts a turn: its first tool hook (it carries the subagent's `agent_id`) or the task notification of its result, whichever comes first, while no `Stop` hook waits. The turn belongs to whoever started the latest turn (its `origin`), so its approvals wait as long, and as with a turn started at the PC, queued replies (`after_seq`) to what came before are discarded. A result that comes in that turn goes on in it. The task is removed from the list, and a `notice` with code `background.done` gives its summary. An `idle_prompt` isn't mirrored while a background subagent runs.
- **Which turn a subagent's hook is of.** A Claude Code subagent's hooks carry its `agent_id` and the session's latest `prompt_id`, not the one of the turn that started it. So a task notification that comes while a turn runs or stops becomes that turn's latest prompt, and the hooks after it stay current; those that came in before it, naming the prompt before, stay current too. A background subagent's hook that arrived after its turn's `Stop`, while another one started the turn of the agent's own work, is of that turn; one that arrived before the `Stop` is of the turn that ended. So is any Claude Code hook that arrived before the `Stop` that ended the latest turn and is handled after it (its reads took a while): it starts nothing.
- **When a turn ends.** A turn's `Stop` ends what is open in it as usual, a background subagent's request included: that request goes back to the PC, and a stop asked for the turn doesn't reach the subagent's later work, which starts a turn of its own.
- **Codex.** Codex waits for its subagents within the turn that started them, so its `Stop` has no background tasks and its wait is unchanged.

## Launching sessions from a device

A device can start a new session in a directory that the user has already used with that agent ([05-protocol](05-protocol.md#launching)). The daemon starts the agent's own command for it, and the new session is connected from its first prompt. Launch commands come only over a channel, never as a sealed command through the relay.

The daemon runs the agent commands set as `launch.claude` and `launch.codex` in the configuration (absolute paths), or else the first `claude` or `codex` found in `~/.local/bin`, `/opt/homebrew/bin`, `/usr/local/bin`, then the absolute entries of its `PATH`.

### Candidates

Candidates are the working directories found in the agent's own session history, newest first:

- Claude Code: the transcripts under `~/.claude/projects/` (or `$CLAUDE_CONFIG_DIR/projects/`). For each project directory the newest transcript gives the directory (the `cwd` of its first record that has one) and the time it was last used (its modification time).
- Codex: the rollouts under `~/.codex/sessions/` (or `$CODEX_HOME/sessions/`), newest first: the `cwd` of each rollout's `session_meta`, and the rollout's modification time. The newest 2,000 rollouts are read.
- Only the start of each file is read for its directory: at most 1 MiB and 64 lines.

Each directory is resolved (`realpath`), and candidates are listed by the resolved path.

- A directory is a candidate only if it still exists, is a directory and isn't `/` or the home directory, all checked on where it leads.
- Directories the agents made for worktrees (under a `.claude/worktrees/` directory, or under `$CODEX_HOME/worktrees/`) are left out.
- `git` says whether the directory is in a Git work tree (a `.git` in it or above it).
- The history is read off the engine lock, with a 5-second limit, and its files are read only if they are regular files.
- **Free-form paths are not accepted.** The path `launch.start` names is resolved and must be a candidate in the history read again. The agent starts in that directory. Right before it starts, the path is resolved once more: if it no longer leads to the same directory path, the launch fails.

### Launch ids and markers

Each launch gets two values:

- an **id** of 8 random lowercase letters and digits (base32), which devices see
- a **secret** of 32 such characters (160 bits from the operating system's random source), which they never do: it isn't in any event, result or log (a failure reason that quotes the agent's output has it replaced by `…`)

Two kinds of prompt carry a **marker**:

- The first prompt of a launched session carries one with the secret, `[denrei <launch secret>]`.
- A Codex resume confirmation carries `[denrei-wake <wake id>]` (a wake id has the form of a launch id).

A prompt is *marked* when it starts with either form. Marked prompts are denrei's own:

- They are never mirrored.
- A `UserPromptSubmit` with a marked prompt that doesn't match what the daemon expects (an unknown, failed, used or withdrawn secret or wake id, another agent, a session the daemon already has, another directory) is blocked (`decision: "block"`) so the model never sees it.
- The hook client lets a marked prompt run only when the daemon confirms it in its answer (it bound the launch or started the wake, and stored that). In every other case (no daemon, no answer, a refusal, a prompt too large to send) the prompt is blocked, so it never runs unattended.

**Binding.** A `UserPromptSubmit` whose prompt carries the marker of a `starting` launch of that agent, for a session the daemon doesn't know yet, in the launch's directory, binds the launch.

- **Secret.** The secret is compared with every launch's in full (in a time that doesn't depend on where they differ), and binding uses it up.
- **Directory.** The hook's `cwd`, resolved, must be the launch's directory, or for a worktree launch a worktree of it: one under `<dir>/.claude/worktrees/` for Claude Code, a linked worktree of the same repository (its `.git` file names a worktree of the repository's Git directory, whose record names that `.git` file back) for Codex. The checks of the file system run off the engine lock, with a 2-second limit; one that doesn't finish in time binds nothing.
- **Mode.** The session must not be in an unsafe mode, and a Codex session's sandbox must verify, as for `on` ([06-security](06-security.md#unsafe-modes)). Otherwise the prompt is blocked, the launch fails and the agent is stopped as below.

On success:

- The daemon creates the session with surface `launched`, created by the device, rc on (epoch 1). The session's `cwd` is the hook's (for a worktree, the worktree's directory).
- The daemon queues the launch's prompt as the session's first instruction, under the `command_id` of `launch.start` (its `prompt.state` events follow): at once for Codex, and for Claude Code once the short id of `--bg` shows the session is the one started ([Claude Code](#claude-code-1)).
- The bind turn is like the turn after `on`: it is not mirrored, its tool calls are denied ("denrei launch check: no tools. Reply only 'ready'."), and its reply is not shown.

The real prompt is never delivered before the launch is bound.

A launch that is not bound within 2 minutes fails ("not confirmed in time"), and the daemon stops what it started.

### Claude Code

- Started with `claude --bg [--worktree] [<settings>] "[denrei <launch secret>] denrei launch check. Do not use tools; reply only 'ready'."`, in the chosen directory, with stdin closed. `--worktree` is accepted only for a Git directory: in any other, `claude --bg --worktree` still prints an id and the session fails before its first hook.
- `--bg` prints `backgrounded · <short id>` on stdout and exits 0. The short id is the first 8 characters of the session id. The daemon keeps it for `claude stop` and `claude attach`, and it names the session the launch started: once it is known, only that session can bind the launch.
  - **Bound before the short id.** A first prompt that arrives before `--bg` has answered binds the launch, but its prompt is queued only when the short id shows the session is the one started, and only in the rc epoch it was bound in. Until then devices' commands for the session are refused as for an unsynced one.
  - **Another session.** If the short id names another session, that session is set rc off, the launch fails ("bound to a session it didn't start") and what `--bg` started is stopped.
  - **No short id.** If `--bg` exits 0 without a short id, the launch fails ("claude --bg didn't name the session it started").
  - **Error exit.** If it exits otherwise, the launch fails at once with the first line of its error output (for example "Workspace not trusted. Run `claude` in <dir> once and accept the trust prompt, then retry.": Claude Code refuses `--bg` in a directory whose workspace trust wasn't accepted).
  - In both of the last two cases (no short id, error exit), a session already bound to the launch is set rc off, and if `--bg` printed a short id before it failed, that session is stopped.
- `--bg` sessions run under Claude Code's background service. They don't get the environment of the command that started them (they get the service's), and `--session-id` is ignored. The marker in the first prompt is therefore how the daemon recognizes them, and they reach the daemon only at the default control socket path ([01-architecture](01-architecture.md#local-control-socket)).
- With `--worktree` the session runs in `<dir>/.claude/worktrees/<name>`.
- The bind turn's `Stop` hook receives the real prompt once it is queued, or waits like any `Stop` of an rc on session until then, or when there is none.
- If the launch fails after `--bg` succeeded, the daemon runs `claude stop <short id>`. A stop is kept until it has run: `claude stop` exits 0 for a session it stopped or that had already stopped; another exit is tried twice more, 5 seconds apart, and then the session is taken as gone. A `claude stop` that doesn't finish is run again by a later End of the launch (devices get a `launch.stop_failed` notice when an End waited on it) or after a restart.
- **Waking.** Instructions reach a launched Claude Code session only through a `Stop` hook that waits. When none does and the session is idle, the daemon restarts it with the settings it has ([Waking a Claude session](#waking-a-claude-session)).
- **End**: the daemon stops the current turn (tools are denied from then on), sets rc off (which releases a waiting `Stop` hook) and runs `claude stop <short id>`. `claude stop` keeps the conversation (and a worktree): `SessionEnd` arrives and closes the session, and `claude attach <short id>` opens it again at the PC.
- **A session whose process is gone with no `SessionEnd`.** A session Claude Code retired ([Waking a Claude session](#waking-a-claude-session)) sends no `SessionEnd`, at its retirement or at the `claude stop` of End. The daemon closes the session of an ended Claude launch itself only while the session is open with rc off, is the one the launch's short id names (a launch bound to another session never closes that one), and has had no hook since the launch last changed. Each `claude stop` of such a launch runs in one of the runner's places; in the same place, right before it, the daemon checks this and begins a check of the session, which any later hook of the session ends (`SubagentStart` and `SubagentStop` included). After the stop, still in that place, it runs `claude agents` and then reads the service's roster (below, for one Claude Code retired). The check finds the process gone if the stop exited 0, or failed with the service's supervisor gone (a background entry `done` says only that the last turn ended, not that its process exited), and nothing of the session may run: no terminal at the Mac, no background entry but `done` or `stopped`, or `blocked` with the supervisor gone; a `working` entry always may run. The daemon then waits 10 seconds. If the check still stands, it runs `claude agents` and reads the roster again in one place, since opening the session in a terminal at the Mac runs no hook until its first prompt; with still nothing of the session that may run, it closes the session as its `SessionEnd` would. Anything else, output it can't read, or a stop that didn't finish leaves the session open. A later check takes over from one that found the process gone only once it finds the same; until then the earlier one's wait goes on. At its start, the daemon checks each such session left open; an End of the ended launch does the same. Both work in one place: the same check begins, `claude agents` and the roster must show nothing of the session that may run, the check must still stand, then `claude stop` runs again, and the session is closed the same way.
- **Open on Mac**: `claude attach <short id>` opens the running session in a terminal. It stays connected: typing there ends the wait for the device, as at any PC.

### Codex

- Started with `codex exec --skip-git-repo-check [--worktree] [-s workspace-write] [<settings>] -C <dir> "[denrei <launch secret>] denrei launch check. Do not use tools; reply only 'ready'."`, in the chosen directory, with stdin closed. The sandbox flag is added only when `$CODEX_HOME/config.toml` doesn't set `sandbox_mode`, so the session doesn't end up read-only. `--worktree` is accepted only for a Git directory; the session then runs in a worktree under `$CODEX_HOME/worktrees/`.
- `exec` runs its own app-server, and the hooks of its turn are its children, with the daemon's environment. The bind turn's `Stop` hook returns at once with no output, so that `exec` exits (`phase = exec` from `launch.start` until then). `exec` fires `SessionEnd` as it exits; in the exec phase that doesn't close the session, since the thread stays. If `exec` exits during a turn, before its `Stop`, that turn is over. If `exec` exits before the launch is bound, the launch fails with the last line of its error output (for example "Not logged in").
- After `exec` exits the thread is idle and not held by any process (`phase = resident`). Instructions for a launched Codex session whose `Stop` hook isn't waiting are delivered by **waking** it:
  1. The daemon makes sure Codex's local app-server daemon runs (`codex app-server daemon start`, which does nothing when it already runs).
  2. The daemon then sends `codex queue --thread <thread id> --message "[denrei-wake <wake id>] denrei resume check. Do not use tools; reply only 'ready'." --resume` from the session's directory.
  3. The local app-server resumes the thread and runs the message as a user turn (`UserPromptSubmit` fires).
  4. That turn is handled like the bind turn (not mirrored, no tools), and its `Stop` hook receives the first queued instruction.

  Later `Stop` hooks wait as usual, on the local app-server. Hooks there get that app-server's environment.
- One wake is in flight per session. rc off, a new rc on and the session's end withdraw it.
  - **Timeouts.** A wake that doesn't start a turn within 2 minutes is withdrawn, and so is a turn it started that no later hook shows running within 2 minutes of its start (the hook client may not have received the daemon's answer, and blocked the prompt; the turn is then taken as over). In either case its marker is no longer accepted, the instructions stay queued, devices get a `launch.wake_failed` notice, and the next instruction sends a new wake (also when it is refused because the queue is full, or because the session isn't re-synced after a restart).
  - **Other wakes.** A wake is also sent for what is queued when a `Stop` hook's wait ends without taking it, or an `Interrupt` ends the turn; never while a stop is still to be confirmed.
  - **Resume failures.** When `codex queue` reports that it could not resume the thread, the wake fails the same way at once. A message `codex queue` queued but couldn't resume stays in Codex's queue and runs at the thread's next resume, where its stale marker is blocked.
- **End**: the daemon stops the current turn, sets rc off (which releases a waiting `Stop` hook), and terminates `exec` if it still runs: `exec` runs in its own process group, which gets `SIGTERM`, then `SIGKILL` after 10 seconds. Right after it starts, the daemon stores what identifies it: its pid, its start time and its executable (stored again if it replaces itself within its first second, as a wrapper script does). The thread stays in Codex's history; the session stays rc off until it closes as idle ([03-session-lifecycle](03-session-lifecycle.md)).
- **Open on Mac**: `codex resume <thread id>`. End the session first: while rc is on, its `Stop` hook may be waiting on the local app-server.

### Settings

A device can choose a launched session's model, effort and, for Claude Code, permission mode: in `launch.start`, and later with `launch.settings` while the session is idle ([05-protocol](05-protocol.md#launching)). A setting left out is the agent's own default (its configuration). Sessions not launched from a device have none (`not_launched`).

The values end up on the agent's command line. Each is checked against a fixed list (for a Codex effort, also the levels of its catalog), or a model name against a narrow set of characters. Each is passed as its own argument right after its flag, never through a shell. A value that fails the check refuses the command (`bad_setting`):

| Setting | Claude Code | Codex |
| --- | --- | --- |
| Model | `--model <model>`: a model id (`claude-opus-5-5`), as listed ([Models](#models)) or typed in | `-m <model>` |
| Effort | `--effort <level>`: `low`, `medium`, `high`, `xhigh`, `max` | `-c model_reasoning_effort="<level>"`: `none`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`, `ultra`, or a level of the catalog for the model ([Models](#models)) |
| Permission mode | `--permission-mode <mode>`: `manual`, `acceptEdits`, `auto`, `plan`, `dontAsk` | None (refused) |

- **Model names.** A model name is 1 to 64 ASCII letters, digits and `.-_:[]`, and doesn't start with `-`. The agent itself decides whether it knows the model: an unknown one fails the launch, or the change, with the agent's error.
- **Effort levels.** A level the model doesn't support is up to the agent. A Codex level taken from the catalog is also 1 to 32 lowercase ASCII letters, digits, `-` and `_`, not starting with `-`, so it needs no escaping in the TOML string.
- **bypassPermissions.** `bypassPermissions` is refused unless `allow_unsafe_modes` is set ([06-security](06-security.md#unsafe-modes)). Even then the app doesn't offer it. A session that arrives in it is refused at binding as for any launch.
- **Shown to devices.** The settings are stored with the launch, and shown in its `launch.updated` events and the session's `launch` reference.

**Changing them.** `launch.settings` gives the full new set (what it leaves out goes back to the default). It is taken only for a bound launch whose session is connected and idle:

- no turn, approval or stop under way;
- no instruction being delivered;
- no wake or restart in flight.

Otherwise it is refused (`busy`). The same settings again change nothing (`unchanged`).

**Claude Code: a restart.** A running Claude Code session can't change these, so the daemon restarts its process:

1. The launch gets a new secret and shows `restarting`. Until it is bound back, nothing is delivered to the session. Instructions sent meanwhile are queued ("queued; it will be delivered once the session has restarted"). While its own `claude stop` runs, and once one stopped the process, the session's `SessionEnd` doesn't close it. Before its first stop, and between a stop that failed and the next try, the session really ended: its `SessionEnd` closes it and withdraws the restart. A `SessionEnd` taken for a stop that then failed (the session was stopped at the Mac while the stop ran) is the session's real end: if the restart fails without having stopped the process, the session is closed as that `SessionEnd` would have closed it.
2. The daemon runs `claude stop <short id>`, as for End. Each try first waits for one of the runner's places; then the daemon checks that the session's directory is still the one seen when the restart began (its path resolves to itself, with the same device and inode) and that the session is still idle (no turn started since `launch.settings`, no approval or stop under way), stores that the stop was let run, and runs `claude stop` in that place. A session that isn't fails the restart before the stop ("a turn is running in it"). Unlike a wake or a compaction, a restart for new settings doesn't ask `claude agents`: the session is synced, so each of its turns starts with a hook the daemon answers before the model runs, and its `Stop` hook usually still waits, which `claude agents` may show as a turn running.
3. It then runs `claude --bg --resume <session id> <settings> "[denrei <new secret>] denrei launch check. Do not use tools; reply only 'ready'."` in the session's directory, which is resolved again first. `--resume` continues the same session id while that session isn't running, which is why it is stopped first: one still running would be copied under a new id. If `--bg` names another short id, that copy is stopped and the restart fails. The resume, too, first waits for a place; a restart withdrawn or timed out by then resumes nothing, nor one whose directory isn't the same any more (checked right before, as above).
4. The resumed session's marked prompt binds it back: the same session, launch and rc epoch. The prompt must come from the session's own id, in the launch's directory, with rc still on and not in an unsafe mode. Its turn is a check turn like the bind turn (not mirrored, no tools). The launch then shows the new settings, devices get a `launch.settings_changed` notice, and the instructions queued meanwhile are delivered at that turn's `Stop`. Until that `Stop`, a `SessionEnd` is taken as the stopped process's, which may come after `claude stop` returned, and doesn't close the session.
5. Until a later hook shows the check turn running, the daemon watches it: the hook client may not have received the daemon's answer, and blocked the prompt. A `SessionEnd` shows nothing of it (it is the stopped process's). If no hook does within 2 minutes of the bind, the turn is taken as over, devices get a `launch.wake_failed` notice ("its turn didn't run"), and the next instruction wakes the session ([Waking a Claude session](#waking-a-claude-session)); after a wake, it doesn't (below).

The session id goes on the command line only in the form of a UUID; any other fails the restart before anything is stopped.

A restart can fail:

- **Before the stop.** If the session's directory changed, `claude stop` fails (after the same retries as for End), the session isn't idle any more when a try comes, or the 2 minutes below run out before a try was let run, the session keeps running with its previous settings. Devices get a `launch.settings_failed` notice, and what was queued goes to its waiting `Stop` hook.
- **After the stop.** If `--bg` fails, the directory changed, a copy was started, the resumed session is refused, or it isn't bound back within 2 minutes, the session is set rc off. The 2 minutes count from the start of the restart, so they can also run out while `claude stop` or `claude --bg --resume` still runs or waits for a place. Devices get a `launch.settings_failed` notice with the `claude attach <short id>` hint, and whatever was resumed is stopped: at once if `--bg --resume` had answered, or else once it does, never before (a stop that ran first would leave what it then resumes running). The conversation stays, and `claude attach <short id>` opens it again at the Mac, as after End.
- **Restart of the daemon.** If the daemon restarts during a restart whose stop was let run, the session is set rc off and stopped ("the denrei daemon restarted"). Before that, nothing was stopped: the session runs on, rc on and unsynced as after any restart of the daemon, with the settings it had, and devices get a `launch.settings_failed` notice (`command.failed` for `/compact`). A `claude --bg --resume` still running then isn't waited for: the stop at the daemon's start may come first, and leave what it then resumes running in the background (its marked prompt is refused, so it runs no turn). The same holds for a restart given up on its timeout whose resume was still running when the daemon stopped.

End, rc off and the session's end withdraw a restart. What it resumed is stopped: at once if `--bg --resume` had answered, or else once it does. Withdrawn before its own `claude stop` ran (or between a stop that failed and the next try), nothing of it runs, and the session's process is left as it is. The stop to do is stored, so a restart of the daemon runs it too. Permission rules the user allowed for the session at the PC ("allow for this session") may not survive the restart.

**Claude Code: compacting.** `/compact` from a device ([Slash commands](#commands-the-daemon-runs)) compacts a launched session's conversation by the same restart, with the settings it has. A running Claude Code session takes no slash command from outside, and the resume's prompt is the marked one that binds it back, so the compaction runs while no process runs the session, between the stop (2) and the resume (3):

- **Taken.** `/compact` is taken only while the session is idle: no turn running and no background task of it (a subagent or a shell) running (`busy`: "a turn is running; try again when it is idle", or "a background task is running; try again when it has finished"), and only with settings this Mac allows (`bad_setting`, as for `launch.settings`: an unsafe mode needs `allow_unsafe_modes`). It is a launch command: a local client needs `dev_local_clients` ([Limits](#limits)). The session's `launch` shows `restarting` with the reason `compact`, which is stored with the launch.
- **Before the stop.** The compaction first waits for one of two places of its own (compactions beyond two wait; `claude stop`, `claude --bg --resume` and cleanup keep the runner's places for themselves), and the session's directory is checked. Then right before each `claude stop` try, as for a wake ([Waking a Claude session](#waking-a-claude-session)), the daemon runs `claude agents --json --all` and reads the session's transcript, and the engine decides: the stop goes ahead only if no background task of the session runs, and the session is idle or parked in the `Stop` hook the daemon holds for it. A session whose entries are all `stopped` was stopped outside denrei ("it was stopped outside denrei") and isn't resumed: a stop of the compaction's own that stopped the process leads to the compaction, not to another check. Parked: every entry of the session is a background one, one of them `working`, its transcript shows the turn ended (as for `blocked`), and that `Stop` hook still waits. Anything else keeps the session running, and devices get a `command.failed` notice with why ("a turn is running in it", "a background task it started is still running", …).
- **The compaction.** Once the session is stopped, its directory is checked again, and the restart must still be wanted and the session still the launch's, active and rc on. Then the daemon runs `claude -p --resume <session id> --output-format stream-json --verbose --strict-mcp-config <settings> --settings {"disableAllHooks":true} "/compact <instructions>"` there. Claude Code writes the summary to the session under the same id; the model is called. Hooks are off for it: the denrei plugin's would take the run for the session, which is restarting. The user's own `PreCompact` and `PostCompact` hooks don't run either, nor does any MCP server.
- **Its time.** The wait for its place and the stop count in the restart's 2 minutes; a compaction still waiting when they run out is given up before the stop. The `claude -p` run has 10 minutes from its start. Given up, or withdrawn (End, rc off, the session's end: checked every half second), its process group is killed and the process reaped. One that closes its outputs has 5 seconds to exit by itself before its group is killed. The restart's 2 minutes start again once it has ended. Only the daemon that started it knows its process group: a daemon killed meanwhile leaves the `claude -p` running until it ends on its own, and it may still write its summary to the session.
- **What devices get.** A `command.compacted` notice with the token counts before and after (its `compact_boundary`), only when the run also ended with a successful result for the session (`subtype: success`, the session's id). Otherwise a `command.failed` one with why it didn't compact: what Claude Code said (`Not enough messages to compact.`), its error, or the time limit. Either way the session is then resumed, after one more check of its directory: a compaction that failed changed nothing.
- **Failures.** A compacting restart that fails says so with a `command.failed` notice rather than `launch.settings_failed`, with the same outcomes (the session runs on, or it was stopped and is rc off: "the session couldn't be resumed"). Bound back, it sends no `launch.settings_changed`. A restart of the daemon during it is told the same way, from the stored reason.

**Codex: from the next turn.** Codex keeps a thread's model and effort on the thread, so nothing is restarted:

1. The launch shows the new settings at once, and devices get a `launch.settings_changed` notice.
2. A `Stop` hook waiting for the device is released, so the next instruction starts a new turn.
3. That turn is started by a **settings wake** rather than `codex queue`, which takes no model or effort. After `codex app-server daemon start`, the daemon runs `codex exec resume --remote unix:// --skip-git-repo-check <settings> <thread id> "[denrei-wake <wake id>] denrei resume check. Do not use tools; reply only 'ready'."` from the session's directory. Its explicit model and effort update the thread on the local app-server, for this turn and later ones.
4. Its turn is a check turn whose `Stop` returns at once, so `exec` exits (as in the exec phase). The queued instructions are then delivered by an ordinary wake.

If the settings wake fails (`exec` exits before its turn starts, or the wake times out), the launch goes back to the settings Codex had (stored with the launch). Devices get a `launch.settings_failed` notice, and an ordinary wake delivers what is queued. A settings wake withdrawn by rc off, a new rc on or the session's end is not a failure: the new settings stay to apply, and the next wake carries them.

- **Its `exec`.** The `exec` ending settles only the turn its marker started, not one started at the Mac meanwhile. An `exec` still there 2 minutes after the wake is stopped, and its end sends the ordinary wake.
- **Thread ids.** The thread id goes on the command line only in the form of a UUID; any other fails the settings wake.
- **After a restart of the daemon.** While an `exec` from before the restart may still be there, the re-sync wake is an ordinary one; the settings stay to apply, and the next wake carries them.

- **Back to the default.** `--remote` keeps a setting that is left out, so a Codex session can't go back to its default model or effort once one was set (`bad_setting`); choosing a value works.
- **Launched with settings.** A Codex launch started with settings gives them to `codex exec`. Its first wake is a settings wake too, so the thread on the local app-server takes them.

### Waking a Claude session

A launched Claude Code session takes instructions from devices only through a `Stop` hook that waits for them. Two things leave one idle with no hook waiting, where nothing changes until it is used at the Mac:

- **A restart of the daemon.** The hook that waited returns, and the session is unsynced until its next hook ([03-session-lifecycle](03-session-lifecycle.md#daemon-restart)). An idle background session sends none.
- **A queue no hook waits for.** A `Stop` hook ended without taking what is queued (its process went away, or a plugin's hook doesn't wait), so the session is idle with instructions queued. Claude Code itself does this to a session left idle: after about an hour (61 minutes, as observed) its background service retires the session, ending its process and the hook that waited (no `SessionEnd`), and the service's supervisor exits once it has no sessions left. `claude agents` still lists the session as `blocked`.

The daemon then **wakes** the session: it restarts it with the settings it has, as for new settings ([Settings](#settings)), and the restart's check turn re-syncs it.

**When.** A wake is asked for only by an instruction from a device (`prompt.send`) that would otherwise be taken: fresh, of the session's rc epoch, not empty, a reply bound to an event of the current epoch, not overtaken by a stop from the same sender, and with images that are the device's uploads it may send. Never by the daemon itself, so a session whose hooks don't wait can't make it restart the session over and over. The daemon doesn't wake sessions at its start either: after a restart of the Mac, that would resume every launched session, used or not. The session must be:

- bound to a confirmed Claude launch, active with rc on;
- without a `Stop` hook waiting, a turn being stopped or a stop requested;
- unsynced, or synced and idle with instructions queued and no background subagent running (its result starts a turn of its own, whose `Stop` delivers);
- not restarting, not being woken, and without a stop of its process still to do;
- not shown by an earlier wake to be woken in vain (below).

Its settings must still be allowed: a launch in `bypassPermissions` isn't woken once `allow_unsafe_modes` is off. Devices get a `launch.wake_failed` notice that says why.

**Is it idle?** `claude stop` would end a turn that still runs: the daemon may have restarted mid-turn, a turn may have started at the Mac meanwhile, or a turn's hooks may not reach it. There is no command that stops a session only if it is idle, so the daemon checks right before each `claude stop` try. The try first waits for one of the runner's places; in that place the daemon runs `claude agents --json --all`, which lists Claude Code's sessions as a JSON array, needs no terminal and starts nothing; the engine then decides, and `claude stop` runs in the same place. Nothing waits between the check and the stop but the check itself. That window can't be closed: a turn that starts in it (typed at the Mac right then) is still ended. The daemon reads the entries whose `sessionId` is the session's:

| Entry | Means |
| --- | --- |
| `kind: background`, `state: working` | A turn runs |
| `kind: interactive`, `status: busy` | A turn runs, in a terminal at the Mac |
| `kind: interactive`, any other `status` | It is open in a terminal at the Mac |
| `kind: background`, `state` `done` or `stopped` | Idle: its last turn ended, or its process is gone (a session whose entries are all `stopped` is told apart: a wake resumes it, `/compact` doesn't) |
| `kind: background`, `state: blocked` | It waits for the user: its last turn ended asking something, or a turn waits at a permission prompt or for the answer to a question tool |

The session is idle only when every entry says so. A turn running wins over anything else. A session that isn't listed, an entry of another kind or state, an entry that names no session (or an empty one) and isn't a background one that is `done` or `stopped` (it may be this one), output that isn't a JSON array, an exit other than 0 or a timeout can't be told, and is not taken as idle. The command runs from `/`, with stdin closed, in a process group of its own, and has 10 seconds; its standard output is read up to 8 MiB. The engine's lock isn't held while it runs.

**`blocked`.** A session that asked something as its turn ended (the turn after a `Stop` hook that waited and returned with the daemon looks like that) is idle, but one waiting at a permission prompt is not, and `claude agents` doesn't tell them apart. The session's transcript does (its path, from the session's hooks): the daemon reads its last megabyte, from the first whole line, and takes `blocked` as idle only when the last message of the session (not a subagent's) is the assistant's, calls no tool, and either ended the turn (`stop_reason: end_turn`) or is followed by the record Claude Code writes when a turn is over (`stop_hook_summary`, `turn_duration`). A tool call with no result after it, a prompt or a tool result last, a transcript that can't be read, or no such record: not idle ("it may be waiting at the Mac for a permission or an answer"). A line after the last message, or before any, that isn't JSON (damaged, or still being written) may be the record that tells: it can't be told then. The transcript is read only if it is a regular file, opened without blocking (a pipe in its place can't hold the read), and within 5 seconds; past that it can't be told.

The engine lets the stop run only if, besides an idle agent, the session still needs the wake (the conditions above), no turn started since the wake began, and the settings are still allowed. A hook of the session or a `turn.stop` for it before then withdraws the wake at once: it no longer stands on what was checked.

**Then.**

- **Idle.** The daemon stores that the session is being woken, with the new secret, and runs `claude stop <short id>` (below for one Claude Code retired), then `claude --bg --resume <session id> <its settings> "[denrei <new secret>] denrei launch check. Do not use tools; reply only 'ready'."`; the marked prompt binds the session back, all as in a restart with new settings. Its check turn re-syncs the session, and its `Stop` delivers what is queued or waits, and ends the wake: until then it stays stored. If no hook shows the check turn running within 2 minutes, it is taken as over (step 5 of a restart), and the session isn't woken again (below).
- **No longer needed** (a hook re-synced it, a `Stop` hook waits, its queue was cleared, rc went off). The wake is dropped without a notice.
- **Not idle, or it can't be told.** Nothing is stopped. Devices get a `launch.wake_failed` notice that says why, with the attach hint. The session stays as it was: a turn that runs re-syncs it at its `Stop`, and the next instruction tries again.

**Meanwhile.**

- An instruction for an unsynced session is refused (`unsynced`, "resuming the Claude session if it is idle; try again in a moment"): an unsynced session keeps nothing queued ([03](03-session-lifecycle.md#invariants-checked-by-the-model)). For a synced one it is queued ("queued; resuming the Claude session to deliver it if it is idle").
- `launch.settings` is refused: with `unsynced` while the session is unsynced (checked first, as for any command on a session), otherwise with `busy` ("the session is being resumed; try again in a moment"), also for the settings it already has.
- As during a restart, nothing is delivered to the session, and its `SessionEnd` doesn't close it once the stop was let run (before that, a `SessionEnd` withdraws the wake and closes the session as usual).
- The launch isn't shown as `restarting`, its settings stay, and devices get no `launch.settings_changed` notice.

**Failures**, as a restart's:

- If `claude stop` fails, or the 2 minutes run out before a stop was let run, the session runs as it was, and devices get a `launch.wake_failed` notice. The next instruction tries again. Each retry of a failed `claude stop` is checked as the first try; one that finds the session not idle, or a turn started since, ends the wake with a notice.
- If it fails after the stop (`--bg` fails, the directory changed, a copy was started, the resumed session is refused, or it isn't bound back within 2 minutes), the session is set rc off ("the session couldn't be resumed"). Devices get a `launch.wake_failed` notice with the attach hint, and whatever was resumed is stopped, never before `--bg --resume` answers. Nothing tries again by itself.

**A session Claude Code retired.** `claude stop` of a session retired with its service fails ("couldn't confirm … was stopped — the background service may be restarting"). When it fails, the daemon runs `claude agents` again in the same place, then reads the service's roster, `daemon/roster.json` in Claude Code's configuration directory (`$CLAUDE_CONFIG_DIR`, or `~/.claude`). The supervisor is gone if the roster names one (`supervisorPid`) that no longer exists, or whose pid belongs to a process that started more than a second after the roster was last written (`updatedAt`), which can be told on macOS. With the supervisor gone, no background session runs, so a `blocked` entry of the session doesn't either; if nothing else of the session may run (a terminal at the Mac, a `working` entry, a background entry other than `done`, `stopped` or `blocked`), it is taken as stopped and resumed. Anything else (a roster that can't be read or names no supervisor, a supervisor that runs or can't be told, output of `claude agents` the daemon can't read) leaves the failure as it is.

**Wakes in vain.** A wake whose check turn never shows running (step 5 of a restart), or after which the first `Stop` hook's process goes away within a minute of its wait starting with nothing taken (a plugin's hook that returns, or is ended), shows that restarting the session for each instruction would be in vain. The session isn't woken again until a `Stop` hook waits for an instruction and takes it, waits its whole time (`stop_wait`), or waits more than a minute before its process goes away (as when Claude Code retires the session). A `Stop` that takes what is queued as its turn ends shows nothing of waiting. This is kept in memory: a restart of the daemon forgets it.

End, rc off, a new rc on and the session's end withdraw a wake, as they withdraw a restart. Permission rules the user allowed for the session at the Mac may not survive a wake, as for a restart.

**A restart of the daemon during a wake.** Before the stop was let run, the wake is forgotten: nothing was stopped, the session is unsynced like any other, and the next instruction wakes it again. Once it was, until its check turn's `Stop` (stored with the launch), the session stays connected and unsynced: the stopped process's `SessionEnd`, which may reach the new daemon, doesn't close it, and the resumed session's marked prompt (with the stored secret) still binds it back, its check turn watched as above. Until the session re-syncs, any `SessionEnd` is taken as that one. If nothing was resumed, the next instruction wakes the session again (`claude agents` shows it `stopped`). That wake keeps the stored secret, so what the first one resumed still binds back during its check, and what was stored stays if it is refused.

### Models

The app's model and effort pickers offer the models of the agent's catalog by their names, with the version (`launch.models`, [05-protocol](05-protocol.md#models)), never a bare alias.

- **Claude Code.** The models it lists in its answer to the SDK's `initialize` request, read as its commands are ([Listing](#listing)) but from `/`, and cached as Codex's catalog is (below; the read has 15 seconds). Of each: its full id (`resolvedModel`, `claude-opus-5-5`) as the model, which must be a model name denrei takes; its `displayName`, as Codex's names are kept; and the effort levels it takes (`supportedEffortLevels`) among `low` to `max`, with no default known. Its `default` entry isn't listed as a model of its own: the model it resolves to (`resolvedModel`) is marked as the default (`default` in [`launch.models`](05-protocol.md#models)), and none is when that model isn't in the list. The older models it lists apart (`overflow`) are left out. When it can't be read, or lists none, the daemon's own list stands in, in this order: Opus 5.5 (`claude-opus-5-5`), Fable 5.2 (`claude-fable-5-2`), Sonnet 5.5 (`claude-sonnet-5-5`), Haiku 5.5 (`claude-haiku-5-5`), each with the levels `low` to `max`. The config's `[launch] claude_models` replaces both ([09](08-setup-and-operations.md#configuration)), and nothing is read then. The model id goes to `claude --model` as it is. The list has versioned ids only; an alias (`opus`) typed in, remembered or in the config still works, as any model name denrei takes.
- **Codex.** Its own catalog, below.

- **Reading Codex's.** The daemon runs `codex debug models` (the Codex command it launches with), which prints the catalog as JSON and starts no session. It runs from `/`, with stdin closed, in a process group of its own, takes one of the runner's places, and has 10 seconds, the wait for the place included; given up, its group is killed. Its standard output is read up to 8 MiB (the catalog carries each model's instructions, so it is about 1 MB); more, a timeout, an exit other than 0 or output that isn't a catalog is a failure.
- **What is kept.** The models whose `visibility` is `list`, in `priority` order (the lowest first; one without comes last), at most 32. Of each: its `slug` as the model, which must be a model name denrei takes (others are left out, as is a second entry with the same slug); its `display_name` without control characters, cut to 64 characters (the slug when it has none); its `supported_reasoning_levels`, strings or objects with an `effort` string, those that are effort levels denrei takes, at most 16; and its `default_reasoning_level` when it is one of them.
- **Cache.** The models read are kept for an hour. A `launch.models` that comes after that reads them again first; nothing is read before a device asks. A failed read is tried again by the first request a minute later, and keeps the models read before, if any. One read runs at a time, and requests that come meanwhile wait for it. The engine's lock isn't held while it runs.
- **Checking settings.** A Codex effort is taken if it is on the fixed list or among the levels the cached catalog has for the model; for a model left out, those of the catalog's first model, which Codex runs unless its configuration names another. A `launch.start` or `launch.settings` with a level that isn't on the fixed list reads the catalog first when it hasn't been read yet (after a restart of the daemon, before any device asked for the models), off the engine's lock. Without a catalog, the fixed list only.

### Limits

- A `launch.start` is refused (`limit`) when `maxLaunched` (default 5, 1 to 50) launches already count: those `starting`, and those bound whose session is active with rc on. rc on at the PC isn't limited, so a launched session turned on again there can make more count. The app lists launched sessions and can end several at once.
- A `launch.start` whose `sent_at` (corrected by the channel's clock offset) is more than `staleThreshold` (default 10 min) before the channel received it is refused (`stale`), as are other device commands. The time of receipt is taken before the agent's history is read.
- Launch commands (`launch.candidates`, `launch.models`, `launch.start`, `launch.settings`, `session.end`, and `session.command` for `/compact`) come from paired devices. A local client (not a paired device) gets `not_allowed`, unless the config sets `[launch] dev_local_clients = true`, for development only.
- The runner runs at most 8 of the agents' short commands at once (`claude --bg`, `claude stop`, `claude agents`, `codex queue`, `codex app-server daemon start`, `codex debug models`; a restart's `claude stop` and `claude --bg --resume` each take one); others wait for a place. The `claude -p` and `codex app-server` runs of [Slash commands](#slash-commands) have places of their own: two for the lists and the reports, two for compactions. Each command, the wait for its place included, has 60 seconds (`codex debug models` and `claude agents`, 10; a list of commands or Claude Code's models, 15; the `claude -p` that compacts, 10 minutes from its start, with its place taken before the stop). Reading a process's command line for cleanup doesn't wait for one. It keeps the first 64 KiB of a command's output and the last 64 KiB of its error output (of `codex debug models` and `claude agents`, up to 8 MiB of its output, and none of its error output; of the `claude -p` and `codex app-server` runs, each line of its output up to 16 MiB, a longer one skipped). A launch's timers end when it is over.
- `attachments` in `launch.start` go with its prompt, the session's first instruction ([Attachments](#attachments)). A missing or empty `prompt` without attachments launches a session that waits for its first instruction.

## Slash commands

A device offers a session's slash commands as the agents' own apps do (`commands.list`, [05-protocol](05-protocol.md#slash-commands)). An agent runs a slash command only when it is typed at its own prompt, and what a device sends reaches it as an instruction (the `Stop` hook's reason, or a queued prompt), which the model reads as text. So each command offered runs in one of four ways, its `run`:

| `run` | How | Commands |
| --- | --- | --- |
| `agent` | An instruction with `command` (`prompt.send`): the daemon delivers `/<name> <args>` (Claude Code) or `$<name> <args>` (Codex), and the model invokes the command | Custom commands and skills; the skills Claude Code bundles |
| `daemon` | The daemon runs it (`session.command`) | Claude Code's `/compact`, `/context`, `/usage` |
| `settings` | The device changes the launched session's settings (`launch.settings`) | `/model` and `/effort` (Claude Code), `/model` (Codex) |
| `new_session` | The device ends the session and launches a new one in its directory with its settings (`session.end`, then `launch.start`) | `/clear` (Claude Code), `/new` (Codex) |

A built-in that runs in none of these ways isn't offered: sent as text, the model would only talk about it. Those that change the session (`/compact`, `/model`, `/effort`, `/clear`, `/new`) work only in a session launched from a device; in any other they are listed with `run: none` and `why: launched_only`, so the user learns they exist.

### Listing

- **Claude Code.** The daemon runs `claude -p --no-session-persistence --input-format stream-json --output-format stream-json --verbose --strict-mcp-config --settings {"disableAllHooks":true}` in the session's directory and writes the SDK's `initialize` request to it. Claude Code answers with every command and skill a session there offers (`commands`: the name, description and argument hint, and whether it is a built-in or where it comes from: `project`, `user`, `synced`, `workflow`, or a plugin, named `<plugin>:<name>` and described as `(<plugin>) …`), and with its models ([Models](#models)). No model is called, no session is written, no hook fires and no MCP server starts (so an MCP server's prompts aren't listed). The daemon ends it once it has answered.
  - **Built-ins.** denrei has a table of the built-ins it offers: those above, and the skills Claude Code bundles (`code-review`, `simplify`, `security-review`, `init`, `loop`, …), each offered only if the answer lists it. Their description (the `menuDescription`, if any) and hint are Claude Code's.
  - **Custom ones** are offered with their source, but the answer doesn't say which ones the model may invoke. The daemon reads the front matter of the command's file where it finds it: `.claude/commands/<a>/<b>.md` (for `a:b`; `.md` goes after the whole last part, so `v1.2` is `v1.2.md`) or `.claude/skills/<name>/SKILL.md`, in the session's directory or one above it (`project`), in Claude Code's configuration directory (`user`), or in the plugin's install directory (`plugins/installed_plugins.json`). A name with an empty part, `.` or `..` isn't looked up. The file is read only if it is a regular file under the project's directory (through its `.claude`), Claude Code's configuration directory or the plugin's install directory, reached from there one part at a time without following a link, and opened without blocking; the first 64 KiB. `plugins/installed_plugins.json` is read only as a regular file, opened without blocking. Its front matter (between a first line `---` and the next `---` or `...`) is read as YAML, without expanding aliases: one whose top-level `disable-model-invocation` is true (a YAML true, or the string `true`) is listed with `run: none` and `why: user_only`. A synced skill's file isn't looked up.
  - **Left out:** workflows, names that start with `__`, and the denrei plugin's commands (`denrei:on` …), which act on the connection the device itself uses.
- **Codex.** The daemon runs `codex app-server` from `/` and, after `initialize`, asks for `skills/list` with the session's directory. Its enabled skills are offered as custom commands, each one's source being its plugin (`plugin:<name>`) or its scope (`repo`, `user`, `system`, `admin`); the denrei plugin's are left out. Its built-ins offered: `/model` and `/new`.
- **The directory.** A list is read only in the session's own directory, as it is (resolved again first): `-p` skips Claude Code's workspace trust dialog, and a project's settings can name commands it runs, so a directory the agent wasn't already run in is never read.
- **Running it.** Each read runs in a process group of its own, takes one of two places of its own (shared with `/context` and `/usage`) and has 15 seconds, the wait for the place included; given up, its group is killed once its output is closed or given up on, then it is reaped. One that closes its outputs has 5 seconds to exit by itself before its group is killed. A line of its output is read whole, whatever the checks in between. The directory is resolved again after the read: a list read where something else now is, is dropped. A request waits at most 30 seconds for its list in all; then it gets the list read before, if any.
- **Cache.** A list is kept per agent and directory for 10 minutes; a request after that reads it again first. A failed read is tried again by the first request 30 seconds later, and keeps the list read before, if any. One read runs at a time, and requests that come meanwhile wait for it. At most 64 lists are kept; the one read longest ago makes room. The engine's lock isn't held while a list is read.
- **What is sent.** The built-ins first, in the table's order, then the custom ones in the agent's order: at most 200, each description one line of at most 200 characters and each hint of at most 100, and at most 128 KiB encoded (the last ones go first).

### Commands the model runs

An instruction with `command` (its `name` and `args`) delivers `/<name> <args>` (Claude Code) or `$<name> <args>` (Codex), which the daemon builds from `command` in place of the instruction's `text`. Otherwise it is an instruction like any other: queued, delivered, stopped and reported as one, and mirrored as `message.user` with its `command`.

- **Names and arguments.** A name is 1 to 128 ASCII letters, digits and `-_.:`, not starting with `-`. Arguments are at most 2,000 characters, without control characters (`bad_request`).
- **Checked.** The name must be one the session's list offers with `run: agent`, from a list read in the last 10 minutes; a built-in that runs another way never is (`bad_command`). When there is no such list, it is read first, off the engine's lock, but only for an instruction that would be taken: the session active, rc on and synced, the command fresh and no replay of one already answered, and admissible as sent (its `epoch` and `after_seq`, a stop from the same sender, its images). That is asked again once the read may start (after the waits for the read under way and for a place) and while the agent runs: an instruction no longer taken ends the read, and nothing of it is kept. A list that can't be read refuses the instruction (`unavailable`): the name can't be told from a built-in, which as text the model would only talk about.
- **What the model does.** Claude Code's model invokes a custom command or skill with its Skill tool, which takes commands too; one with `disable-model-invocation` it can't. Codex's model reads the skill `$<name>` names from the list in its instructions. Either way it is the model's doing, as for any instruction, not the agent's own handling of a command typed at the Mac.

### Commands the daemon runs

`session.command` runs one of Claude Code's built-ins for a session that is rc on and synced, and a command that is fresh, as for an instruction:

- **`/context`**, any session: `claude -p --no-session-persistence --output-format json --strict-mcp-config --settings {"disableAllHooks":true} --resume <session id> --fork-session /context`, in the session's directory as it is. It reads the session into a fork that is never written, so nothing of the session changes, and it can run while a turn runs at the Mac. No model is called. The session id goes on the command line only in the form of a UUID.
- **`/usage`**, any session: the same without `--resume`, from `/`. It says the plan's usage, the account's rather than the session's.
- **Output.** Each takes one of the places the list reads use and has 60 seconds, the wait for the place included. The text of its `result` goes to devices as a `command.output` event, Markdown cut to 32,768 characters. An error result, an empty one or none gives a `command.failed` notice with the first line of what it said, or of its error output.
- **`/compact [instructions]`**, launched sessions only: a restart that compacts the conversation ([Settings](#settings)).

Codex's built-ins run in no such way here.

## Mirroring

| Source | Event |
| --- | --- |
| `UserPromptSubmit` (PC input) | `message.user {origin: pc}` |
| Instruction delivered from a device | `message.user {origin: device, device}` |
| `PreToolUse` | `tool.started {tool_use_id, name, input, summary, diff?, subagent}` |
| `PostToolUse` | `tool.finished {tool_use_id, ok, excerpt?, image?}` |
| `PermissionRequest` | `approval.requested {...}` ([05-protocol](05-protocol.md)) |
| `Stop` | `message.assistant {final: true, markdown}` |
| Transcript tail | `message.assistant {final: false, markdown}` for assistant text between tool calls |
| rc on, rc off, the session's end | `session.connected {by, last_prompt?, last_reply?}`, `session.disconnected {by, reason}` |
| Turn and instruction changes | `turn.updated {state, gen, origin}`, `prompt.state {command_id, state, reason?, position?}` |
| `Notification`, other state changes | `notice {level, code, text}`, `session.updated {...}` |

- **Diffs.** For `Edit` and `MultiEdit` the daemon reads the target file at `PreToolUse` time and computes a unified diff with 3 lines of context. For `Write` the diff is against the current file, if any. For Codex `apply_patch` the patch itself is used. A diff over 256 KiB is replaced by a per-file summary (`<path>: +n -m (diff too large to show)`). A file over 4 MiB, or one that isn't text, isn't read, and the diff says only that the edit changes it. The read runs off the engine lock, at most 4 at once, within 2 seconds; when it doesn't finish, the event has no diff.
- **Output excerpts.** For `Bash`, the last 40 lines (at most 8 KiB) of its output: standard output followed by standard error for Claude Code, the text result for Codex. For other tools whose result is text (Codex), the last 10 lines (at most 2 KiB); for the rest, none. `ok` is false when Claude Code's result has `is_error` or `interrupted`, or when a Codex `apply_patch` result starts with a non-zero `Exit code: N`. Excerpts are masked like all other text; the hook client already masks and cuts the output ([01-architecture](01-architecture.md#local-control-socket)).
- **Images produced or read by the agent.** The daemon stores a JPEG copy of such an image and puts it in `tool.finished.image` ([05-protocol](05-protocol.md#attachments)).
  - **When.** Claude's `Read` reads a file named `.png`, `.jpg`, `.jpeg`, `.gif` or `.webp` or Codex's `view_image` reads a file, and in either case the file is a PNG, JPEG, GIF or WebP image (by its content). Or a tool result contains an image (a base64 image block, as MCP tools return; the hook client hands the first one over whole as `denrei_image` when it is at most 6 MiB of base64, [01](01-architecture.md#local-control-socket)).
  - **The copy.** Long edge at most 1024 px, at most 1 MiB: the quality goes down from 85 to 50 until it fits, and the image is left out if it still doesn't.
  - **Which source.** The image of the tool's result is taken first. Only when the result has none is the file read, when `PostToolUse` arrives, off the engine lock, and only if it is still the file checked at `PreToolUse` (the same device, inode, size and modification time, before and after reading): a regular file of at most 32 MiB, decoded up to 8,192 pixels on each side, all within 5 seconds. When the file fails any of these, no image is attached.
  - **Ids.** An image the agent reads that is one of the session's attachments (the same file, by identity) keeps that attachment's id; another session's attachment is never mirrored. The same content read again in a session gets the same id.
  - **Limit.** A session keeps at most 200 such images, within its 256 MiB ([05](05-protocol.md#attachments)); later ones aren't attached.
- **Transcript tail.** Claude's `transcript_path` (JSONL) and Codex's rollout are read incrementally from the last offset for assistant text blocks (Claude's `text`, Codex's `output_text`; never thinking or reasoning). Only complete lines are read: a last line still being written waits for its newline. The read happens before the hook, off the engine lock (only regular files, with a 2-second limit, one at a time per file, like the rollout's sandbox reads), and is applied only if the offset is still the session's. When another read moved the offset meanwhile to the end of one of this read's lines, only the lines after it are applied; otherwise the next hook reads again. For `on`, the last exchange and the starting offset are read the same way; without that read, mirroring starts at the end of the file as the next hook finds it. These formats are not stable contracts. If parsing fails, intermediate text is skipped and the final reply from `Stop` is still shown.
  - **Between hooks.** While a session's turn runs (rc on, `running`, `awaiting_approval` or `stopping`; not the one-line turn of `on` or a launch's check turn), the daemon also reads its transcript every 1.5 seconds, so text the agent writes reaches devices before its next hook (when it thinks, or streams a long tool input, no hook comes for a while). It is the same read with the same rules and the same offset as the hooks', so nothing is mirrored twice or skipped; a read that comes back after its turn ended (another turn generation or rc epoch) is dropped. A turn from before a restart of the daemon isn't read until a hook shows it still runs (the session is synced again). One task reads for all sessions, one read at a time; each read first compares the file's length with the offset and reads only the bytes after it. At most 8 sessions are read in one pass; with more, they take turns. Polling was chosen over a file watch: one `fstat` per running session every 1.5 seconds costs next to nothing, it sees a file replaced under the same path, and it needs no watcher to set up and tear down per file.
  - **The final reply.** The text a transcript ends with may be the final reply, which `Stop` brings (and pops from the read, as above). So text that no later record of the agent follows (Claude: an `assistant` record; Codex: a `message` of the assistant, `reasoning` or a tool call) is held back for 4 seconds (while the file, by device and inode, and its length stay the same, it isn't read again; cut back to where reading stood, the held text is dropped): the hook that comes meanwhile reads it as usual, and if the turn still runs after that, it is mirrored as intermediate text. A `Stop` later than that brings the same text as the final reply; the app then shows the final reply in its place ([07](07-ios-app.md#session)).
  - **When it stops.** No reads while no turn runs: the task sleeps until a turn starts. Reading stops when the turn ends, rc goes off or the session closes, and, until the next hook or the next turn, when the file is no longer there (or isn't a regular file). Intermediate text is only mirrored: it changes no session state.
- A subagent's tool calls are mirrored like the main agent's, with `subagent: true` on `tool.started`.

## Attachments

Hook results can carry only text, so images reach the agent as files ([ADR-0006](../adr/0006-attachments-as-files.md)).

- The device downsizes images before upload (07) and uploads them over its channel ([05-protocol](05-protocol.md#attachments)). The daemon writes an upload to `~/Library/Application Support/denrei/attachments/<id>.part` and, once its size, SHA-256 and image type check out, renames it to `<id>.jpg` or `<id>.png` there. The directory is `0700` and the files `0600`, created only by the daemon (never over an existing file); it is inside the daemon's data directory, which is left out of backups. Agent images are stored there the same way.
- The delivered instruction ends with a block such as:

  ```
  [denrei] Attached images (view them before answering):
  - /Users/u/Library/Application Support/denrei/attachments/k3v5q2xam4p7d2rf.jpg
  ```

- Claude reads them with `Read`. Files are told apart by identity (device and inode, links followed), not by how a path spells them, so another spelling (other case or Unicode form, the `/System/Volumes/Data` prefix, `..`, a link, `/.vol/<device>/<inode>`) leads to the same decision.
  - **Allowed.** denrei's `PreToolUse` hook allows (`permissionDecision: "allow"`) a `Read` whose `file_path` is the file of an attachment of that session, while that file is intact at its stored name (the same identity, its recorded size and a single link). So no permission prompt appears even though it is outside the project. The allow sets `file_path` to the stored path (`updatedInput`), so the tool reads the file that was checked.
  - **Denied.** A `Read` (Claude) or `view_image` (Codex, its `path` relative to the hook's `cwd`) of any of these is denied ("denrei: this file isn't an attachment of this session"), whatever the session, rc on or not: another session's attachment; one not intact; anything else in the attachments directory (by identity of any ancestor, or by name ignoring case); a path that can't be looked up and names that directory or a file by id (`/.vol`).
  - **Time limit.** The check runs off the engine lock with a 2-second limit; when it doesn't finish in time, only the path's text is checked.
  - Codex reads attachments with `view_image`, which reads files in its sandbox without asking.
  - Whether Claude Code still asks for a `Read` that denrei allowed is [Q4](../open-questions.md); if it does, the request reaches devices as an approval.
- Codex has a native image input too (`codex exec --image`, `localImage` in the app-server protocol), but denrei doesn't use it: a launched session's first instruction isn't the prompt of `codex exec` (that is the launch check, [Codex](#codex-1)), and `Stop` hook feedback and `codex queue` carry only text. Every instruction lists its files for `view_image`, as above.
- Retention: an attachment used by a session is deleted with the session when it is purged (`closedSessionRetention` after it closes, default 7 days), and 30 days after it was stored at the latest. Uploads not used within an hour, and attachments of a launch that ended without a session, are deleted after an hour. The daemon deletes them hourly, and at start also removes files in the directory that no attachment names.

## Coexistence

The plugins of denrei and of other hook-based bridges can be installed side by side. Their hooks do nothing for sessions they don't own. One session should not be connected to two bridges at once, because both would wait in `Stop`.
