# ADR-0021: Slash commands from a device: the model runs custom ones, the daemon runs built-ins

- Status: Accepted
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

## Consequences

- A command that goes through the model is the model's doing, not the agent's own handling of a typed command: it may decline or misread it, and a skill it invokes may ask for approval.
- Built-ins that change a session (`/compact`, `/model`, `/effort`, `/clear`) work only in a session launched from a device. A session that runs at the Mac belongs to whoever is at its terminal, and the daemon can't restart it.
- A `user_only` command is listed but can't be run from a device. `claude --bg --resume <id> "/command"` might run it in a launched session, but that prompt is the one that binds the session back, so it would need another way to bind ([Q19](../open-questions.md#q19-slash-commands-the-model-cant-run)).
- The user's own `PreCompact` and `PostCompact` hooks don't run for a compaction from a device, as all hooks are off for its `claude -p`.
- MCP servers' prompts aren't listed: listing them would start the project's MCP servers. `/context` runs without them too, so it doesn't count their tools.
- Claude Code's bundled skills offered are the ones of the version the table was made from; a newer one is offered only once the table has it. Its list format and `initialize` request are Claude Code's SDK protocol; if they change, the list can't be read and only the device's own built-ins remain.
- Codex's `/compact`, `/review` and usage, through its app server, are left for later.
- The app falls back on an older Mac: `commands.list` is `unsupported` there, so it offers `/model` (by `launch.settings`) and sends anything else as text, which the model reads the same way.
