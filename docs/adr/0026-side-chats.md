# ADR-0026: Side chats use what the agents have for them, and never the conversation

- Status: Accepted
- Date: 2026-12-24

## Context

Users want to ask something beside a conversation, with its context, while a turn runs, and to go on asking, as the Claude app lets them. The conversation mustn't be disturbed or see it. `/btw` ([ADR-0021](0021-slash-commands-from-a-device.md)) does a part of this: one question, for Claude Code only, on a fork without tools. Leaving the tools out changes the start of the prompt, so each question pays for the whole conversation again.

What the agents have for it, neither of it documented:

- Claude Code's stream-json process answers a control request `side_question`, during a turn too, with earlier exchanges as `history`, without tools, and writes nothing. It is what the Claude app uses. The answer comes in one piece.
- Codex forks a thread without keeping it (`thread/fork`, `ephemeral`). Its turns stream, and take a configuration, a sandbox and an approval policy of their own. With `experimentalPredictionMode` the fork keeps the start of the prompt, but then has the thread's configuration, whatever it is.

With Claude Haiku 5.5 on a conversation of 39,000 tokens, a question to the process costs $0.0004, against $0.0051 on a fork without tools.

## Decision

- **Claude Code's process is asked**, started for it if the daemon let it go. The fork without tools is what is left where no process of the daemon's has the conversation, or it doesn't know the request.
- **Codex is asked on an ephemeral fork** that may read files with commands and has nothing else, on an app-server of the daemon's own. A sandbox alone doesn't do that: MCP servers, connectors, web search and hooks work outside it, and so does a command that a rule of the user's allows. They are turned off, and Codex must confirm each; a fork it doesn't confirm isn't asked. That takes an app-server of its own: the user's says nothing of the configuration of one thread, and there an unfinished turn would outlive the daemon. `experimentalPredictionMode` would keep more of the cache, but allows no such configuration, so it isn't used. Once the conversation has gone on, the next question gets a new fork: a fork is frozen, and an answer about a turn that runs would otherwise be out of date.
- **`/btw` is the same question by itself**, for both agents.
- **The event log is the history.** Side chats need no table, follow the session's retention, reach every device by the replay, and survive a restart of either side.
- **The Mac says it has them in `welcome`**, not in `commands.list`: the menu item must be right before any list is read, and reading one starts a process.
- **A side chat isn't work of the session's.** It is ended apart from it, so End confirms what the session left without asking whose a side chat's turn or command is.

## Consequences

- An update of either agent may change or drop these requests. A question then takes the other way, or fails with the agent's words; nothing of the conversation is at stake.
- Claude can't read a file for a side question, and its answer doesn't stream. The Claude app's side chat that reads files (`side_chat_v1`) isn't offered to the daemon's processes.
- A side question starts the process of an idle conversation, which then runs until it has been idle for `release_after`.
- Codex shows a turn that runs as interrupted in the fork. The model is told that it may still be running.
- What a side chat may do rests on configuration keys of Codex's. An update that renames one makes the check fail, and side chats with it, until denrei knows the new name; it doesn't make them do more.
- Each Codex question is a turn and counts against the user's rate limits. When Codex is refused for too many requests, it waits and tries again by itself, so an answer can take half a minute.
- The devices of a user share a session's side chats.
