# 01. Architecture

Related ADRs: [0003](../adr/0003-rust-host.md), [0005](../adr/0005-p256-identities-and-e2e.md), [0009](../adr/0009-direct-connections-only.md), [0010](../adr/0010-mac-app-runs-the-daemon.md), [0011](../adr/0011-official-builds-and-push-gateway.md), [0012](../adr/0012-webrtc-with-str0m.md), [0013](../adr/0013-mac-distribution.md), [0015](../adr/0015-local-network-only.md), [0017](../adr/0017-signaling-through-a-relay.md), [0024](../adr/0024-the-daemon-runs-device-sessions.md), [0025](../adr/0025-no-agent-plugins.md)

## Components

| Component | Where | Responsibility |
| --- | --- | --- |
| Denrei for Mac | Host | A Swift menu bar app; release builds are signed with Developer ID and notarized. It bundles the `denrei` binary (`Contents/Helpers/denrei`), runs `denrei daemon` as its child with the build's gateway (`--gateway`) and its menu's hub setting (`--hub` or `--no-hub`), and offers on first launch to open at login (a setting in its menu). It shows status (the relay's state among it), pairing (QR code and fingerprint words) and devices, and can install the `denrei` command-line tool. Release builds update themselves with Sparkle, from the appcast on the website and the zips on GitHub Releases, and also install with a Homebrew cask ([ADR-0010](../adr/0010-mac-app-runs-the-daemon.md), [ADR-0013](../adr/0013-mac-distribution.md), [mac/README.md](../../mac/README.md)) |
| `denrei` binary | Host (inside the Mac app) | A single Rust binary. `denrei daemon` is the long-running daemon. The other subcommands are the CLI: `init`, `pair`, `devices` (`list`, `revoke`, `rename`), `status`, `end`, `resume`, `doctor`, `config check`, and, in development builds with the Cargo feature `dev-client`, `dev-client`. `denrei hook`, which an installed agent plugin runs, does nothing |
| Agent plugins | Host, where still installed | Denrei doesn't need them. Their hooks run `denrei hook`, which does nothing ([02-agent-adapters](02-agent-adapters.md#the-agent-plugins)) |
| Gateway | Cloudflare (the project's account for official builds) | A Worker that relays sealed messages. Each Mac's daemon keeps a WebSocket open to the host's Durable Object, and devices send it relay requests under the host's grants: offers for the internet path, pairing offers, sealed commands and unpairings. The object forwards each to the daemon and returns the daemon's sealed reply. It stores nothing, and never carries channel content ([04-transport](04-transport.md#relay)) |
| Website | GitHub Pages (`denrei.hsbrysk.dev`) | The project's pages, the privacy policy and support (`site/`), and the Mac app's appcast (`appcast.xml`) ([08-setup-and-operations](08-setup-and-operations.md#publishing-the-mac-app)) |
| Denrei app | iPhone / iPad | Pairing, host and session lists, the session chat, the composer (text, images, voice), approvals, launching sessions, settings. It connects through `denrei-device` ([ADR-0035](../adr/0035-the-iphone-app-on-the-device-core.md)), and what it shows of a Mac's sessions and launches is `denrei-app`'s to say ([ADR-0033](../adr/0033-one-app-core-in-rust.md)) |
| Denrei for Android | Android | The same, with sharing to a session and the widget, on the cores `denrei-device` and `denrei-app` ([10-android-app](10-android-app.md)) |
| Share Extension | iPhone / iPad | Sends text, URLs and images from other apps to a session |
| Notification extension | iPhone / iPad | Opens what a Mac's notification says, and writes its text ([07-ios-app](07-ios-app.md#notifications)) |
| Widget extension | iPhone / iPad | The attention widget: how many sessions need you, as the app last saw them ([07-ios-app](07-ios-app.md#widget)) |

### Inside the daemon

| Part | Code (`daemon/crates/denrei-daemon/src/`) | Responsibility |
| --- | --- | --- |
| Store | `store.rs`, `../migrations/` | SQLite through `rusqlite`, in WAL mode. The engine's in-memory state is authoritative while the daemon runs; the store makes it survive a restart. Each engine operation is written in one transaction, together with the events it emitted |
| LocalControl | `control.rs`, `codesign.rs` | The Unix socket that the CLI and the Mac app use ([below](#local-control-socket)), and the check of the code signature of the process at its other end. It also runs the reads an agent's event needs (diffs, transcripts, file checks, images) off the engine lock, each with a time limit |
| Engine | `engine.rs` | The session, turn, instruction and approval state machines ([03-session-lifecycle](03-session-lifecycle.md)). It takes the agents' events from the drivers below, and device commands |
| Plugins | `plugins.rs` | Finds Denrei's agent plugins that are still installed, for `denrei status`, `denrei doctor` and the Mac app's menu ([02-agent-adapters](02-agent-adapters.md#the-agent-plugins)) |
| Launches | `launch.rs`, `engine/launches.rs` | Takes the launches devices ask for (candidates, limits, worktrees, settings, resuming) and binds each to its session, which the daemon then runs ([02-agent-adapters](02-agent-adapters.md#launching-sessions-from-a-device)). The agents' commands run in a runner off the engine lock |
| Claude Code processes | `owned.rs`, `engine/owned.rs` | Runs the Claude Code sessions devices launch or resume, one `claude -p` process each with stream-json on its pipes: what it reports goes to the engine as events, and what the engine decides goes back as user messages and control responses. Lets an idle process go, and watches Claude Code's session records for the conversation opened at the Mac ([02-agent-adapters](02-agent-adapters.md#claude-code-1)) |
| Codex threads | `owned/codex.rs`, `engine/owned_codex.rs` | Runs the Codex sessions devices launch or resume as threads on the user's resident Codex app-server, as one more JSON-RPC client of it (`codex app-server proxy`): what the app-server reports goes to the engine as events, and instructions, approvals, stops and `/compact` go back as its requests and answers. Lets an idle thread go, and connects again after a lost connection. `launch/writers.rs` tells which threads another Codex has open, which go on in a copy ([02-agent-adapters](02-agent-adapters.md#codex-1)) |
| Mirror | `engine.rs`, `diff.rs`, `transcript.rs` | Turns what the agents report into events for devices: user prompts, assistant text, tool calls with diffs and output excerpts, approvals and notices. It also reads the transcript for assistant text written between tool calls, for the turns of a conversation open at the Mac, and to catch up on what was said there. Outgoing text is masked (`redact.rs`, [06-security](06-security.md#masking)), except the ids and protocol values that route events |
| EventLog | `engine.rs`, `store.rs` | Appends events per session with a sequence number, serves resume requests and prunes old events ([Retention](#retention)) |
| Attachments | `attach.rs`, `engine/attachments.rs` | Receives chunked uploads from devices, verifies and stores them, and turns them into file references for the agent. Stores copies of images the agents read ([02-agent-adapters](02-agent-adapters.md#attachments)) |
| Files | `files.rs` | Finds the pages and images on the Mac that a reply names, and reads them for devices ([05-protocol](05-protocol.md#files-a-reply-names)) |
| Usage | `usage.rs` | Measures how much of the Mac's CPU, memory and disk is in use, and its battery's charge, when a device asks ([05-protocol](05-protocol.md#hostusage)) |
| Channels | `link.rs`, `channels.rs` | End-to-end encrypted channels with devices ([06-security](06-security.md#channel-handshake)), whatever path each came by, kept by channel id; one device can have several at once. It decrypts device commands, encrypts outgoing events, and keeps channels for resumption |
| LocalLink | `local.rs`, `local/lan.rs`, `bonjour.rs` | The TCP listener, which serves only peers on the local network, and its Bonjour registration with the discovery tags ([04-transport](04-transport.md#local-path)). Each accepted connection carries one channel |
| RtcLinks | `internet/` | WebRTC data channels for the internet path, through `denrei-rtc` ([04-transport](04-transport.md#denrei-rtc)). It answers the sealed offers that come through the relay, within the limits in [04-transport](04-transport.md#signaling) |
| Relay | `relay/` | The WebSocket to the host's object at the gateway (`relay/socket.rs`): it proves the host key on each connection, pings every 30 s and connects again with backoff. It opens the sealed messages devices send through it, and returns the sealed replies, within the gateway's wait. It also issues the grants devices get in `paired` and `welcome` ([04-transport](04-transport.md#relay)) |
| Notifications | `notify.rs`, `engine/notify.rs` | The engine says what devices are to be told of when work stands still, and to whom ([03-session-lifecycle](03-session-lifecycle.md#notifications)). The sender signs each and hands it to the gateway, or to a hub from a Mac set to the local network only, with its further tries. On a hub it takes those of other Macs ([04-transport](04-transport.md#notifications)) |
| Devices | `engine/devices.rs`, `pairing.rs`, `keys.rs`, `keychain.rs` | Paired device records and their keys, pairing sessions, and the host's own keys |

The daemon runs as a child of the Mac app. It also runs on its own (`denrei daemon`) for development: with the local path only, or with a gateway from `--gateway` or `[relay] gateway` in the configuration. With `transport.internet = false` (the local network only mode, [ADR-0015](../adr/0015-local-network-only.md)) it doesn't connect to any gateway. The agents the daemon follows are the ones it runs for devices ([ADR-0024](../adr/0024-the-daemon-runs-device-sessions.md)); it knows nothing of a conversation the user runs at the Mac but what the agents' own files say of it.

### Files

| Path | Contents |
| --- | --- |
| `~/Library/Application Support/denrei/` | The data directory (`0700`). At every start the daemon tries to leave it out of Time Machine backups, and logs a warning if it can't: a restored copy would bring back discovery keys and address generations that devices have moved past |
| `…/denrei.db` | The SQLite database ([Persistence](#persistence-daemon-sqlite)), with its `-wal` and `-shm` files (`0600`) |
| `…/host_sign.pem`, `…/host_box.pem` | The host keys (`0600`), in a build that isn't signed with a team identifier. A signed build keeps them in the login keychain instead, and moves files it finds here into it ([06-security](06-security.md#host-key-storage)) |
| `…/control.sock` | The local control socket |
| `…/daemon.lock` | Held (`flock`) by the running daemon, so that only one daemon starts |
| `…/attachments/` | Uploaded images and videos, stills of the videos, and agent images ([02-agent-adapters](02-agent-adapters.md#attachments)) |
| `~/.config/denrei/config.toml` | The configuration (`0600`, in a `0700` directory) ([08-setup-and-operations](08-setup-and-operations.md#configuration)); `DENREI_CONFIG` names another file. The daemon writes it on first start, every item commented out at its default |
| `~/Library/Logs/denrei/` | Logs (`0700`) ([08-setup-and-operations](08-setup-and-operations.md#logs)) |
| `~/Library/Preferences/<bundle ID>.plist` | The Mac app's preferences, such as whether it checks for updates automatically and when it last did |
| `~/Library/Caches/<bundle ID>/`, `~/Library/HTTPStorages/<bundle ID>/` | The Mac app's update downloads while it installs one, and the URL cache of its update checks |

`DENREI_HOME` puts all of these under one directory (used by tests). `DENREI_CONTROL_SOCK` moves only the control socket.

**Modes.**

- **Umask.** The daemon, `denrei init` and `denrei dev-client` run with the umask `077`, so what they create is the user's alone. The agent commands the daemon runs for launches get the user's own umask back, so what they make in a project has its usual modes.
- **Repair at start.** At every start the daemon sets the data directory to `0700`. It then takes group and other access away from these, as earlier setups may have made them:
  - the data directory;
  - the config file and its directory (when that is Denrei's own, not one `DENREI_CONFIG` points into);
  - the log directory;
  - the database files;
  - any host key files.
- **What it changes.** It changes each one through a descriptor opened without following links, and only a directory, or a regular file with a single name, that belongs to the user. Anything else is left alone, as is the config file when its directory is a link. A change it can't make is logged.
- **Checking.** `denrei doctor` reports the modes ([08-setup-and-operations](08-setup-and-operations.md#denrei-doctor)).

### Local control socket

- **Path**: `~/Library/Application Support/denrei/control.sock`. The directory is `0700` and the socket is `0600`. `DENREI_CONTROL_SOCK` changes the path.
- **Peer check**: the daemon reads the peer's uid (`getpeereid(2)`) and drops connections from another uid. The CLI checks the daemon's uid the same way and refuses a socket served by another user. No token file is needed.
- **Signature check**: a daemon signed with a team identifier takes some requests only from code that meets its app's signature requirement (the Mac app it is bundled in), checked through the connection's audit token.
  - **Checked**: `pair`, every `app` request, `client` and the CLI commands other than those below.
  - **Open to any process of the user**: hooks and the CLI commands `ping`, `status`, `local`, `internet`, `off`, `devices.list`, `devices.revoke`, `devices.rename`, `resume.list` and `resume.release`.

  An unsigned build checks no signature ([06-security](06-security.md#control-socket)).
- **Framing**: newline-delimited JSON, one request per connection. The first line says what the connection is:

  | First line | From | What follows |
  | --- | --- | --- |
  | `{"type":"hook",...}` | The `denrei hook` of Denrei up to 0.1.4, run by an agent plugin | One `result` without output, at once. What else the request carries isn't read ([02-agent-adapters](02-agent-adapters.md#the-agent-plugins)) |
  | `{"type":"cli","cmd":"...","args":{...}}` | The CLI and the Mac app | One `result`. `cmd` is `ping` (the version, and in `peers` whether and how the daemon checks signatures), `status` (with `outdated` and `installed_plugins` as the app's `status` has them), `off` (what `denrei end` sends; `args.session`: an id, or the id without its `claude:` or `codex:` prefix; or `args.all`: `true` for every open session; anything else, neither of them included, is an error and ends nothing), `local` (the local path's port), `internet` (the internet path's state), `devices.list` (`args.all` includes revoked devices), `devices.revoke` (`args.device`), `devices.rename` (`args.device`, `args.name`), `resume.list` (the conversations devices started or resumed) or `resume.release` (`args.session`, `args.interrupt_turn`: hands one to a terminal, answered once it is free or can't be; [02-agent-adapters](02-agent-adapters.md#opening-them-at-the-mac)) |
  | `{"type":"app","cmd":"...","args":{...}}` | The Mac app | One `result` ([below](#requests-from-the-mac-app)) |
  | `{"type":"pair"}` | The Mac app, and `denrei pair` in a build without the signature check | `pair_ticket` (the link to show as a QR code), `pair_candidate` (the device's name, model and the six words to compare), answered by `{"type":"pair_confirm","ok":true\|false}`, then `pair_done` (`ok`, `message`, and the message's `detail` from [05-protocol](05-protocol.md#text-codes)): when both have confirmed and the device is added, or when the attempt ends otherwise (a cancel on either side, the device leaving, or 5 minutes after the device's request). An `ok: false` after an `ok: true` still cancels while the device hasn't confirmed; closing the connection cancels ([06-security](06-security.md#pairing)) |
  | `{"type":"client","device":"..."}` | `denrei dev-client`, in builds with the `dev-client` feature only (others refuse it as a bad request) | Application messages ([05-protocol](05-protocol.md)) as JSON lines in both directions, without the encryption layers. `device` is the name shown in events (default `dev-client`) |

- **Result**: `{"type":"result","output":{...}?,"message":"..."?}`. The CLI prints `message`. A request that fails has `output` `{"error":"..."}`.
- **Limits**: the daemon reads at most 8 MiB per request, and closes a connection whose first line doesn't arrive within 5 seconds.
- **One daemon**: the daemon takes `daemon.lock` first and refuses to start when another daemon holds it or answers on the socket. It removes a stale socket, never another kind of file, and on exit it removes only a socket it created.

### Requests from the Mac app

The Mac app sends `{"type": "app", "cmd": "status"}`, one request per connection like the CLI. Its only other request is `codex.resident`, which starts Codex's resident app-server if it doesn't run and answers with the path of its control `socket`, for opening the ChatGPT app on it ([08-setup-and-operations](08-setup-and-operations.md#one-codex-for-the-chatgpt-app-too)). The gateway reaches the daemon over the daemon's own connection, so nothing passes through the app.

**`status`** answers:

```json
{"version": "0.1.0", "local": {"port": 51234}, "devices": 2,
 "outdated": [{"device": "My iPhone", "too_old": "device"}],
 "continued": [{"id": "01a2a381-…", "title": "Fix the build", "device": "iPhone", "at": 1798039486455}],
 "installed_plugins": [{"agent": "codex", "plugin": "denrei@denrei",
   "remove": ["codex plugin remove denrei@denrei"]}],
 "pairing": false,
 "relay": {"state": "connected", "since": 1802860000},
 "internet": {"enabled": true, "attempts": 1, "pairing": false,
              "last": {"at": 1802860000, "mode": "device", "result": "connected"}}}
```

- `local` is `null` when the local path isn't running. `devices` counts paired devices that aren't revoked.
- `outdated` lists the paired devices last refused for their protocol revisions: a channel whose `hello` doesn't fit, or a sealed command written in a revision the daemon doesn't speak ([05-protocol](05-protocol.md#versions-and-compatibility)), by their current name: `too_old` is `device` (update denrei on the device) or `mac` (update Denrei for Mac). A fitting `hello` from the device takes it off. The list is kept in the database, so it outlasts a restart of the daemon; revoking a device, or pairing it anew, takes it off too.
- `continued` lists the conversations that were open in a terminal at the Mac and went on on a device in the last 5 minutes ([02-agent-adapters](02-agent-adapters.md#closing-a-terminal-for-a-device)), each with an `id`, `title?`, `device` and `at` (ms), and those opened in a terminal while a turn of a device ran, with `opened`: the terminal doesn't have that turn. The app posts a notification for each it hasn't seen.
- `installed_plugins` lists Denrei's agent plugins that are still installed, with the shell commands that uninstall each ([02-agent-adapters](02-agent-adapters.md#the-agent-plugins)). While there is one, the menu has **Denrei's Plugins Aren't Needed Anymore…**, which shows the commands.
- `relay` is the relay connection's state: `connected` with `since` (Unix seconds), `connecting` with the `reason` the last try ended, if any, or `off` with a `reason`: `local network only`, `no relay gateway` (none given) or `this Mac has no host keys`.
- `internet.enabled` is false, with one of the same reasons, when there is no relay.
- `internet.attempts` counts the attempts open, and `internet.pairing` says whether devices may pair over the internet path.
- `internet.no_address` is `true` when the latest answer the daemon gathered had no candidate (no STUN reply and no router mapping), absent otherwise. On a Mac, Local Network access for Denrei for Mac is the usual cause. While the relay is connected, the menu then says so and offers to open Privacy & Security.
- `internet.last` is the last attempt (`null` before the first). Its `result` is `connected` (its data channel opened), `failed` or `rejected`. The last two carry a `reason`: a `closed` reason of `denrei-rtc` ([04-transport](04-transport.md#denrei-rtc)), a rejection code, or a local one.
- `denrei status` shows the relay and the internet path; `denrei doctor` checks the internet path and its last attempt.

Pairing and devices use the same requests as `denrei pair` and `denrei devices` (`pair`, `devices.*`).

## Data flows

### An instruction from a device

```
[Device] command prompt.send {s, text, attachments, epoch?, after_seq?}
  → channel → Channels → Engine: accept (rc on, fresh, this epoch) and queue FIFO
  → between turns: Claude: a user message on the process's input; Codex: turn/start
  → the agent's turn runs; what it reports becomes events in the log → devices
```

### An approval

```
[Agent] Claude: can_use_tool; Codex: item/*/requestApproval → its driver → Engine: approval #n pending
  → EventLog: approval.requested (full tool input, diff)
  → Channels: devices show it
[Device] command approval.decide {s, n, decision, digest?}
  → Engine: only if #n is the latest and still open on devices
  → its driver answers the agent: allow / deny (Claude: with updatedPermissions for "allow for this session")
```

### Launching from a device

```
[Device] launch.candidates → the daemon returns recent working directories
[Device] launch.models → the agent's models, cached for an hour: Codex's catalog (codex debug models), Claude Code's (its answer to initialize, or the daemon's list when it can't be read; the config's, if set)
[Device] launch.defaults → the model, effort and permission mode the agent runs with there when nothing is chosen, as its own command says
[Device] commands.list → the session's slash commands: Claude Code's (its answer to initialize, in the session's directory) or Codex's skills (codex app-server skills/list), cached for 10 minutes
[Device] launch.start {agent, path, worktree, prompt?, attachments, model?, effort?, mode?}
  → Claude: the session is created rc on at once; the daemon runs claude -p --session-id <id> (or --resume <id>)
            and writes the prompt to it as the first user message
  → Codex: codex app-server daemon start, then codex app-server proxy; initialize, thread/start {cwd}
  → EventLog: launch.updated {state: starting}
[Agent] Codex: thread/start answered → bind: the session codex:<thread id> is created rc on
  → EventLog: launch.updated {state: bound, session}, session.connected {by: device}
  → Codex: turn/start with the prompt and the launch's settings; item/* and turn/* are mirrored
```

## Persistence (daemon SQLite)

The database is `denrei.db` in the data directory. Its schema is the migrations in `daemon/crates/denrei-daemon/migrations/`, applied in order; `PRAGMA user_version` holds the number applied, and a daemon refuses a database made by a newer one. The tables follow [03-session-lifecycle](03-session-lifecycle.md). The schema as of migration 23, in summary (some indexes and column defaults are left out):

```sql
-- Sessions and their state machines (03-session-lifecycle)

CREATE TABLE sessions (
  id                  TEXT PRIMARY KEY,    -- 'claude:<session_id>' / 'codex:<thread id>'
  agent               TEXT NOT NULL,       -- claude | codex
  agent_session_id    TEXT NOT NULL,       -- the agent's own id
  cwd                 TEXT NOT NULL,
  label               TEXT,                -- user-chosen short name (also used on the lock screen)
  surface             TEXT NOT NULL,       -- launched (terminal | desktop: sessions Denrei up to 0.1.4 followed)
  status              TEXT NOT NULL,       -- active | closed
  rc                  INTEGER NOT NULL,    -- 1 = on
  rc_epoch            INTEGER NOT NULL,    -- +1 on each rc on
  rc_epoch_at         INTEGER NOT NULL,    -- when the current epoch began
  synced              INTEGER NOT NULL,    -- 0 from a daemon restart until recovery has settled the session, else 1
  turn_state          TEXT NOT NULL,       -- idle | running | awaiting_approval | stopping
  turn_gen            INTEGER NOT NULL,    -- +1 for each new turn
  turn_origin         TEXT,                -- pc | device
  aside               INTEGER NOT NULL DEFAULT 0,  -- 1 while no turn runs and turn_state only shows what a background subagent asks for
  turn_prompt_id      TEXT,                -- unused (NULL)
  delivery_command_id TEXT,                -- instruction handed over that nothing showed the agent received yet
  stop_requested      INTEGER NOT NULL DEFAULT 0,  -- only read, as set by Denrei up to 0.1.4
  approval_seq        INTEGER NOT NULL DEFAULT 0,  -- the latest approval number n
  created_by          TEXT NOT NULL,       -- pc | device
  created_at          INTEGER NOT NULL,
  last_active_at      INTEGER NOT NULL,
  closed_at           INTEGER,
  last_seq            INTEGER NOT NULL DEFAULT 0,  -- the session's latest event
  transcript_path     TEXT,                -- read for assistant text between tool calls
  transcript_offset   INTEGER NOT NULL DEFAULT 0,
  transcript_file     TEXT,                -- the file transcript_offset is in and the bytes before it (dev:ino:fingerprint)
  check_turn          INTEGER NOT NULL DEFAULT 0,  -- unused (0)
  transcript_echoes   TEXT,                -- JSON list: keys of delivered instructions the cursor may not have passed
  transcript_reply_at INTEGER              -- the offset a reply at the Mac goes on from whose prompt devices were shown
);

-- Instructions from devices (FIFO by arrival order)
CREATE TABLE prompts (
  command_id    TEXT PRIMARY KEY,          -- device-generated, for idempotency
  session_id    TEXT NOT NULL,
  device_id     TEXT NOT NULL,
  text          TEXT NOT NULL,
  attachments   TEXT NOT NULL,             -- JSON list of attachment ids
  sent_at       INTEGER NOT NULL,          -- the device's clock, as sent
  received_at   INTEGER NOT NULL,
  state         TEXT NOT NULL              -- queued | delivered | discarded | rejected
);

CREATE TABLE approvals (
  session_id     TEXT NOT NULL,
  seq            INTEGER NOT NULL,         -- the approval number n
  turn_gen       INTEGER NOT NULL,
  tool_use_id    TEXT,
  tool_name      TEXT NOT NULL,
  input_json     TEXT NOT NULL,
  suggestions    TEXT,                     -- Claude permission_suggestions
  status         TEXT NOT NULL,            -- pending | allowed | denied | expired
  device_open    INTEGER NOT NULL,         -- 1 while pending
  decided_by     TEXT,                     -- device id | pc
  decision       TEXT,                     -- allow | allow_session | deny
  reason         TEXT,
  expires_at     INTEGER NOT NULL,
  PRIMARY KEY (session_id, seq)
);

-- Device decisions recorded but not yet taken by the driver waiting for them: after a
-- restart they are reported as no longer waiting, not as decided
CREATE TABLE handoffs (
  session_id TEXT NOT NULL,
  seq        INTEGER NOT NULL,
  PRIMARY KEY (session_id, seq)
);

-- The latest stop each sender sent to a session, by the sender's own clock
-- (03-session-lifecycle#ordering-and-freshness)
CREATE TABLE stops (
  session_id TEXT NOT NULL,
  owner      TEXT NOT NULL,                -- a paired device's id, or local:<name>
  sent_at    INTEGER NOT NULL,
  PRIMARY KEY (session_id, owner)
);

-- Per-session event log that devices resume from
CREATE TABLE events (
  session_id    TEXT NOT NULL,             -- '' for host-wide events
  seq           INTEGER NOT NULL,
  kind          TEXT NOT NULL,
  body_json     TEXT NOT NULL,             -- the whole event, already masked
  created_at    INTEGER NOT NULL,
  PRIMARY KEY (session_id, seq)
);
-- The diffs a session's tools proposed, for vocab.get (05-protocol#vocabulary)
CREATE INDEX events_diffs ON events (session_id, seq)
  WHERE kind = 'tool.started' AND body_json LIKE '%"diff"%';

-- Commands already processed, so retries after a reconnect are not applied twice
CREATE TABLE commands_seen (
  command_id    TEXT PRIMARY KEY,
  device_id     TEXT NOT NULL,             -- the sender's name
  result_json   TEXT NOT NULL,
  seen_at       INTEGER NOT NULL,
  owner         TEXT                       -- a paired device's id, or local:<name>: a command_id is one sender's alone
);

-- Results of sealed commands that came through the relay, until the device's next channel has them
CREATE TABLE sealed_results (
  command_id   TEXT NOT NULL,
  device_id    TEXT NOT NULL,
  result_json  TEXT NOT NULL,
  at           INTEGER NOT NULL,           -- ms since the Unix epoch
  PRIMARY KEY (device_id, command_id)
);

-- Launches and attachments (02-agent-adapters)

CREATE TABLE launches (
  id             TEXT PRIMARY KEY,         -- 8 characters, shown to devices
  secret         TEXT NOT NULL,            -- unused (empty)
  device_id      TEXT NOT NULL,
  device_name    TEXT NOT NULL,
  command_id     TEXT NOT NULL UNIQUE,     -- of launch.start; a retry gets the same launch, and the prompt keeps it
  agent          TEXT NOT NULL,            -- claude | codex
  path           TEXT NOT NULL,            -- the candidate the device named
  cwd            TEXT NOT NULL,            -- where the agent was started (resolved)
  worktree       INTEGER NOT NULL,
  prompt         TEXT NOT NULL,            -- the device's instruction, until it is queued
  attachments    TEXT NOT NULL,            -- JSON list of attachment ids, with the prompt
  sent_at        INTEGER NOT NULL,
  state          TEXT NOT NULL,            -- starting | bound | failed | cancelled | ended
  reason         TEXT,
  short_id       TEXT,                     -- a background session's short id (claude --bg), for its attach hint
  session_id     TEXT,                     -- once bound
  exec_pid       INTEGER,                  -- Claude Code: the daemon's process
  exec_start     TEXT,                     -- ... its start time
  exec_path      TEXT,                     -- ... and its executable
  stop_pending   INTEGER NOT NULL,         -- what was started is still to be stopped: a bound Codex launch being ended (reason: the one it ends with)
  model          TEXT,                     -- the settings chosen by the device; NULL: the agent's default
  effort         TEXT,
  mode           TEXT,                     -- Claude Code's permission mode
  restarting     INTEGER NOT NULL,         -- unused
  waking         INTEGER NOT NULL,         -- unused
  settings_pending INTEGER NOT NULL,       -- unused
  owned          INTEGER NOT NULL,         -- the daemon runs the conversation: Claude Code in a process of its own, Codex as a client of its thread
  owned_started  INTEGER NOT NULL,         -- ... and Claude Code has begun it (later processes resume it), or the daemon has opened the Codex thread (later opens don't read it for a turn first)
  dir_dev        INTEGER,                  -- the directory its conversation runs in: device (not compared: it may change with a restart of the Mac),
  dir_ino        INTEGER,                  -- ... inode
  dir_path       TEXT,                     -- ... and canonical path; every later start or open checks it is still there
  codex_turn     TEXT,                     -- Codex: the id of the turn the session shows, as the daemon last knew it,
  codex_turn_gen INTEGER,                  -- ... the session's turn generation it is,
  codex_turn_owner TEXT,                   -- ... and whose it is: ours | mac | unsure | unknown (not told yet); after a restart the turn running keeps that generation only if Codex names it by this id, and this owner only until the message that opened it settles whose it is
  codex_sent     TEXT,                     -- Codex: the id of the instruction sent last, which the first message of the turn it began names (clientId)
  turn_ran       INTEGER NOT NULL,         -- Codex: a turn has run in the thread (one was seen, or Codex resumed it), so Codex can open it again; a new thread without one is asked of Codex at a restart
  codex_open     INTEGER NOT NULL,         -- Codex: the daemon has the thread open, or last had it, and something of the session may run in it; a restart opens it again, and End asks Codex
  codex_check    INTEGER NOT NULL,         -- Codex: a daemon that didn't look at what the thread ran let go of it: End asks Codex
  codex_work     TEXT NOT NULL,            -- Codex: the commands and subagents the thread's turns started, as a JSON array: id, turn, owner (ours | mac | unsure), agent, given? (a subagent: another turn that gave it work since), told (devices know that End left it)
  created_at     INTEGER NOT NULL,
  updated_at     INTEGER NOT NULL
);

CREATE TABLE attachments (
  id            TEXT PRIMARY KEY,
  kind          TEXT NOT NULL,             -- upload | agent
  device_id     TEXT,                      -- the uploading device (uploads)
  session_id    TEXT,                      -- once used by a session, or the agent's session
  launch_id     TEXT,                      -- used by a launch.start
  file          TEXT NOT NULL,             -- name in the attachments directory
  mime          TEXT NOT NULL,
  bytes         INTEGER NOT NULL,
  sha256        TEXT NOT NULL,             -- hex
  received      INTEGER NOT NULL,          -- bytes written so far
  state         TEXT NOT NULL,             -- uploading | ready
  width         INTEGER,
  height        INTEGER,
  thumb         TEXT,                      -- base64 JPEG preview
  source_sha256 TEXT,                      -- agent images: the content they were made from
  created_at    INTEGER NOT NULL,
  touched_at    INTEGER NOT NULL,          -- last upload step or use
  shown         INTEGER NOT NULL DEFAULT 0 -- a session's events name it, so paired devices may get it
);

-- The commands and subagents that ran beside a session's turns
-- (02-agent-adapters#background-tasks-on-a-device)
CREATE TABLE tasks (
  session_id       TEXT NOT NULL,
  id               TEXT NOT NULL,          -- the agent's: a task, an item or a thread
  kind             TEXT NOT NULL,          -- shell | subagent
  state            TEXT NOT NULL,          -- running | done | failed | stopped | ended
  title            TEXT NOT NULL,
  command          TEXT,
  agent_type       TEXT,
  by               TEXT,                   -- mac | unsure; NULL: the session's own
  started_at       INTEGER,
  ended_at         INTEGER,
  exit             INTEGER,
  output           TEXT,                   -- the end of what it wrote, masked
  output_truncated INTEGER NOT NULL DEFAULT 0,
  output_binary    INTEGER NOT NULL DEFAULT 0,
  updated_at       INTEGER NOT NULL,
  PRIMARY KEY (session_id, id)
);

-- Devices and the host (06-security)

CREATE TABLE devices (
  id            TEXT PRIMARY KEY,          -- base32, derived from the signing key
  name          TEXT NOT NULL,             -- shown in denrei devices and in the app
  model         TEXT NOT NULL,
  sign_key      BLOB NOT NULL,             -- P-256 public key, 65-byte uncompressed SEC1
  box_key       BLOB NOT NULL,             -- P-256 public key for sealed messages, same form
  added_at      INTEGER NOT NULL,
  revoked_at    INTEGER,
  last_seen_at  INTEGER
);

-- Small host-wide values, such as the discovery key and its epoch, the local port, and the
-- floor that a session made again after a purge starts its epoch, turn generation and
-- approval numbers above
CREATE TABLE meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);

-- Paired devices refused for their protocol revisions, until one of their channels is
-- served (05-protocol#when-the-two-dont-fit); only the enrollment refused is shown
CREATE TABLE outdated_devices (
  device_id  TEXT PRIMARY KEY,
  enrollment INTEGER NOT NULL,             -- the refused enrollment's added_at
  too_old    TEXT NOT NULL                 -- device | mac
);

-- Ids of the signaling messages taken, until they can't be taken again anyway, so a
-- replay is refused after a restart too (05-protocol#signaling-messages)
CREATE TABLE signal_ids (
  id    BLOB PRIMARY KEY,                  -- 16 bytes
  until INTEGER NOT NULL                   -- Unix s
);
```

Relay requests are not stored: the daemon answers each as it comes, and what has to survive a restart (the ids of signaling messages taken, results of sealed commands) has its own table above.

### Retention

The daemon runs its maintenance hourly:

| What | Kept |
| --- | --- |
| Events | Per session, the newest `events.retain_per_session` (default 5,000, at least 100) or those of the last 30 days, whichever keeps more |
| Sessions | Closed for `attach.closed_session_retention` (default 7 days): deleted with their events, background tasks and attachments ([03-session-lifecycle](03-session-lifecycle.md#transitions)). |
| `commands_seen`, `sealed_results`, prompts no longer queued | 7 days |
| Launches | Ended (failed, cancelled or ended) for `attach.closed_session_retention`, with nothing left to stop, no process of theirs that may still run (a `codex exec` of an earlier version is looked up first, by its pid and start time), and no session |
| Attachments | [02-agent-adapters](02-agent-adapters.md#attachments) |

## Repository layout

```
daemon/                  Rust workspace
  crates/denrei-proto/   wire types, framing, crypto (shared by daemon and tests; test vectors)
  crates/denrei-daemon/  daemon library: store, state machines, adapters, transport
  crates/denrei-rtc/     the internet path's WebRTC data channels, on str0m
  crates/denrei-device/  the device side: pairing, finding a Mac and the channel to it, for both apps
  crates/denrei-app/     what an app makes of the Mac's messages: sessions, their timelines and launches, for both apps
  crates/denrei-ios/     denrei-device (with denrei-rtc) and denrei-app as the one static library the iOS app links, with their C interfaces
  crates/denrei/         the denrei binary (daemon, CLI)
  vendor/                vendored str0m crates
gateway/                 the gateway: Cloudflare Worker (TypeScript, cf CLI; modes.ts names each mode's Worker)
mac/                     Denrei for Mac: Xcode project (XcodeGen), bundles the denrei binary
  DenreiMac/             the app
  DenreiControl/         Swift package: the control socket client
  homebrew/              the Homebrew cask's template
  scripts/               build, release and publish scripts
ios/                     Xcode project (generated from project.yml with XcodeGen)
  Denrei/                app
  DenreiShare/, DenreiWidgets/, DenreiNotify/   the share, widget and notification extensions
  DenreiKit/             Swift package shared by the app and extensions: messages, keys, notifications, shared files, the way into the Rust library
  DenreiTests/, DenreiScreens/   unit tests; screenshots and accessibility audits
android/                 Gradle project
  app/                   the Android app (Kotlin); builds denrei-device for it, with denrei-app in it
  strings/               the texts of the Android app alone
protocol/                test vectors used by both Rust and Swift tests, the scenarios both apps play, and the fingerprint word list
scripts/                 end-to-end tests and build checks
site/                    the website (GitHub Pages), with the Mac app's appcast
docs/model/              Quint model of the session lifecycle, ProVerif models, Kani proofs
docs/spec/, docs/adr/
.claude-plugin/marketplace.json, .agents/plugins/marketplace.json
                         marketplaces with no plugin in them (02-agent-adapters.md, The agent plugins)
```
