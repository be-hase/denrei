# ADR-0025: No agent plugins: denrei follows only the conversations it runs

- Status: Accepted. Amended by [ADR-0027](0027-going-on-with-what-the-mac-has-open.md) on 2026-12-23: a device can go on with a conversation the Mac has open. The plugins were taken out of the repository on 2026-12-24 (below)
- Date: 2026-12-23
- Supersedes [ADR-0001](0001-attach-via-hooks.md) and [ADR-0016](0016-approvals-wait-until-the-user-is-at-the-mac.md); amends [ADR-0003](0003-rust-host.md), [ADR-0006](0006-attachments-as-files.md), [ADR-0021](0021-slash-commands-from-a-device.md), [ADR-0022](0022-codex-permission-modes.md) and [ADR-0024](0024-the-daemon-runs-device-sessions.md)

## Context

There are two ways to work on a conversation from a device:

- **Attached.** A session in a terminal or desktop app is connected with `/denrei:on` or `$denrei:on`. The agent's hooks, registered by a plugin, report it to the daemon, and its `Stop` hook waits for the next instruction ([ADR-0001](0001-attach-via-hooks.md)).
- **Run by the daemon.** A device starts a conversation, or resumes one, and the daemon runs it over the agent's own protocol ([ADR-0024](0024-the-daemon-runs-device-sessions.md)). That ADR left open whether the hooks stay.

With the second, the first gives little. A conversation begun at the Mac is closed there and resumed from the phone under its own id, and is opened at the Mac again the same way. The first costs a lot:

- a plugin to install in each agent, and hooks to trust in Codex, before anything works; most of the setup's trouble shooting is about it;
- a step at the Mac before leaving it. A user who forgot can't reach the session;
- a session that is held by the wait of a hook, with a prompt that can't be used until Esc;
- hook input that says less than the protocols do: the sandbox read from Codex's rollout, instructions that may be dropped, denials at the Mac seen only at the next prompt, turns told apart by the order of hooks;
- a second set of states for all of this, in the engine, the model and the apps.

## Decision

- **denrei follows only the conversations it runs.** The daemon takes no hooks. To go on from the phone with a conversation of the Mac, the user closes it at the Mac and resumes it from the app.
- **The plugins aren't needed, and one that is left does no harm.** Released versions up to 0.1.4 need them, and an installed one stays when denrei for Mac updates. So `denrei hook` stays, for good, and does nothing: it reads its input, contacts nothing, prints nothing and exits 0, for any arguments, and within 2 seconds even when its input never ends. Without the command, the hook would exit with 2, which both agents take as "block": no tool call and no prompt would go through. Only a prompt that is exactly denrei's `on` command is answered, by a block that says how to go on. The control socket's `hook` request stays too, answered without output, since the plugin may run an older `denrei` than the daemon.
- **The hooks stop with 0.1.5**, not one release later. Two ways to connect side by side would need explaining, and there is nothing in between to try.
- **Sessions that are connected when the daemon updates are ended.** They go rc off with a reason that says how to go on. Left connected, they would show as waiting for ever and couldn't be resumed.
- **Telling, not removing.** `denrei doctor`, `denrei status` and the Mac app's menu name an installed plugin and the command that uninstalls it. denrei changes nothing in the agents' configuration, and doesn't propose to remove the marketplace, which can be another repository's of that name or have other plugins installed from it.
- **`plugins/` and the marketplaces stay as they are** until released versions that need them are gone from use. Codex updates its copy of the marketplace from this repository's `main` when it starts, so a change there reaches 0.1.4's users at once.
  - **2026-12-24:** with 0.2.0 released, `plugins/` is gone, and both marketplaces are empty. Codex keeps an installed copy, with its hooks, so 0.1.4 goes on with it there; Claude Code uninstalls it after its copy of the marketplace is updated ([what was tried](../open-questions.md#2026-12-24-claude-code-21357-and-codex-cli-01800-a-plugin-gone-from-its-marketplace)). The parts an installed plugin runs are kept for a test, in `daemon/crates/denrei/tests/plugins/`.
- **`denrei off` becomes `denrei end`.** Every session is one a device started, so what `off` did without an argument, turning off "all connected sessions", would end them all. It is named for what it does, and takes a session or `--all`. `denrei off <session>` keeps working as another name. On the control socket too, ending every session has to be said (`all: true`): the `denrei off` of 0.1.4 without a session gets an error that names both ways, and ends nothing.
- **Two checks of attachments go without a replacement.** A hook of the plugin kept a Codex session from opening, with `view_image`, an image attached to another session. Codex's app-server gives a client no way to refuse a tool call that needs no approval. The check never covered shell commands, which read the same files, so what it kept out was a mistake rather than an attempt. The plugin's hook also checked a Claude Code conversation opened in a terminal at the Mac: its reads of the session's own images were allowed without asking, and those of other sessions' denied. The daemon's check stays, but it is a callback of the processes the daemon runs, so in a terminal Claude Code's own permission rules decide: it asks, unless a rule or a mode allows the read.

## Consequences

- Nothing has to be installed in the agents, and nothing has to be done at the Mac before leaving it.
- A session can't be watched from the phone while it is used in a terminal, but for a Claude Code conversation that a device started and that is open at the Mac, whose words are mirrored from its transcript, and a Codex thread, which a terminal and the daemon can have open together ([ADR-0024](0024-the-daemon-runs-device-sessions.md)).
- A conversation that is busy at the Mac can't be taken over from the phone: it has to be closed there. Whoever left it open at the desk has to go back, or start a new session.
- Approvals of a Codex turn started at the Mac are asked at both ends at once, so the question of when to hand them to the Mac is gone, and with it the look at keyboard and mouse input ([ADR-0016](0016-approvals-wait-until-the-user-is-at-the-mac.md)).
- The engine still has the transitions of attached sessions, which nothing reaches, and the model still covers them. They are removed in steps of their own, the model with them.
  - **2026-12-24:** they are gone from the engine, the model and the specification. What stays reads an older database, whose attached sessions end as the daemon starts, and keeps `denrei hook`, the `hook` request and the wire format as above.
- The wire format keeps `surface`, `rc`, `synced`, `session.rc_off` and `session.close`, and the texts of attached sessions: apps and Macs update apart ([05-protocol](../spec/05-protocol.md#terminal-sessions-the-plugins-and-the-database)).
