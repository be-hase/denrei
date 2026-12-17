# 01. Architecture

Related ADRs: [0001](../adr/0001-attach-via-hooks.md), [0003](../adr/0003-rust-host.md), [0005](../adr/0005-p256-identities-and-e2e.md), [0009](../adr/0009-direct-connections-only.md), [0010](../adr/0010-mac-app-runs-the-daemon.md), [0011](../adr/0011-official-builds-and-push-gateway.md), [0012](../adr/0012-webrtc-with-str0m.md)

## Components

| Component | Where | Responsibility |
| --- | --- | --- |
| denrei for Mac | Host | A Swift menu bar app, signed and notarized. It bundles the `denrei` binary, runs `denrei daemon` as its child, opens at login, registers for pushes and hands its APNs token and every received push to the daemon. It shows status, pairing (QR code and fingerprint words) and devices, and can install the `denrei` command-line tool ([ADR-0010](../adr/0010-mac-app-runs-the-daemon.md)) |
| `denrei` binary | Host (inside the Mac app) | A single Rust binary. `denrei daemon` is the long-running daemon, `denrei hook` is the hook client, and the other subcommands are the CLI (`pair`, `devices`, `status`, `off`, `doctor`, `config check`) |
| Claude Code plugin | Host | Hooks (`UserPromptExpansion`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PermissionRequest`, `Stop`, `Notification`, `SessionEnd`) and the commands `/denrei:on`, `/denrei:off` and `/denrei:status`. Every hook runs `denrei hook <event>` |
| Codex plugin | Host | Hooks (`UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PermissionRequest`, `Stop`, `Interrupt`, `SessionEnd`) and the skills `$denrei:on`, `$denrei:off` and `$denrei:status`. Every hook runs `denrei hook --agent codex <event>` |
| Push gateway | Cloudflare (the project's account for official builds) | A stateless Worker that holds the APNs key. It checks signed push addresses and requests and forwards pushes to APNs: signaling for the internet path, notifications and Live Activity updates. It never carries channel content ([04-transport](04-transport.md#push-gateway)) |
| denrei app | iPhone / iPad | Pairing, host and session lists, the session chat, the composer (text, images, voice), approvals, launching sessions, settings |
| Notification Service Extension | iPhone / iPad | Decrypts push payloads and builds the visible notification |
| Notification Content Extension | iPhone / iPad | A rich expanded view of an approval request (command, diff) |
| Share Extension | iPhone / iPad | Sends text, URLs and images from other apps to a session |
| Widget extension | iPhone / iPad | Live Activities (lock screen, Dynamic Island) and their App Intents |

### Inside the daemon

| Part | Responsibility |
| --- | --- |
| Store | SQLite through `rusqlite` in WAL mode. One transaction per state transition, together with the events and pushes that transition causes |
| LocalControl | The Unix socket that hooks and CLI commands use (see below) |
| AttachedSessions | The session, turn, instruction and approval state machines ([03-session-lifecycle](03-session-lifecycle.md)). It answers hook requests and device commands |
| Launches | Starts sessions that devices ask for (`claude --bg`, `codex exec`) and binds them when their first hook arrives ([02-agent-adapters](02-agent-adapters.md#launching-sessions-from-a-device)) |
| Mirror | Turns hook input into events: user prompts, assistant text, tool calls with diffs and output excerpts, approvals and notices. It also reads the transcript for assistant text written between tool calls. Every outgoing text is masked ([06-security](06-security.md#masking)) |
| EventLog | Appends events per session with a sequence number, serves resume requests and prunes old events |
| Attachments | Receives chunked uploads from devices, verifies and stores them, and turns them into file references for the agent |
| Channels | One end-to-end encrypted channel per connected device ([06-security](06-security.md#channel-handshake)). It decrypts device commands and encrypts outgoing events |
| LocalLink | The TCP listener and its Bonjour registration with the discovery tags ([04-transport](04-transport.md#local-path)). Each accepted connection carries one channel |
| RtcLinks | WebRTC data channels for the internet path, through `denrei-rtc` ([04-transport](04-transport.md#denrei-rtc)). It answers sealed offers that the Mac app hands over, within the limits in [04-transport](04-transport.md#signaling) |
| PushAddresses | The Mac app's APNs token, the push addresses the daemon signs for it, and the devices' addresses |
| PushSender | Builds sealed push payloads and sends them to the gateway over HTTPS, with coalescing and rate limits ([08-notifications](08-notifications.md)) |
| Devices | Paired device records, their keys and preferences. Pairing sessions |

The daemon runs as a child of the Mac app; it also runs on its own (`denrei daemon`) for development, with the local path only. The daemon doesn't run any agent. The agents run in the terminal, in a desktop app, or as processes the daemon started for a launch. The daemon only answers their hooks ([ADR-0001](../adr/0001-attach-via-hooks.md)).

### Local control socket

- Path: `~/Library/Application Support/denrei/control.sock`. The directory is `0700` and the socket is `0600`. The path can be changed with `DENREI_CONTROL_SOCK`, but agent processes started by Codex's app-server and by `claude --bg` don't inherit the terminal's environment. Launches therefore require the default path ([02-agent-adapters](02-agent-adapters.md)).
- Peer check: the daemon reads the peer's uid with `getpeereid(2)` and drops connections that come from another uid. No token file is needed.
- One request per connection, as newline-delimited JSON.
  - Request: `{"type":"hook","agent":"claude|codex","event":"...","input":{...}}`, `{"type":"cli","cmd":"status|off|ping|...","args":{...}}`, `{"type":"app","cmd":"push_token|push|...","args":{...}}` (from the Mac app: its APNs token and environment, each received push, and the status its menu shows), or `{"type":"client","device":"..."}`. A `client` connection (used by `denrei dev-client`) then carries application messages ([05-protocol](05-protocol.md)) as JSON lines in both directions, without the encryption layers.
  - Response: zero or more interim messages, then `{"type":"result","output":{...}?,"message":"..."?}`. The hook client prints `output` as the hook's JSON result. With no `output` it prints nothing.
  - Delivery to a waiting `Stop` hook is two-phase. The daemon sends `{"type":"deliver","promptId":"...","text":"..."}`. The hook client answers `{"type":"ack","promptId":"..."}`. Only after the ack does the daemon remove the instruction from the queue and send the final `result` (`decision: "block"`). If the connection drops before the ack (the user pressed Esc and the hook was killed), the instruction stays queued. If it drops after the ack, delivery is *unknown*, and the user is told it may not have arrived ([02-agent-adapters](02-agent-adapters.md#claude-code)).
- Size limits: the hook client drops `tool_response` except for the output excerpt it needs, and omits any field over 64 KiB, so it never truncates in the middle of a secret the masker must recognize. It reports what it omitted as JSON pointers in `input.denrei_omitted`, and approvals whose input was omitted are marked not displayable. The input it sends stays under 1 MiB, but for the first image block of a `PostToolUse` result (base64, at most 6 MiB), which goes whole as `input.denrei_image` ([02-agent-adapters](02-agent-adapters.md#mirroring)). The daemon reads at most 8 MiB per request and closes connections that send nothing for 5 s.
- When the daemon isn't running or the socket is missing, the hook client exits 0 and prints nothing, so the agent behaves as if denrei weren't installed. The exceptions are denrei's own commands (`/denrei:on` and friends), which report that the daemon is unreachable without sending anything to the model, and launch confirmations ([02-agent-adapters](02-agent-adapters.md#launching-sessions-from-a-device)).
- The daemon refuses to start when another daemon owns the socket. On exit it removes only a socket it created.

### Requests from the Mac app

The Mac app sends `{"type": "app", "cmd": ..., "args": {...}}`, one request per connection like the CLI:

| `cmd` | `args` | What the daemon does |
| --- | --- | --- |
| `push_token` | `token` (lowercase hex, or absent when registration failed), `env` (`sandbox` or `production`), `topic` (the app's bundle ID), `gateway` (the build's gateway URL), `not_after` (required, see below) | Keeps the token, and binds it if it has no valid binding for it ([04-transport](04-transport.md#bindings)). Sent at every start and whenever the token changes. `gateway` must be `https` to a public host name (no IP address, `localhost` or local name). `push.gateway` in the configuration overrides it, and is the only way to use another gateway, such as a local one for development |
| `push` | `payload` (the push's `userInfo` as JSON, at most 16 KiB) | Handles a received push: a bind challenge, or a sealed message from a device (a command, an address update, or an offer for the internet path). The answer comes quickly; the work it starts doesn't hold the request. At most 8 are handled at once; beyond that the answer is `{"error": "busy"}` |
| `status` | — | Returns what the menu shows: whether the local path is up, the number of paired devices, whether a pairing is open, the push state (`none`, `binding`, `bound` with the binding's expiry, or `failed` with a reason), and the internet path's state (below) |

`push_token` and `push` answer `{"ok": true}`, or `{"error": "..."}` for arguments they can't use.

`not_after` keeps a `push_token` that arrives late (it timed out on the app's side, and the app sent a newer one) from replacing a newer token. The app and the daemon run on the same Mac and share its wall clock. The app sets `not_after` to the current time plus 5 seconds, in Unix milliseconds, and waits for the answer a second longer than that. The daemon refuses a request it reads after `not_after` with `{"ok": false, "code": "expired"}`, checks again right before it stores the token and refuses then too, and refuses a `not_after` more than 60 seconds ahead as invalid. So once the app has given up on a request, that request can't be stored any more, and as the app sends a token only after the one before it was taken or timed out, tokens are stored in the order the app sent them. On `expired` the app sends again at once with a fresh `not_after` (it was only slow), and after that waits as after a timeout. The daemon also notes the order in which it reads `push_token` requests off their sockets, and refuses one read before a request it has already stored with `{"ok": false, "code": "superseded"}`, so a request still pending from an app that has quit can't replace the token of its relaunch; the app takes `superseded` as done, as a newer request won. Between two copies of the app (a misconfiguration) the last one wins. A jump of the Mac's clock backwards by more than the window while a request is in flight could still let a late request be stored; that is accepted. The app and the daemon it bundles ship together, so the daemon requires `not_after`. `status` answers `{"version": "0.1.0", "local": {"port": 51234} | null, "devices": 2, "pairing": false, "push": {"state": "bound", "expires": 1802860000}, "internet": {...}}`, with `reason` in place of `expires` for `failed`. `internet` is `{"enabled": true, "attempts": 1, "pairing": false, "last": {"at": 1802860000, "mode": "device", "result": "connected"}}`: `enabled` is false, with a `reason`, while the Mac app has no push binding (offers and answers travel as pushes) or the daemon has no host keys; `attempts` counts the attempts open; `pairing` says whether devices may pair over the internet path; `last` is the last attempt (`null` before the first), whose `result` is `connected` (its data channel opened), `failed` or `rejected`, with a `reason` for the last two: a `closed` reason of `denrei-rtc` ([04-transport](04-transport.md#denrei-rtc)), a rejection code, or a local one such as `no_push_address` or `push_too_large`. `denrei status` and `denrei doctor` show the same.

Pairing and devices use the same requests as `denrei pair` and `denrei devices`. The app passes every push as received and never decides what it means.

Because the hook client is a native binary, it starts in a few milliseconds. Hooks in sessions that aren't connected stay effectively free.

## Data flows

### Connecting a PC session (rc on)

```
[Mac]  /denrei:on (Claude) or $denrei:on (Codex)
  → hook → LocalControl → AttachedSessions: create or reuse the session, start a new rc epoch
  → EventLog: session.connected (with the last prompt and reply, for context)
  → Channels: stream to connected devices. PushSender: "Connected: <label>" (if enabled)
[Agent] answers one line and ends the turn. Its Stop hook now waits for the device.
```

### An instruction from a device

```
[Device] command prompt.send {session, text, attachments}
  → channel → Channels → AttachedSessions: accept (rc on, in sync, fresh) and queue FIFO
  → if a Stop hook is waiting: deliver → ack → result(block, reason = instruction)
  → the agent continues; its hooks become events in the log → devices
```

### An approval

```
[Agent] PermissionRequest hook → LocalControl → AttachedSessions: approval #n pending
  → EventLog: approval.requested (full tool input, diff)
  → PushSender: approval push (sealed; actions Allow / Deny)
[Device] command approval.decide {session, seq: n, decision}   (from the app or from a notification action)
  → AttachedSessions: only if #n is the latest and still open on devices
  → hook result: allow / deny (with updatedPermissions for "allow for this session")
```

### Launching from a device

```
[Device] launch.candidates → the daemon returns recent working directories
[Device] launch.start {agent, path, worktree?, prompt}
  → Launches: claude --bg "<launch confirmation with marker>" / codex exec ...
  → EventLog: launch.updated {state: starting}
[Agent] first UserPromptSubmit carries the marker → bind: the session is created rc on
  → EventLog: launch.updated {state: bound, session}, session.connected {by: device}
  → Claude: the bind turn's Stop hook receives the real prompt as the first instruction
  → Codex: exec exits; a wake (codex queue … --resume) starts a turn whose Stop hook receives it
```

## Persistence (daemon SQLite)

The state machine tables follow [03-session-lifecycle](03-session-lifecycle.md). The tables below are the starting point. Column-level details are settled during implementation and kept in `daemon/crates/denrei-daemon/migrations/`.

```sql
CREATE TABLE devices (
  id             TEXT PRIMARY KEY,      -- derived from the signing key (see 06)
  name           TEXT NOT NULL,         -- shown in denrei devices and in the app
  sign_pub       BLOB NOT NULL,         -- P-256 public key (SEC1)
  box_pub        BLOB NOT NULL,         -- P-256 public key for sealed messages and pushes
  push_json      TEXT,                  -- the device's push addresses (app, Live Activity push-to-start)
  prefs_json     TEXT NOT NULL,         -- notification preferences, Live Activity detail level
  paired_at      INTEGER NOT NULL,
  last_seen_at   INTEGER,
  revoked_at     INTEGER
);

CREATE TABLE sessions (
  id               TEXT PRIMARY KEY,    -- 'claude:<session_id>' / 'codex:<thread id>'
  agent            TEXT NOT NULL,       -- claude | codex
  cwd              TEXT NOT NULL,
  label            TEXT,                -- user-chosen short name (also used on the lock screen)
  surface          TEXT NOT NULL,       -- terminal | desktop | launched
  status           TEXT NOT NULL,       -- active | closed
  rc               INTEGER NOT NULL,    -- 1 = on
  rc_epoch         INTEGER NOT NULL,    -- +1 on each rc on
  synced           INTEGER NOT NULL,    -- 0 after a daemon restart or rc on until the first hook
  turn_state       TEXT NOT NULL,       -- idle | running | awaiting_approval | stopping
  turn_gen         INTEGER NOT NULL,    -- +1 for each new turn or resync
  turn_origin      TEXT,                -- pc | device
  turn_prompt_id   TEXT,                -- Claude prompt_id / Codex turn_id of the input that started the turn
  turn_delivery    TEXT,                -- NULL | delivered | unknown (instruction acked but no hook seen yet)
  stop_requested   INTEGER NOT NULL DEFAULT 0,
  approval_seq     INTEGER NOT NULL DEFAULT 0,
  created_by       TEXT NOT NULL,       -- pc | device
  created_at       INTEGER NOT NULL,
  last_active_at   INTEGER NOT NULL,
  closed_at        INTEGER
);

-- Instructions from devices, before delivery (FIFO by arrival order on the channel)
CREATE TABLE prompts (
  id            INTEGER PRIMARY KEY,
  session_id    TEXT NOT NULL REFERENCES sessions(id),
  command_id    TEXT NOT NULL UNIQUE,   -- device-generated, for idempotency
  device_id     TEXT NOT NULL,
  text          TEXT NOT NULL,
  attachments   TEXT NOT NULL,          -- JSON list of attachment ids
  sent_at       INTEGER NOT NULL,       -- device clock, corrected by the channel's clock offset
  state         TEXT NOT NULL           -- queued | delivered | discarded | rejected
);

CREATE TABLE approvals (
  session_id     TEXT NOT NULL REFERENCES sessions(id),
  seq            INTEGER NOT NULL,
  turn_gen       INTEGER NOT NULL,
  tool_use_id    TEXT,
  tool_name      TEXT NOT NULL,
  input_json     TEXT NOT NULL,
  suggestions    TEXT,                  -- Claude permission_suggestions
  status         TEXT NOT NULL,         -- pending | allowed | denied | expired
  device_open    INTEGER NOT NULL,      -- can devices still answer it? Once 0, never 1 again
  decided_by     TEXT,                  -- device id | pc
  decision       TEXT,                  -- allow | allow_session | deny
  reason         TEXT,
  expires_at     INTEGER NOT NULL,
  PRIMARY KEY (session_id, seq)
);

-- Per-session event log that devices resume from
CREATE TABLE events (
  session_id    TEXT NOT NULL,           -- '' for host-wide events
  seq           INTEGER NOT NULL,
  kind          TEXT NOT NULL,
  body_json     TEXT NOT NULL,           -- already masked
  created_at    INTEGER NOT NULL,
  PRIMARY KEY (session_id, seq)
);

CREATE TABLE attachments (
  id            TEXT PRIMARY KEY,
  kind          TEXT NOT NULL,           -- upload | agent
  device_id     TEXT,                    -- the uploading device (uploads)
  session_id    TEXT,                    -- once used by a session, or the agent's session
  launch_id     TEXT,                    -- used by a launch.start
  file          TEXT NOT NULL,           -- name in the attachments directory
  mime          TEXT NOT NULL,
  bytes         INTEGER NOT NULL,
  sha256        TEXT NOT NULL,           -- hex
  received      INTEGER NOT NULL,        -- bytes written so far
  state         TEXT NOT NULL,           -- uploading | ready
  width         INTEGER,
  height        INTEGER,
  thumb         TEXT,                    -- base64 JPEG preview
  source_sha256 TEXT,                    -- agent images: the content they were made from
  created_at    INTEGER NOT NULL,
  touched_at    INTEGER NOT NULL         -- last upload step or use
);

CREATE TABLE launches (
  id             TEXT PRIMARY KEY,       -- 8 characters, used in the marker [denrei <id>]
  device_id      TEXT NOT NULL,
  device_name    TEXT NOT NULL,
  command_id     TEXT NOT NULL UNIQUE,   -- of launch.start; a retry gets the same launch
  agent          TEXT NOT NULL,
  path           TEXT NOT NULL,          -- the candidate named
  cwd            TEXT NOT NULL,          -- where the agent was started (resolved)
  worktree       INTEGER NOT NULL,
  prompt         TEXT NOT NULL,          -- the device's instruction, until it is queued
  sent_at        INTEGER NOT NULL,
  state          TEXT NOT NULL,          -- starting | bound | failed | cancelled | ended
  reason         TEXT,
  short_id       TEXT,                   -- claude --bg short id
  session_id     TEXT,                   -- once bound
  exec_pid       INTEGER,                -- Codex: the exec process while it runs
  stop_pending   INTEGER NOT NULL,       -- what was started is still to be stopped
  created_at     INTEGER NOT NULL,
  updated_at     INTEGER NOT NULL
);

-- Commands already processed, so retries after a reconnect are not applied twice
CREATE TABLE commands_seen (
  command_id    TEXT PRIMARY KEY,
  device_id     TEXT NOT NULL,
  result_json   TEXT NOT NULL,
  seen_at       INTEGER NOT NULL
);

-- Live Activities the daemon updates, at most one per device and session (08-notifications)
CREATE TABLE live_activities (
  device_id     TEXT NOT NULL,
  activity      TEXT NOT NULL,           -- the ActivityKit activity id
  session_id    TEXT NOT NULL,
  address       TEXT,                    -- push address of its update token; NULL once ended, after a 410, or once the device paired again or was revoked
  gen           INTEGER NOT NULL,        -- the highest address generation seen (slot liveactivity:<activity>)
  expires       INTEGER NOT NULL,        -- when the address or its binding ends
  replaced      INTEGER NOT NULL DEFAULT 0, -- another activity of the device shows the session: ended
  ended         INTEGER NOT NULL DEFAULT 0, -- ended: an end marker, so no token revives it
  ended_at      INTEGER,                 -- when it ended; a marker is forgotten 8 hours later
  sent_json     TEXT,                    -- the last content pushed, when, and the address it went to
  created_at    INTEGER NOT NULL,        -- when the daemon learned of it; forgotten 8 hours later
  PRIMARY KEY (device_id, activity)
);

-- Live Activities the daemon started by push-to-start, until their token arrives (an hour at most)
CREATE TABLE live_activity_starts (
  device_id     TEXT NOT NULL,
  ref_id        TEXT NOT NULL,           -- the id in the sealed reference
  session_id    TEXT NOT NULL,
  created_at    INTEGER NOT NULL,        -- kept an hour, for the hourly limits too
  activity      TEXT,                    -- the activity that took the reference, once its token arrived
  PRIMARY KEY (device_id, ref_id)
);

CREATE TABLE push_outbox (
  id            INTEGER PRIMARY KEY,
  device_id     TEXT NOT NULL,
  kind          TEXT NOT NULL,           -- alert | background | liveactivity
  collapse_id   TEXT,
  payload       BLOB NOT NULL,           -- sealed for the device
  state         TEXT NOT NULL,           -- pending | sent | failed | superseded
  attempts      INTEGER NOT NULL DEFAULT 0,
  next_attempt_at INTEGER NOT NULL,
  created_at    INTEGER NOT NULL
);
```

- Event retention: per session, the newest 5,000 events or 30 days, whichever keeps more. Events of closed sessions are removed together with the session ([03-session-lifecycle](03-session-lifecycle.md)).
- Retention for `commands_seen`: 7 days.

## Repository layout

```
daemon/                  Rust workspace
  crates/denrei-proto/   wire types, framing, crypto (shared by daemon and tests; test vectors)
  crates/denrei-daemon/  daemon library: store, state machines, adapters, transport
  crates/denrei/         the denrei binary (daemon, hook, CLI)
plugins/
  claude/                Claude Code plugin (.claude-plugin/plugin.json, hooks/hooks.json, commands/)
  codex/                 Codex plugin (hooks/hooks.json, skills/)
gateway/                 push gateway: Cloudflare Worker (TypeScript, cf CLI)
mac/                     denrei for Mac: Xcode project (XcodeGen), bundles the denrei binary
ios/                     Xcode project (generated from project.yml with XcodeGen)
  Denrei/                app
  DenreiNotificationService/, DenreiNotificationContent/, DenreiShare/, DenreiWidgets/
  DenreiKit/             Swift package shared by the app and extensions: protocol, crypto, transport
protocol/                schemas and test vectors used by both Rust and Swift tests
docs/model/              Quint model of the session lifecycle
docs/spec/, docs/adr/
.claude-plugin/marketplace.json, .agents/plugins/marketplace.json
```
