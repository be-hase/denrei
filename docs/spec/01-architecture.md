# 01. Architecture

Related ADRs: [0001](../adr/0001-attach-via-hooks.md), [0003](../adr/0003-rust-host.md), [0005](../adr/0005-p256-identities-and-e2e.md), [0009](../adr/0009-direct-connections-only.md), [0010](../adr/0010-mac-app-runs-the-daemon.md), [0011](../adr/0011-official-builds-and-push-gateway.md), [0012](../adr/0012-webrtc-with-str0m.md), [0013](../adr/0013-mac-distribution.md)

## Components

| Component | Where | Responsibility |
| --- | --- | --- |
| denrei for Mac | Host | A Swift menu bar app; release builds are signed with Developer ID and notarized. It bundles the `denrei` binary (`Contents/Helpers/denrei`), runs `denrei daemon` as its child, offers on first launch to open at login (a setting in its menu), registers for pushes and hands its APNs token and every received push to the daemon. It shows status, pairing (QR code and fingerprint words) and devices, and can install the `denrei` command-line tool. Release builds update themselves with Sparkle, from the appcast on the website and the zips on GitHub Releases, and also install with a Homebrew cask ([ADR-0010](../adr/0010-mac-app-runs-the-daemon.md), [ADR-0013](../adr/0013-mac-distribution.md), [mac/README.md](../../mac/README.md)) |
| `denrei` binary | Host (inside the Mac app) | A single Rust binary. `denrei daemon` is the long-running daemon and `denrei hook` is the hook client. The other subcommands are the CLI: `init`, `pair`, `devices` (`list`, `revoke`, `rename`), `status`, `off`, `doctor`, `config check`, and, in development builds with the Cargo feature `dev-client`, `dev-client` |
| Claude Code plugin | Host | Hooks (`UserPromptExpansion`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PermissionRequest`, `Stop`, `Notification`, `SessionEnd`) and the commands `/denrei:on`, `/denrei:off` and `/denrei:status`. Every hook runs the plugin's `bin/denrei-hook <event>`, which finds the binary and runs `denrei hook --agent claude <event>` ([02-agent-adapters](02-agent-adapters.md#plugins-and-the-hook-launcher) describes the lookup) |
| Codex plugin | Host | Hooks (`UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PermissionRequest`, `Stop`, `Interrupt`, `SessionEnd`) and the skills `$denrei:on`, `$denrei:off` and `$denrei:status`. Every hook runs `bin/denrei-hook <event>`, which runs `denrei hook --agent codex <event>` |
| Push gateway | Cloudflare (the project's account for official builds) | A Worker that holds the APNs key. It checks signed push addresses and requests, and forwards pushes to APNs: signaling for the internet path, notifications and Live Activity updates. Durable Objects keep its rate-limit counters and the renewals already used. It never carries channel content ([04-transport](04-transport.md#push-gateway)) |
| Website | GitHub Pages (`denrei.hsbrysk.dev`) | The project's pages, the privacy policy and support (`site/`), and the Mac app's appcast (`appcast.xml`) ([09-setup-and-operations](09-setup-and-operations.md#publishing-the-mac-app)) |
| denrei app | iPhone / iPad | Pairing, host and session lists, the session chat, the composer (text, images, voice), approvals, launching sessions, settings |
| Notification Service Extension | iPhone / iPad | Decrypts push payloads and builds the visible notification |
| Notification Content Extension | iPhone / iPad | A rich expanded view of an approval request (command, diff) |
| Share Extension | iPhone / iPad | Sends text, URLs and images from other apps to a session |
| Widget extension | iPhone / iPad | Live Activities (lock screen, Dynamic Island) and their App Intents |

### Inside the daemon

| Part | Code (`daemon/crates/denrei-daemon/src/`) | Responsibility |
| --- | --- | --- |
| Store | `store.rs`, `../migrations/` | SQLite through `rusqlite`, in WAL mode. The engine's in-memory state is authoritative while the daemon runs; the store makes it survive a restart. Each engine operation is written in one transaction, together with the events it emitted |
| LocalControl | `control.rs`, `codesign.rs` | The Unix socket that hooks, the CLI and the Mac app use ([below](#local-control-socket)), and the check of the code signature of the process at its other end. It also runs the reads a hook needs (diffs, transcripts, Codex rollouts, file checks, images) off the engine lock, each with a time limit |
| AttachedSessions | `engine.rs` | The session, turn, instruction and approval state machines ([03-session-lifecycle](03-session-lifecycle.md)). It answers hook requests and device commands |
| Launches | `launch.rs`, `engine/launches.rs` | Starts sessions that devices ask for (`claude --bg`, `codex exec`), binds them when their first hook arrives, wakes idle launched Codex sessions, changes their settings (a Claude Code restart, a Codex settings wake), and stops what it started ([02-agent-adapters](02-agent-adapters.md#launching-sessions-from-a-device)). The agents' commands run in a runner off the engine lock |
| Mirror | `engine.rs`, `diff.rs`, `transcript.rs` | Turns hook input into events: user prompts, assistant text, tool calls with diffs and output excerpts, approvals and notices. It also reads the transcript for assistant text written between tool calls. Outgoing text is masked (`redact.rs`, [06-security](06-security.md#masking)), except the ids and protocol values that route events |
| EventLog | `engine.rs`, `store.rs` | Appends events per session with a sequence number, serves resume requests and prunes old events ([Retention](#retention)) |
| Attachments | `attach.rs`, `engine/attachments.rs` | Receives chunked uploads from devices, verifies and stores them, and turns them into file references for the agent. Stores copies of images the agents read ([02-agent-adapters](02-agent-adapters.md#attachments)) |
| Channels | `link.rs`, `channels.rs` | End-to-end encrypted channels with devices ([06-security](06-security.md#channel-handshake)), whatever path each came by, kept by channel id; one device can have several at once. It decrypts device commands, encrypts outgoing events, and keeps channels for resumption |
| LocalLink | `local.rs`, `local/lan.rs`, `bonjour.rs` | The TCP listener, which serves only peers on the local network, and its Bonjour registration with the discovery tags ([04-transport](04-transport.md#local-path)). Each accepted connection carries one channel |
| RtcLinks | `internet/` | WebRTC data channels for the internet path, through `denrei-rtc` ([04-transport](04-transport.md#denrei-rtc)). It answers sealed offers that the Mac app hands over, within the limits in [04-transport](04-transport.md#signaling) |
| PushAddresses | `push/`, `engine/push.rs` | The Mac app's APNs token and binding, the push addresses the daemon signs for it, and the devices' addresses ([04-transport](04-transport.md#push-addresses)) |
| PushSender | `push/alerts.rs`, `push/live.rs`, `push/gateway.rs` | Builds sealed push payloads and sends them to the gateway over HTTPS, with coalescing and rate limits ([08-notifications](08-notifications.md)) |
| Devices | `engine/devices.rs`, `pairing.rs`, `keys.rs`, `keychain.rs` | Paired device records, their keys and preferences, pairing sessions, and the host's own keys |

The daemon runs as a child of the Mac app. It also runs on its own (`denrei daemon`) for development, with the local path only. The daemon doesn't run any agent: the agents run in the terminal, in a desktop app, or as processes the daemon started for a launch, and the daemon only answers their hooks ([ADR-0001](../adr/0001-attach-via-hooks.md)).

### Files

| Path | Contents |
| --- | --- |
| `~/Library/Application Support/denrei/` | The data directory (`0700`). At every start the daemon tries to leave it out of Time Machine backups, and logs a warning if it can't: a restored copy would bring back discovery keys and address generations that devices have moved past |
| `…/denrei.db` | The SQLite database ([Persistence](#persistence-daemon-sqlite)), with its `-wal` and `-shm` files (`0600`) |
| `…/host_sign.pem`, `…/host_box.pem` | The host keys (`0600`), in a build that isn't signed with a team identifier. A signed build keeps them in the login keychain instead, and moves files it finds here into it ([06-security](06-security.md#host-key-storage)) |
| `…/control.sock` | The local control socket |
| `…/daemon.lock` | Held (`flock`) by the running daemon, so that only one daemon starts |
| `…/attachments/` | Uploaded and agent images ([02-agent-adapters](02-agent-adapters.md#attachments)) |
| `~/.config/denrei/config.toml` | The configuration (`0600`, in a `0700` directory) ([09-setup-and-operations](09-setup-and-operations.md#configuration)); `DENREI_CONFIG` names another file. The daemon writes it on first start, every item commented out at its default |
| `~/Library/Logs/denrei/` | Logs (`0700`) ([09-setup-and-operations](09-setup-and-operations.md#logs)) |
| `~/Library/Preferences/<bundle ID>.plist` | The Mac app's preferences, such as whether it checks for updates automatically and when it last did |
| `~/Library/Caches/<bundle ID>/`, `~/Library/HTTPStorages/<bundle ID>/` | The Mac app's update downloads while it installs one, and the URL cache of its update checks |

`DENREI_HOME` puts all of these under one directory (used by tests). `DENREI_CONTROL_SOCK` moves only the control socket.

**Modes.**

- **Umask.** The daemon, `denrei init` and `denrei dev-client` run with the umask `077`, so what they create is the user's alone. The agent commands the daemon runs for launches get the user's own umask back, so what they make in a project has its usual modes.
- **Repair at start.** At every start the daemon sets the data directory to `0700`. It then takes group and other access away from these, as earlier setups may have made them:
  - the data directory;
  - the config file and its directory (when that is denrei's own, not one `DENREI_CONFIG` points into);
  - the log directory;
  - the database files;
  - any host key files.
- **What it changes.** It changes each one through a descriptor opened without following links, and only a directory, or a regular file with a single name, that belongs to the user. Anything else is left alone, as is the config file when its directory is a link. A change it can't make is logged.
- **Checking.** `denrei doctor` reports the modes ([09-setup-and-operations](09-setup-and-operations.md#denrei-doctor)).

### Local control socket

- **Path**: `~/Library/Application Support/denrei/control.sock`. The directory is `0700` and the socket is `0600`. `DENREI_CONTROL_SOCK` changes the path, but agent processes started by Codex's app-server and by `claude --bg` don't inherit the terminal's environment. Launches therefore require the default path ([02-agent-adapters](02-agent-adapters.md#launching-sessions-from-a-device)).
- **Peer check**: the daemon reads the peer's uid (`getpeereid(2)`) and drops connections from another uid. The hook client checks the daemon's uid the same way and refuses a socket served by another user. No token file is needed.
- **Signature check**: a daemon signed with a team identifier takes some requests only from code that meets its app's signature requirement (the Mac app it is bundled in), checked through the connection's audit token.
  - **Checked**: `pair`, every `app` request, `client` and the CLI commands other than those below.
  - **Open to any process of the user**: hooks and the CLI commands `ping`, `status`, `local`, `internet`, `off`, `devices.list`, `devices.revoke` and `devices.rename`.

  An unsigned build checks no signature ([06-security](06-security.md#control-socket)).
- **Framing**: newline-delimited JSON, one request per connection. The first line says what the connection is:

  | First line | From | What follows |
  | --- | --- | --- |
  | `{"type":"hook","agent":"claude\|codex","event":"...","input":{...},"plugin":"0.1.0"}` | The hook client | Zero or more `deliver` messages, each answered by an `ack` (below), then one `result`. `plugin`, the version of the plugin whose launcher ran the hook, is there only when the launcher gave one ([02-agent-adapters](02-agent-adapters.md#plugin-versions)) |
  | `{"type":"cli","cmd":"...","args":{...}}` | The CLI and the Mac app | One `result`. `cmd` is `ping` (the version, and in `peers` whether and how the daemon checks signatures), `status` (with `outdated` and `plugins` as the app's `status` has them), `off` (`args.session`: an id, or the id without its `claude:` or `codex:` prefix; all connected sessions without it), `local` (the local path's port), `internet` (the internet path's state), `devices.list` (`args.all` includes revoked devices), `devices.revoke` (`args.device`) or `devices.rename` (`args.device`, `args.name`) |
  | `{"type":"app","cmd":"...","args":{...}}` | The Mac app | One `result` ([below](#requests-from-the-mac-app)) |
  | `{"type":"pair"}` | The Mac app, and `denrei pair` in a build without the signature check | `pair_ticket` (the link to show as a QR code), `pair_candidate` (the device's name, model and the six words to compare), answered by `{"type":"pair_confirm","ok":true\|false}`, then `pair_done` (`ok`, `message`, and the message's `detail` from [05-protocol](05-protocol.md#text-codes)): when both have confirmed and the device is added, or when the attempt ends otherwise (a cancel on either side, the device leaving, or 5 minutes after the device's request). An `ok: false` after an `ok: true` still cancels while the device hasn't confirmed; closing the connection cancels ([06-security](06-security.md#pairing)) |
  | `{"type":"client","device":"..."}` | `denrei dev-client`, in builds with the `dev-client` feature only (others refuse it as a bad request) | Application messages ([05-protocol](05-protocol.md)) as JSON lines in both directions, without the encryption layers. `device` is the name shown in events (default `dev-client`) |

- **Result**: `{"type":"result","output":{...}?,"message":"..."?}`. The hook client prints `output` as the hook's JSON result, and prints nothing when there is no `output`. The CLI prints `message`. A request that fails has `output` `{"error":"..."}`.
- **Delivery to a waiting `Stop` hook** is two-phase:
  1. The daemon sends `{"type":"deliver","promptId":"<command_id>","text":"..."}`.
  2. The hook client answers `{"type":"ack","promptId":"..."}`.
  3. Only after the ack does the daemon remove the instruction from the queue and send the final `result` (`decision: "block"`).

  If no ack arrives within 10 seconds, or the connection drops before it (the user pressed Esc and the hook was killed), the instruction stays queued. If the `result` can't be written after the ack, delivery is *unknown*, and the user is told it may not have arrived ([03-session-lifecycle](03-session-lifecycle.md#unknown-deliveries)).
- **Size limits**:
  - The hook client reads at most 64 MiB of hook input.
  - For `PostToolUse` it keeps only the output excerpt it needs of `tool_response` ([02-agent-adapters](02-agent-adapters.md#mirroring)). It masks the output before it cuts it down, so a cut never splits a secret. If the masking patterns can't be loaded it drops the output and keeps only the result's flags.
  - It replaces any string over 64 KiB with `null`, never truncating it, so it never cuts through a secret the daemon's masker must recognize.
  - If the input is still near 1 MiB, it drops `tool_response`, `tool_input` and then `last_assistant_message` until it fits.
  - It reports what it omitted as JSON pointers in `input.denrei_omitted`. Approvals whose input was omitted are not shown on devices.
  - It doesn't check the final size: input made of many smaller fields can still be larger, up to the daemon's limit.
  - The first image block of a `PostToolUse` result (base64, at most 6 MiB) goes whole as `input.denrei_image` ([02-agent-adapters](02-agent-adapters.md#mirroring)).
  - The daemon reads at most 8 MiB per request, and closes a connection whose first line doesn't arrive within 5 seconds.
- **Timeouts in the hook client**: it waits at most 25 seconds for the answer to any hook but `Stop` and `PermissionRequest`, whose waits are bounded by the daemon's own deadlines ([03-session-lifecycle](03-session-lifecycle.md#settings)), and at most 5 seconds for each write.
- **Daemon unreachable**: when the daemon isn't running, the socket is missing or the daemon doesn't answer, the hook client exits 0 and prints nothing, so the agent behaves as if denrei weren't installed. Two inputs are blocked instead (`decision: "block"`, so nothing reaches the model):
  - denrei's own commands (`/denrei:on` and friends), whose block reason says the daemon isn't running or didn't answer;
  - marked prompts of launches ([02-agent-adapters](02-agent-adapters.md#launch-ids-and-markers)), which never run unconfirmed. A `UserPromptSubmit` input too large to read whole (64 MiB) is blocked for the same reason.
- **One daemon**: the daemon takes `daemon.lock` first and refuses to start when another daemon holds it or answers on the socket. It removes a stale socket, never another kind of file, and on exit it removes only a socket it created.

Because the hook client is a native binary, it starts in a few milliseconds, so hooks of sessions that are not connected cost little.

### Requests from the Mac app

The Mac app sends `{"type": "app", "cmd": ..., "args": {...}}`, one request per connection like the CLI:

| `cmd` | `args` | What the daemon does |
| --- | --- | --- |
| `push_token` | `token` (lowercase hex, or absent when registration failed), `env` (`sandbox` or `production`), `topic` (the app's bundle ID), `gateway` (the build's gateway URL; empty for a build without one), `not_after` (required, see below) | Keeps the token, and binds it if it has no valid binding for it ([04-transport](04-transport.md#bindings)). Sent at every start of the daemon, before any push, and whenever the token changes. `gateway` must be `https` to a public host name (no IP address, `localhost` or local name). `push.gateway` in the configuration overrides it, and is the only way to use another gateway, such as a local one for development |
| `push` | `payload` (the push's `userInfo` as a JSON object, at most 16 KiB) | Handles a received push: a bind challenge, or a sealed message from a device (a command, an address update, or an offer for the internet path). The answer comes at once; the work it starts runs in a task. At most 8 pushes are handled at once; beyond that the answer is `{"error": "busy"}` and the push is not queued |
| `status` | — | Returns what the menu shows: whether the local path is up, the number of paired devices, the devices refused for their protocol revisions, the plugin versions the agents' hooks reported, whether a pairing is open, the push state (`none`, `binding`, `bound` with the binding's expiry, or `failed` with a reason), and the internet path's state (below) |

`push_token` and `push` answer `{"ok": true}`, or `{"error": "..."}` for arguments they can't use or when the push service isn't running.

**Ordering of `push_token`.** `not_after` keeps a `push_token` that arrives late (it timed out on the app's side, and the app sent a newer one) from replacing a newer token. The app and the daemon run on the same Mac and share its wall clock.

- The app sets `not_after` to the current time plus 5 seconds, in Unix milliseconds, and waits for the answer a second longer than that.
- The daemon refuses a request it reads after `not_after` with `{"ok": false, "code": "expired"}`. It checks again right before it stores the token, and refuses then too. It refuses a `not_after` more than 60 seconds ahead as invalid.
- So once the app has given up on a request, that request can't be stored any more. As the app sends a token only after the one before it was taken or timed out, tokens are stored in the order the app sent them.
- On `expired` the app sends again at once with a fresh `not_after` (it was only slow). After that it waits as after a timeout.
- The daemon also notes the order in which it reads `push_token` requests off their sockets. It refuses a request read before one it has already stored with `{"ok": false, "code": "superseded"}`, checked before `expired`, so a request still pending from an app that has quit can't replace the token of its relaunch. The app takes `superseded` as done, since a newer request won.
- Between two copies of the app (a misconfiguration) the last one wins.
- A jump of the Mac's clock backwards by more than the window while a request is in flight could still let a late request be stored; that is accepted.
- The app and the daemon it bundles ship together, so the daemon requires `not_after`.

**`status`** answers:

```json
{"version": "0.1.0", "local": {"port": 51234}, "devices": 2,
 "outdated": [{"device": "My iPhone", "too_old": "device"}],
 "plugins": [{"agent": "claude", "version": "0.1.0", "seen_at": 1802860000, "outdated": false, "min": "0.1.0"}],
 "pairing": false,
 "push": {"state": "bound", "expires": 1802860000},
 "internet": {"enabled": true, "attempts": 1, "pairing": false,
              "last": {"at": 1802860000, "mode": "device", "result": "connected"}}}
```

- `local` is `null` when the local path isn't running. `devices` counts paired devices that aren't revoked.
- `outdated` lists the paired devices last refused for their protocol revisions: a channel whose `hello` doesn't fit, or a sealed command written in a revision the daemon doesn't speak ([05-protocol](05-protocol.md#versions-and-compatibility)), by their current name: `too_old` is `device` (update denrei on the device) or `mac` (update denrei for Mac). A fitting `hello` from the device takes it off. The list is kept in the database, so it outlasts a restart of the daemon; revoking a device, or pairing it anew, takes it off too.
- `plugins` has, for each agent whose hooks ran since the daemon started, the plugin version its latest hook reported (`null` when it reported none, which counts as 0.1.0), when that was (Unix seconds), and whether that is older than `min`, the oldest plugin the daemon serves in full ([02-agent-adapters](02-agent-adapters.md#plugin-versions)). The menu says "Update denrei's Claude Code plugin" or "Update denrei's Codex plugin" for each that is.
- `push` has `reason` in place of `expires` for `failed`.
- `internet.enabled` is false, with a `reason`, while the Mac app has no push binding (offers and answers travel as pushes) or the daemon has no host keys.
- `internet.attempts` counts the attempts open, and `internet.pairing` says whether devices may pair over the internet path.
- `internet.last` is the last attempt (`null` before the first). Its `result` is `connected` (its data channel opened), `failed` or `rejected`. The last two carry a `reason`: a `closed` reason of `denrei-rtc` ([04-transport](04-transport.md#denrei-rtc)), a rejection code, or a local one such as `no_push_address` or `push_too_large`.
- `denrei status` and `denrei doctor` show the same.

Pairing and devices use the same requests as `denrei pair` and `denrei devices` (`pair`, `devices.*`). The app passes every push on as received and never decides what it means.

## Data flows

### Connecting a PC session (rc on)

```
[Mac]  /denrei:on (Claude) or $denrei:on (Codex)
  → hook → LocalControl → AttachedSessions: create or reuse the session, start a new rc epoch
  → EventLog: session.connected (with the last prompt and reply, for context)
  → Channels: stream to connected devices. PushSender: "<session> connected" alert (off by default)
[Agent] answers one line and ends the turn. Its Stop hook now waits for the device.
```

### An instruction from a device

```
[Device] command prompt.send {s, text, attachments, epoch?, after_seq?}
  → channel → Channels → AttachedSessions: accept (rc on, synced, fresh, this epoch) and queue FIFO
  → if a Stop hook is waiting: deliver → ack → result(block, reason = [denrei] + instruction)
  → the agent continues; its hooks become events in the log → devices
```

### An approval

```
[Agent] PermissionRequest hook → LocalControl → AttachedSessions: approval #n pending
  → EventLog: approval.requested (full tool input, diff)
  → PushSender: approval alert (sealed; actions Allow / Deny)
[Device] command approval.decide {s, n, decision, digest?}   (from the app, or as a sealed push from a notification action, which must carry digest)
  → AttachedSessions: only if #n is the latest and still open on devices
  → hook result: allow / deny (with updatedPermissions for "allow for this session")
```

### Launching from a device

```
[Device] launch.candidates → the daemon returns recent working directories
[Device] launch.models → the agent's models: Codex's catalog (codex debug models, cached for an hour), or the daemon's list for Claude Code (the config's, if set)
[Device] launch.start {agent, path, worktree, prompt?, attachments, model?, effort?, mode?}
  → Launches: claude --bg "<launch check with marker>" / codex exec ...
  → EventLog: launch.updated {state: starting}
