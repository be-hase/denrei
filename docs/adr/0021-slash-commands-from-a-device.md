# ADR-0021: Slash commands from a device: the model runs custom ones, the daemon runs built-ins

- Status: Accepted, amended on 2026-12-21: more built-ins, Codex's among them; and by [ADR-0024](0024-the-daemon-runs-device-sessions.md) on 2026-12-23: Codex's `/compact` runs on the thread the daemon holds on the resident app-server, in turn with the instructions; and by [ADR-0025](0025-no-agent-plugins.md) on 2026-12-23: every session is one the daemon runs, and the plugin's commands do nothing; and by [ADR-0026](0026-side-chats.md) on 2026-12-24: `/btw` is a side question, asked in the session's own process where one runs, and Codex has it too
- Date: 2026-12-21

## Context

The agents' own apps offer slash commands: typing `/` lists them, and choosing one runs it. Users want the same on the phone. An agent runs a slash command only when it is typed at its own prompt. What a device sends reaches the agent as an instruction (the `Stop` hook's reason, or a queued prompt), which the model reads as text:

- Claude Code's model invokes a custom command or skill when the text names it (`/hello Carol`): its Skill tool takes commands too. It can't invoke one whose author set `disable-model-invocation`, and it can't run a built-in that changes the session (`/compact`, `/model`, `/clear`): it says so and nothing happens.
- Codex's model reads a skill the text names (`$cgreet Frank`) from the skills listed in its instructions, less firmly than when the skill is typed at its prompt. Codex's built-ins (`/compact`, `/model`) are plain text to it.
- Hook answers can't run a command either: Claude Code takes `Stop`'s reason and the prompt hooks' context as text only.

What the agents do offer outside their prompt:

- Claude Code answers the SDK's `initialize` request (`claude -p` with stream-json input) with every command and skill a session in a directory offers, and its models, without calling a model or writing a session.
- `claude -p --resume <id> "/context"` with `--fork-session --no-session-persistence` reports a session's context without changing it, and `claude -p "/usage"` the plan's usage. Neither calls a model.
- `claude -p --resume <id> "/compact"` compacts a session that no process runs, under the same id.
- Codex's app server lists skills (`skills/list`) and has methods for its built-ins (`thread/compact/start`, `review/start`, and others).

## Decision

- **A device is offered what can really run, and told how each one runs.** `commands.list` gives the session's commands with a `run`: `agent` (an instruction the model acts on), `daemon` (the daemon runs it), `settings` (the device changes the launched session's settings: `/model`, `/effort`), `new_session` (the device ends the session and launches a new one in its place: `/clear`, `/new`), or `none` with why (`launched_only`, `user_only`). Built-ins come from a table in the daemon; one not in it isn't offered, since sent as text the model would only talk about it.
- **Custom commands and skills go through the model.** An instruction names its command (`prompt.send` `command`), and the daemon delivers `/name args` or `$name args`. It is checked against the session's list, read in the last 10 minutes, so a built-in is never sent as text by mistake; without a list, it isn't sent. One with `disable-model-invocation` is listed as `user_only`, which the daemon reads from the command's own file, since Claude Code's list doesn't say.
- **Built-ins that read a session run beside it.** `/context` and `/usage` run as `claude -p` on a fork that is never written, for any Claude Code session, even one with a turn running at the Mac. What they say is a session event (`command.output`).
- **`/compact` is a restart of a launched session.** The daemon stops the session's process (only while it is idle with no background task running, as `claude agents` and the transcript show right before the stop), compacts with `claude -p --resume`, and resumes the session with its marked prompt, which binds it back as a restart with new settings does. The compaction runs with hooks off, so the denrei plugin doesn't take it for the session. A compaction that fails still resumes the session.
- **Lists are read only where the agent already runs.** `claude -p` skips Claude Code's workspace trust dialog, so the daemon reads a list only in a session's own directory.
- **Claude Code's models come from the same answer.** `launch.models` for Claude Code offers the models Claude Code lists, with the daemon's own list standing in when they can't be read, and the config's in place of both.
- **Codex: skills only, for now.** Codex's skills are listed (`skills/list`) and go through the model; its built-ins offered are the device's own (`/model`, `/new`).