[Agent] first UserPromptSubmit carries the marker → bind: the session is created rc on
  → EventLog: launch.updated {state: bound, session}, session.connected {by: device}
  → Claude: once --bg's short id confirms the session (rc still on from the bind's epoch), the prompt is queued and the bind turn's Stop hook receives it
  → Codex: exec exits; a wake (codex queue … --resume) starts a turn whose Stop hook receives it
```

## Persistence (daemon SQLite)

The database is `denrei.db` in the data directory. Its schema is the migrations in `daemon/crates/denrei-daemon/migrations/`, applied in order; `PRAGMA user_version` holds the number applied, and a daemon refuses a database made by a newer one. The tables follow [03-session-lifecycle](03-session-lifecycle.md). The schema as of migration 19, in summary (some indexes and column defaults are left out):

```sql
-- Sessions and their state machines (03-session-lifecycle)

CREATE TABLE sessions (
  id                  TEXT PRIMARY KEY,    -- 'claude:<session_id>' / 'codex:<thread id>'
  agent               TEXT NOT NULL,       -- claude | codex
  agent_session_id    TEXT NOT NULL,       -- the agent's own id
  cwd                 TEXT NOT NULL,
  label               TEXT,                -- user-chosen short name (also used on the lock screen)
  surface             TEXT NOT NULL,       -- terminal | desktop | launched
  status              TEXT NOT NULL,       -- active | closed
  rc                  INTEGER NOT NULL,    -- 1 = on
  rc_epoch            INTEGER NOT NULL,    -- +1 on each rc on
  rc_epoch_at         INTEGER NOT NULL,    -- when the current epoch began
  synced              INTEGER NOT NULL,    -- 0 after a daemon restart, until the first hook
  turn_state          TEXT NOT NULL,       -- idle | running | awaiting_approval | stopping
  turn_gen            INTEGER NOT NULL,    -- +1 for each new turn or resync
  turn_origin         TEXT,                -- pc | device
  turn_prompt_id      TEXT,                -- Claude prompt_id / Codex turn_id of the input that started the turn
  delivery_command_id TEXT,                -- instruction acknowledged by the hook, no later hook seen yet
  stop_requested      INTEGER NOT NULL DEFAULT 0,
  approval_seq        INTEGER NOT NULL DEFAULT 0,  -- the latest approval number n
  created_by          TEXT NOT NULL,       -- pc | device
  created_at          INTEGER NOT NULL,
  last_active_at      INTEGER NOT NULL,
  closed_at           INTEGER,
  last_seq            INTEGER NOT NULL DEFAULT 0,  -- the session's latest event
  transcript_path     TEXT,                -- read for assistant text between tool calls
  transcript_offset   INTEGER NOT NULL DEFAULT 0,
  check_turn          INTEGER NOT NULL DEFAULT 0   -- the current turn is a launch's check turn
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
  device_open    INTEGER NOT NULL,         -- can devices still answer it? Once 0, never 1 again
  decided_by     TEXT,                     -- device id | pc
  decision       TEXT,                     -- allow | allow_session | deny
  reason         TEXT,
  expires_at     INTEGER NOT NULL,
  PRIMARY KEY (session_id, seq)
);

-- Device decisions recorded but not yet taken by the hook waiting for them: after a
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

-- Results of commands that came as sealed pushes, until the device's next channel has them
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
  secret         TEXT NOT NULL,            -- 32 characters, in the marker [denrei <secret>]; never sent or logged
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
  short_id       TEXT,                     -- claude --bg short id
  session_id     TEXT,                     -- once bound
  exec_pid       INTEGER,                  -- Codex: the exec process while it runs
  exec_start     TEXT,                     -- ... its start time
  exec_path      TEXT,                     -- ... and its executable
  stop_pending   INTEGER NOT NULL,         -- what was started is still to be stopped
  model          TEXT,                     -- the settings chosen by the device; NULL: the agent's default
  effort         TEXT,
  mode           TEXT,                     -- Claude Code's permission mode
  restarting     INTEGER NOT NULL,         -- Claude Code: restarting with new settings
  settings_pending INTEGER NOT NULL,       -- Codex: the next wake switches the thread to the settings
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

-- Devices and the host (06-security)

CREATE TABLE devices (
  id            TEXT PRIMARY KEY,          -- base32, derived from the signing key
  name          TEXT NOT NULL,             -- shown in denrei devices and in the app
  model         TEXT NOT NULL,
  sign_key      BLOB NOT NULL,             -- P-256 public key, 65-byte uncompressed SEC1
  box_key       BLOB NOT NULL,             -- P-256 public key for sealed messages and pushes, same form
  added_at      INTEGER NOT NULL,
  revoked_at    INTEGER,
  last_seen_at  INTEGER
);