Amended on 2026-12-21: more built-ins, Codex's among them ([02-agent-adapters](../spec/02-agent-adapters.md#commands-the-daemon-runs)).

- **`/btw` runs as `/context` does**, on a fork of a Claude Code session that is never written, with no tool for the model (`--tools=`): it changes nothing of the session, so it runs for any session, even while a turn runs.
- **`/diff` is the daemon's own**, from `git` in the session's directory, for both agents: neither agent's `/diff` runs outside its prompt. Git runs without a pager, an external diff, text conversion or a file system monitor, and rewrites nothing. It is a unified diff, which `command.output` marks with `format: diff` so the app shows it as a diff.
- **`/plan` is a setting**, `run: settings` for the permission mode `plan`, rather than a new kind of `run`: an app that doesn't know it still has the settings to set it in.
- **Codex's `/review` runs on a thread of its own**, on an app-server of the daemon's with hooks off, and the thread is never written. On the session's own thread, the review's turn fires the denrei plugin's hooks as the session's (`UserPromptSubmit` with the review's prompt, the tools' hooks), with no `Stop` to end it, and adds the review to the conversation. So it runs for any Codex session.
- **Codex's `/compact` runs on Codex's local app-server**, the one a launched session's wakes resume its thread on, over its control socket: a second app-server would write the thread under the one that holds it. Only for a launched session that is idle, after the waiting `Stop` hook is let go. The denrei plugin's hooks don't fire for it; Codex runs the user's own `PreCompact` and `PostCompact` hooks, if any.
- **These commands run with the user's own configuration**, as the agent or Git would in the user's terminal in that directory, since a paired device can already have the agent run anything there. denrei doesn't try to keep out what that configuration loads or runs: a Git clean filter, a partial clone's fetch, Claude Code's project settings and context, the MCP servers Codex enables. It keeps out what is cheap and certain: the agents' tools and hooks where the command needs none, Git's pagers, diff drivers and file system monitor, a working tree outside the session's directory, and any write to the session's conversation.
- **Apps' own commands aren't listed.** `/rename`, `/copy` and `/export` are the app's; Claude Code's `/rename` isn't offered, so it isn't there twice.

## Consequences

- A command that goes through the model is the model's doing, not the agent's own handling of a typed command: it may decline or misread it, and a skill it invokes may ask for approval.
- Built-ins that change a session (`/compact`, `/model`, `/effort`, `/clear`) work only in a session launched from a device. A session that runs at the Mac belongs to whoever is at its terminal, and the daemon can't restart it.
- A `user_only` command is listed but can't be run from a device. `claude --bg --resume <id> "/command"` might run it in a launched session, but that prompt is the one that binds the session back, so it would need another way to bind ([Q19](../open-questions.md#q19-slash-commands-the-model-cant-run-in-launched-sessions)).
- The user's own `PreCompact` and `PostCompact` hooks don't run for a compaction from a device, as all hooks are off for its `claude -p`.
- MCP servers' prompts aren't listed: listing them would start the project's MCP servers. `/context` runs without them too, so it doesn't count their tools.
- Claude Code's bundled skills offered are the ones of the version the table was made from; a newer one is offered only once the table has it. Its list format and `initialize` request are Claude Code's SDK protocol; if they change, the list can't be read and only the device's own built-ins remain.
- Codex's usage, through its app server, is left for later.
- A review by Codex's `/review` isn't part of the session's conversation: the model doesn't see it unless the user sends it on. Its thread runs in the session's directory with the user's Codex configuration, so it reads the project as the session would.
- `/btw` calls the model with the whole conversation, as a turn would, and its answer is a fork's: the next turn doesn't know it was asked.
- A Codex compaction whose end the daemon doesn't see (its time is up, the daemon restarts) is told as failed, though Codex may finish it; the next turn then has the compacted conversation. A client that starts a turn in the thread meanwhile, at the same app-server or another, isn't kept out ([02-agent-adapters](../spec/02-agent-adapters.md#commands-the-daemon-runs)).
- The app falls back on an older Mac: `commands.list` is `unsupported` there, so it offers `/model` (by `launch.settings`) and sends anything else as text, which the model reads the same way.