-- Small host-wide values, such as the discovery key and its epoch, the local port, the
-- Mac app's push token and binding, and the floor that a session made again after a purge
-- starts its epoch, turn generation and approval numbers above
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

-- Pushes (04-transport#push-addresses, 08-notifications)

-- The Mac app's push address for each paired device, and the newest generation the
-- device has acknowledged
CREATE TABLE host_addresses (
  device_id       TEXT PRIMARY KEY,
  address         TEXT NOT NULL,           -- the signed address as sent, JSON {"body", "sig"}
  gen             INTEGER NOT NULL,
  issued_at       INTEGER NOT NULL,        -- Unix seconds
  expires         INTEGER NOT NULL,        -- Unix seconds
  binding_sig     TEXT NOT NULL,           -- the binding it was issued with
  discovery_key   TEXT NOT NULL,           -- the discovery key current when it was issued
  acked_gen       INTEGER NOT NULL DEFAULT 0,
  discovery_epoch INTEGER NOT NULL DEFAULT 0  -- that key's epoch (05-protocol#hello)
);

-- Each device's push addresses for this host, one per slot
CREATE TABLE device_addresses (
  device_id   TEXT NOT NULL,
  slot        TEXT NOT NULL,               -- ios | ios-start
  gen         INTEGER NOT NULL,
  address     TEXT NOT NULL,               -- the signed address as received, JSON {"body", "sig"}
  expires     INTEGER NOT NULL,            -- Unix seconds
  gone        INTEGER NOT NULL DEFAULT 0,  -- the gateway answered 410: wait for a newer one
  PRIMARY KEY (device_id, slot)
);

-- Revocations at the Mac still to be told to their device with a sealed `unpaired`
-- (06-security#unpairing), until it acknowledges or the address expires
CREATE TABLE unpair_notices (
  device_id  TEXT PRIMARY KEY,
  enrollment INTEGER NOT NULL,             -- the revoked enrollment's added_at
  box_key    BLOB NOT NULL,
  address    TEXT NOT NULL,                -- the device's ios address at the revocation, JSON
  expires    INTEGER NOT NULL,             -- that address's expiry, Unix seconds
  attempts   INTEGER NOT NULL DEFAULT 0,
  next_at    INTEGER NOT NULL DEFAULT 0,   -- when the next push is due
  last_at    INTEGER NOT NULL DEFAULT 0    -- when the last one was tried
);

-- Each device's notification preferences, as JSON with every field
-- (08-notifications#quiet-hours-and-preferences)
CREATE TABLE push_prefs (
  device_id  TEXT PRIMARY KEY,
  prefs      TEXT NOT NULL,
  updated_at INTEGER NOT NULL
);

-- The approval whose alert each device was last sent, per session, until its withdrawal
-- is sent (08-notifications#push-kinds). A closed session isn't purged while a recent
-- withdrawal is owed
CREATE TABLE alert_shown (
  device_id  TEXT NOT NULL,
  session_id TEXT NOT NULL,
  n          INTEGER NOT NULL,
  at         INTEGER NOT NULL DEFAULT 0,   -- when the alert was sent
  withdrawn  INTEGER NOT NULL DEFAULT 0,   -- the withdrawal said a device decided
  PRIMARY KEY (device_id, session_id)
);

-- Live Activities the daemon updates, at most one per device and session (08-notifications)
CREATE TABLE live_activities (
  device_id   TEXT NOT NULL,
  activity    TEXT NOT NULL,               -- the ActivityKit activity id
  session_id  TEXT NOT NULL,
  address     TEXT,                        -- push address of its update token; NULL once ended, after a 410, or once the device paired again or was revoked
  gen         INTEGER NOT NULL,            -- the highest address generation seen (slot liveactivity:<activity>)
  expires     INTEGER NOT NULL,            -- when the address or its binding ends (Unix s)
  replaced    INTEGER NOT NULL DEFAULT 0,  -- another activity of the device shows the session: ended
  ended       INTEGER NOT NULL DEFAULT 0,  -- ended: an end marker, so no token revives it
  ended_at    INTEGER,                     -- when it ended; a marker is forgotten 8 hours later
  sent_json   TEXT,                        -- the last content pushed, when, and the address it went to
  created_at  INTEGER NOT NULL,            -- when the daemon learned of it; forgotten 8 hours later
  PRIMARY KEY (device_id, activity)
);

-- Live Activities the daemon started by push-to-start, until their token arrives (an hour at most)
CREATE TABLE live_activity_starts (
  device_id   TEXT NOT NULL,
  ref_id      TEXT NOT NULL,               -- the id in the sealed reference
  session_id  TEXT NOT NULL,
  created_at  INTEGER NOT NULL,            -- Unix s; kept an hour, for the hourly limits too
  used        INTEGER NOT NULL DEFAULT 0,  -- no longer written; `activity` says the token arrived
  activity    TEXT,                        -- the activity that took the reference, once its token arrived
  PRIMARY KEY (device_id, ref_id)
);

-- Ids of the signaling messages taken, until they can't be taken again anyway, so a
-- replay is refused after a restart too (05-protocol#signaling-messages)
CREATE TABLE signal_ids (
  id    BLOB PRIMARY KEY,                  -- 16 bytes
  until INTEGER NOT NULL                   -- Unix s
);
```

Pushes are not stored: the daemon sends them from the events as they happen, and what has to survive a restart (alerts still to be withdrawn, results of sealed commands) has its own table above.

### Retention

The daemon runs its maintenance hourly:

| What | Kept |
| --- | --- |
| Events | Per session, the newest `events.retain_per_session` (default 5,000, at least 100) or those of the last 30 days, whichever keeps more |
| Sessions | Closed for `attach.closed_session_retention` (default 7 days): deleted with their events and attachments ([03-session-lifecycle](03-session-lifecycle.md#transitions)). A session owing a device an alert withdrawal is kept until it is sent, for a week at most |
| `commands_seen`, `sealed_results`, prompts no longer queued | 7 days |
| Launches | Ended (failed, cancelled or ended) for `attach.closed_session_retention`, with nothing left to stop and no session |
| Attachments | [02-agent-adapters](02-agent-adapters.md#attachments) |

## Repository layout

```
daemon/                  Rust workspace
  crates/denrei-proto/   wire types, framing, crypto (shared by daemon and tests; test vectors)
  crates/denrei-daemon/  daemon library: store, state machines, adapters, transport
  crates/denrei-rtc/     the internet path's WebRTC data channels, on str0m (also linked by the iOS app)
  crates/denrei/         the denrei binary (daemon, hook, CLI)
  vendor/                vendored str0m crates
plugins/
  claude/                Claude Code plugin (.claude-plugin/plugin.json, hooks/hooks.json, bin/denrei-hook, commands/)
  codex/                 Codex plugin (.codex-plugin/plugin.json, hooks/hooks.json, bin/denrei-hook, skills/)
gateway/                 push gateway: Cloudflare Worker (TypeScript, cf CLI; modes.ts names each mode's apps)
mac/                     denrei for Mac: Xcode project (XcodeGen), bundles the denrei binary
  DenreiMac/             the app
  DenreiControl/         Swift package: the control socket client
  homebrew/              the Homebrew cask's template
  scripts/               build, release and publish scripts
ios/                     Xcode project (generated from project.yml with XcodeGen)
  Denrei/                app
  DenreiNotificationService/, DenreiNotificationContent/, DenreiShare/, DenreiWidgets/
  DenreiKit/             Swift package shared by the app and extensions: protocol, crypto, transport
  Shared/                sources the app and the widget extension both compile
  DenreiTests/, DenreiScreens/   unit tests; screenshots and accessibility audits
protocol/                test vectors used by both Rust and Swift tests, and the fingerprint word list
scripts/                 end-to-end tests and build checks
site/                    the website (GitHub Pages), with the Mac app's appcast
docs/model/              Quint model of the session lifecycle, ProVerif models, Kani proofs
docs/spec/, docs/adr/
.claude-plugin/marketplace.json, .agents/plugins/marketplace.json
```
