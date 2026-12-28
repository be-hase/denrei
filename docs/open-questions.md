# Open questions

When a question is resolved, put the conclusion into the spec (and an ADR when it is a decision), and set its status to Resolved with the date and the versions that were checked. Where things stand is as of 2026-12-26: milestones M1 to M11 and M13 are built, and M12 is in progress ([09-roadmap](spec/09-roadmap.md)).

| # | Question | Status |
| --- | --- | --- |
| [Q1](#q1-mirroring-sessions-that-arent-rc-on) | Mirror sessions that aren't rc on? | Resolved 2026-12-14: no |
| [Q2](#q2-turning-on-rc-from-a-device) | Turn on rc for a PC session from a device? | Resolved 2026-12-14: not supported |
| [Q3](#q3-codex-delivery-path) | Codex delivery path | Resolved 2026-12-15: `Stop` hook feedback |
| [Q4](#q4-reading-attachments-without-a-prompt) | Reading attachments without a permission prompt | Open |
| [Q5](#q5-reading-transcripts-for-intermediate-text) | Reading transcripts for intermediate text | Open |
| [Q6](#q6-stop-waits-of-several-days-across-sleep) | `Stop` waits of several days across sleep | Open |
| [Q7](#q7-webrtc-libraries) | WebRTC libraries | Resolved 2026-12-15: str0m on both sides |
| [Q8](#q8-linux-hosts) | Linux hosts | Open |
| [Q9](#q9-markdown-rendering-on-ios) | Markdown rendering on iOS | Resolved 2026-12-14: in-house |
| [Q10](#q10-speech-recognition-of-code-terms) | Speech recognition of code terms | Open |
| [Q11](#q11-review-of-the-channel-protocol) | Review of the channel protocol | Resolved 2026-12-16: self review, `denrei-hs/1` kept for 1.0 |
| [Q12](#q12-live-activity-update-budget) | Live Activity update budget | Resolved 2026-12-21: no Live Activities |
| [Q13](#q13-the-box-key-in-the-secure-enclave) | The device box key in the Secure Enclave | Open |
| [Q14](#q14-push-delivery-for-signaling) | Push delivery for signaling | Resolved 2026-12-21: signaling through the relay |
| [Q15](#q15-how-often-the-internet-path-connects) | How often the internet path connects | Open |
| [Q16](#q16-bonjour-on-personal-hotspot-and-home-wi-fi) | Bonjour on Personal Hotspot and home Wi-Fi | Open |
| [Q17](#q17-codex-subagent-hooks-in-the-plugin) | Codex subagent hooks in the plugin | Closed 2026-12-23: no plugins |
| [Q18](#q18-staying-connected-in-the-background) | Staying connected in the background | Resolved 2026-12-21: no ([ADR-0019](adr/0019-letting-connections-go-in-the-background.md)) |
| [Q19](#q19-slash-commands-the-model-cant-run-in-launched-sessions) | Slash commands the model can't run, in launched sessions | Open |
| [Q20](#q20-new-settings-for-a-claude-background-session) | New settings for a Claude background session | Resolved 2026-12-22: the daemon runs device sessions and changes settings in place ([ADR-0024](adr/0024-the-daemon-runs-device-sessions.md)) |
| [Q21](#q21-binding-a-launch-without-a-check-prompt) | Binding a launch without a check prompt | Resolved 2026-12-22 for Claude Code, 2026-12-23 for Codex ([ADR-0024](adr/0024-the-daemon-runs-device-sessions.md)) |
| [Q22](#q22-telling-that-codex-runs-a-thread-elsewhere) | Telling that Codex runs a thread elsewhere | Narrowed 2026-12-23: Codex is asked ([ADR-0024](adr/0024-the-daemon-runs-device-sessions.md)); open for a process that writes a thread without holding it |
| [Q23](#q23-claude-code-session-records-that-cant-be-read) | Claude Code session records that can't be read | Open |
| [Q24](#q24-starting-a-codex-turn-only-on-an-idle-thread) | Starting a Codex turn only on an idle thread | Open |
| [Q25](#q25-a-hand-off-to-a-terminal-across-a-daemon-restart) | A hand-off to a terminal across a daemon restart | Open |
| [Q26](#q26-conversations-in-the-claude-desktop-app) | Conversations in the Claude desktop app | Open |
| [Q27](#q27-the-android-app-on-real-devices) | The Android app on real devices | Open |
| [Q28](#q28-androids-local-network-permission) | Android's local network permission | Open |

## Questions

### Q1. Mirroring sessions that aren't rc on

Should sessions be mirrored (read-only) to devices even without rc on, so that "rc on" only controls whether the `Stop` hook waits?

- **Impact:** convenience, against how much leaves the Mac by default.
- **How to check:** decide after M3, from actual use.
- **Status: Resolved, 2026-12-14.** No. Only sessions that have been rc on (sessions launched from a device included) appear on devices. One turned off stays listed with the history mirrored while it was on, until it is purged, but its later turns aren't mirrored. Nothing about sessions never turned on leaves the Mac.

### Q2. Turning on rc from a device

Can a device turn on rc for a PC session at all? An idle session has no waiting hook, so an instruction can't be delivered until the next turn ends. Claude Code channels would solve this.

- **Impact:** the scope of "continue on the phone".
- **How to check:** whether Claude Code channels are available in the target environments; what `codex queue` can do for idle Codex threads.
- **Status: Resolved, 2026-12-14.** Not supported: rc on is done only at the PC. Since 2026-12-23 a session of a terminal isn't connected at all: it is closed there, and its conversation resumed from the device ([ADR-0025](adr/0025-no-agent-plugins.md)). Starting *new* sessions from a device stays in scope ([02-agent-adapters](spec/02-agent-adapters.md#launching-sessions-from-a-device)).

### Q3. Codex delivery path

How should instructions reach Codex: as `Stop` hook feedback (models may treat it as data, not as a user turn), or with `codex queue --thread … --resume` and the real text while the thread is idle on the resident app-server? Can `localImage` / `--image` be used for attachments on that path?

- **Impact:** whether Codex reliably acts on instructions from the phone.
- **How to check:** real models, M7. On 2026-12-14 both paths were found acceptable for the owner's environment, to be chosen by reliability: does the model act on the instruction, and does it show as a user turn in the TUI and the desktop app.
- **Status: Resolved, 2026-12-15 (Codex 0.177.4).** `Stop` hook feedback, for sessions whose `Stop` hook waits. The model acted on an instruction delivered that way (an `apply_patch`, then a shell command, then the requested reply), continuing the same `turn_id`.
  - `codex queue … --resume` also works, as a real user turn (`UserPromptSubmit` and `Stop` fire), but needs a resident app-server holding the thread; without one it only queues, with a warning. It is kept for waking idle threads of sessions launched from a device (M9).
  - Attachments are file paths for `view_image` on every path, a launch's first instruction included, since the prompt of `codex exec` is the launch check ([02-agent-adapters](spec/02-agent-adapters.md#attachments)).

### Q4. Reading attachments without a prompt

Does Claude Code ask for permission when `Read` reads a file outside the project, and does a `PreToolUse` `allow` for exactly that path skip the prompt in all permission modes? Does Codex's `view_image` need approval outside the workspace?

- **Impact:** attachments without prompts ([ADR-0006](adr/0006-attachments-as-files.md)).
- **How to check:** real builds, M10.
- **Status: Open.** M10 is built: denrei's `PreToolUse` hook allows `Read` of the session's own attachment files, which `scripts/attach-e2e.py` checks with a fake `claude`. Not yet checked against real Claude Code and Codex builds in every permission mode. If Claude Code still asks, the request reaches devices as an approval ([02-agent-adapters](spec/02-agent-adapters.md#attachments)).

### Q5. Reading transcripts for intermediate text

Is reading the transcript (Claude's JSONL, Codex's rollout) incrementally reliable enough for the assistant text between tool calls? Are there hooks that carry this text directly?

- **Impact:** the quality of the live timeline.
- **How to check:** real builds, M1 and M7.
- **Status: Open.** Built in M1 and M7: the transcript's tail is read at each hook ([02-agent-adapters](spec/02-agent-adapters.md#mirroring)). The formats are not stable contracts; when parsing fails, the intermediate text is skipped and the final reply from `Stop` is still shown. Its reliability across agent versions is still to observe.

### Q6. Stop waits of several days across sleep

How do very long `Stop` waits (days) behave across Mac sleep, for both agents?

- **Impact:** weekend use.
- **How to check:** observe in daily use.
- **Status: Open.**

### Q7. WebRTC libraries

Which WebRTC library: `webrtc-rs` or `str0m` on the host; Google's WebRTC framework or a hidden `WKWebView` running `RTCPeerConnection` on iOS?

- **Impact:** M6 effort, binary size, reliability.
- **How to check:** prototype both on the host; measure the app's size.
- **Status: Resolved, 2026-12-15.** str0m 0.26 on both sides, through its direct API with no SDP, in one crate, `denrei-rtc`, that the iOS app links as a static library ([ADR-0012](adr/0012-webrtc-with-str0m.md)). It uses the `rust-crypto` backend, patched to generate certificates without aws-lc. It adds about 1.8 MB to the installed app ([09](spec/08-setup-and-operations.md#build-and-install-the-ios-app)); Google's WebRTC framework is about 12.5 MB.

### Q8. Linux hosts

Which macOS-specific parts (launchd, paths, `getpeereid`, Keychain) need alternatives for Linux hosts?

- **Impact:** future scope.
- **How to check:** —
- **Status: Open.** Not started. The daemon's paths already have defaults off macOS (`~/.local/share/denrei` and `~/.local/state/denrei`).

### Q9. Markdown rendering on iOS

A third-party Markdown renderer on iOS, or a small in-house one?

- **Impact:** M3.
- **How to check:** prototype with real replies (tables, long code blocks).
- **Status: Resolved, 2026-12-14.** In-house: a small block parser (headings, lists, tasks, quotes, code, tables, rules) with inline styles from `AttributedString`, and no dependency ([07-ios-app](spec/07-ios-app.md#rendering)). To be revisited if real replies render badly. Since 2026-12-25 the colors of code blocks come from a package, HighlightSwift.

### Q10. Speech recognition of code terms

How much do contextual strings improve `SpeechTranscriber` on prompts that mix Japanese and code terms? Is `DictationTranscriber` better for short commands?

- **Impact:** voice input quality ([ADR-0007](adr/0007-on-device-speech.md)).
- **How to check:** a small benchmark with recorded prompts, M10.
- **Status: Open.** Voice input with the project's vocabulary is built (M10, [07-ios-app](spec/07-ios-app.md#voice-input)); the benchmark hasn't been run.

### Q11. Review of the channel protocol

Review the handshake, the record layer, resumption and sealed messages. Could the channel use a standard protocol instead? Noise with P-256 is non-standard; TLS 1.3 with raw public keys is heavy.

- **Impact:** the security of 1.0.
- **How to check:** an external or self review with the test vectors, M12.
- **Status: Resolved, 2026-12-16.** A self review of denrei/1 (handshake, records, resumption, sealed messages, push objects) with the vectors. It changed the protocol before 1.0 ([06-security](spec/06-security.md)):
  - TH3 hashes the low-S `sigH`;
  - a gap closes only the transport;
  - keys are 65-byte uncompressed everywhere;
  - signing and box keys must differ;
  - sealed messages name the device's enrollment;
  - signaling ids survive a restart.

  For 1.0 the channel stays `denrei-hs/1`: it fits Secure Enclave P-256 identities and record-preserving resumption. TLS 1.3 with mutually authenticated raw public keys (RFC 7250) is the standard alternative for a later version; Noise XK would need new X25519 static keys. The protocol is also modeled in ProVerif ([docs/model](model/README.md)).

### Q12. Live Activity update budget

How many priority-5 and priority-10 Live Activity updates per hour are delivered in practice, and does push-to-start work reliably for this use?

- **Impact:** the Live Activity design.
- **How to check:** measure, M11.
- **Status: Resolved, 2026-12-21.** There are no Live Activities, and no pushes at all ([ADR-0017](adr/0017-signaling-through-a-relay.md)), so the budget doesn't matter. It was never measured on a device.

### Q13. The box key in the Secure Enclave

Can the Notification Service Extension use a key stored in the Secure Enclave for HPKE, so that the device box key can live there too?

- **Impact:** key protection.
- **How to check:** test on a device, M8.
- **Status: Open.** The box key is in the Keychain; the signing key is in the Secure Enclave ([06-security](spec/06-security.md#keys)). Not tested on a device.
- **2026-12-21:** no extension opens sealed messages any more: the app alone opens the replies that come through the relay ([ADR-0017](adr/0017-signaling-through-a-relay.md)). What is left to check is whether the app can do HPKE with a Secure Enclave key.

### Q14. Push delivery for signaling

How fast and how reliably do pushes arrive for signaling? There are three kinds: priority-10 alert pushes to the iOS app in the foreground (answers); alert pushes to a Developer ID menu bar app that never asked to show notifications and isn't frontmost (offers), including after the Mac wakes from sleep; and background pushes (binding challenges, address updates).

- **Impact:** the connection time and reliability of the internet path.
- **How to check:** measure, M5 and M6.
- **Status: Resolved, 2026-12-21.** Pushes to the Mac app are too slow for signaling, so signaling goes through the gateway's relay, which the Mac stays connected to, and there are no pushes ([ADR-0017](adr/0017-signaling-through-a-relay.md)). The measurements that led there follow.
- With development builds, a real iPhone paired with a Mac over the internet path through a deployed sandbox gateway, so these pushes are delivered.
- **Measured 2026-12-20** on macOS 26 with the production gateway, the Developer ID build of denrei for Mac 0.1.0, and probe apps signed with Developer ID for production APNs, one allowed to show notifications and one never asked:
  - On that Mac, apsd lists every third-party topic on the production connection as nonwaking, denrei's and both probes' alike, so notification permission makes no difference. Apple's own services are the enabled topics.
  - APNs holds pushes to nonwaking topics and delivers them in batches. Over an hour, probes every 5 minutes arrived in 0.1 s; others waited 5 minutes, and offers from the iPhone arrived more than 60 s after they were sent, so the daemon dropped them as expired. Once apsd has a push, the app has it at once.
  - PushKit VoIP pushes aren't available to macOS apps (only to Mac Catalyst apps, which must report each as a call).
  - So an offer couldn't count on reaching the Mac within a device attempt's 60 s ([04-transport](spec/04-transport.md#signaling)). A connection the Mac keeps open to the gateway delivers offers at once.
- AppKit delivered remote notifications to the Mac app only while its main run loop was in the default mode, which is why the app asks its questions without a modal run loop. Noted 2026-12-21: with no pushes, it still does, so that what runs in the default mode (timers among it) doesn't wait while a question is open (`mac/DenreiMac/Sources/Model/Alerts.swift`).

### Q15. How often the internet path connects

How often does the internet path connect with STUN only, from cellular networks (carrier-grade NAT) and office Wi-Fi to a Mac at home or at the office? How much does port mapping on the Mac's router (NAT-PMP, PCP, UPnP) add?

- **Impact:** whether remote access works for most owners without Personal Hotspot.
- **How to check:** measure on real networks, M6.
- **Status: Open.** Port mapping with PCP and NAT-PMP is built and on by default ([04-transport](spec/04-transport.md#port-mapping)); UPnP IGD isn't used. On 2026-12-21 an iPhone on cellular connected to a Mac on home Wi-Fi (IPv4 only, the Mac's server-reflexive candidate alone) in 2 to 4.5 s from the offer reaching the Mac, over the relay, five times out of five. A Mac whose daemon may not use the local network answers with no candidate, and then rarely connects ([04-transport](spec/04-transport.md#the-hosts-connection)). How often each kind of network connects, how often a mapping is granted, and how much it adds, are still to measure.

### Q16. Bonjour on Personal Hotspot and home Wi-Fi

Does Bonjour discovery from the iOS app work on Personal Hotspot and on typical home Wi-Fi, and how quickly, within the 1 s budget before the internet path starts?

- **Impact:** the reliability of the local path.
- **How to check:** test on devices, M4.
- **Status: Open.** The local path is built (M4). `scripts/local-e2e.py` checks the daemon's Bonjour announcement and the connection on one Mac; discovery from an iPhone on these networks hasn't been tested.

### Q17. Codex subagent hooks in the plugin

When should the Codex plugin register `SubagentStart` and `SubagentStop`, so that devices list a Codex session's subagents as they do Claude Code's?

- **Impact:** whether a Codex session shows its subagents; whether a daemon too old for these hooks misreads them.
- **How to check:** once a denrei for Mac that handles them has been released for a while.
- **Status: Closed, 2026-12-23.** denrei needs no plugins ([ADR-0025](adr/0025-no-agent-plugins.md)), and nothing of `plugins/` changes. Whether a Codex thread the daemon runs should list its subagents, from what the app-server reports, is a question of its own. As it stood: the daemon handled them ([02-agent-adapters](spec/02-agent-adapters.md#subagents-and-background-tasks)), but the plugin didn't register them. The plugin installs from this repository and updates apart from denrei for Mac, and a daemon without that handling reads a subagent's hook, which names the subagent's own turn, as a new turn started at the PC. Codex also asks to trust each new hook. Claude Code's plugin registers them: there a daemon without that handling treats them like a subagent's tool calls.

### Q18. Staying connected in the background

Is the continued processing task that keeps the Macs connected in the background ([ADR-0014](adr/0014-staying-connected-in-the-background.md), [07-ios-app](spec/07-ios-app.md)) still worth what it costs, now that signaling goes through the relay?

- **Impact:** iOS shows the task as a large banner the user has to swipe away, and it keeps the radio and the app running. Without it, the app lets the connections go in the background and connects again when it comes back.
- **How to check:** the time to connect again when the app comes back, over the internet path, and over the hub that relays another Mac's connections, once that is built.
- **Measured:** on 2026-12-21, with the task stopped, the app came back to a Mac over cellular and the channel was open again within 5 s (2 to 4.5 s from the offer reaching the Mac). With gathering ending 300 ms after the first server-reflexive candidate and the internet attempt starting at once on cellular, the same return took about 1.9 s from the app letting the old connection go to the channel open (1.3 s to the offer reaching the Mac, 0.6 s from there). If the hub keeps it as quick, the task can go.
- **Status: Resolved 2026-12-21: no.** Through a hub, with denrei for Mac 0.1.3 on the local-only Mac and a build of the same source on the hub, the channel opened about 1.5 s after the offer reached the hub. The task is gone ([ADR-0019](adr/0019-letting-connections-go-in-the-background.md)).

### Q19. Slash commands the model can't run, in launched sessions

Can a session launched from a device run, as typed, a command its author keeps from the model (`disable-model-invocation`), Codex's built-ins (`/compact`, `/review`), or a command such as Claude Code's `/init` ([ADR-0021](adr/0021-slash-commands-from-a-device.md))?

- **Impact:** such commands are listed on the device but can't be run from it (`run: none`, `user_only`); Codex's compaction and review aren't offered.
- **How to check:** whether `claude --bg --resume <id> "/command"` runs the command, in a trusted directory. If it does, a restart could run it as `/compact` runs, but its prompt is then not the marked one that binds the session back, so binding needs another marker (one the hook client reads from the session's settings, or the session id during a restart). For Codex: whether a compaction (`thread/compact/start`) or review (`review/start`) turn on the local app server fires the plugin's hooks, so the daemon mirrors it and doesn't take it for a turn started at the PC.
- **Status: Open.** Claude Code's custom commands and skills go through the model. Its `/compact` is an instruction to the process the daemon runs for a launched session, which runs it as typed ([02-agent-adapters](spec/02-agent-adapters.md#slash-commands)); that process could run other commands the same way, which isn't offered yet. (Amended 2026-12-22.)

### Q20. New settings for a Claude background session

How can a launched Claude Code session take a new model, effort or permission mode?

- **Impact:** Claude Code keeps the options a background session was started with, and `claude --bg --resume <id>` with any flag starts a copy of such a session under a new id, also when it is stopped and the flags are the ones it has. A restart for new settings passes them, so it starts a copy: the daemon stops the copy, the restart fails, and the session is set rc off ([02-agent-adapters](spec/02-agent-adapters.md#settings)). Wakes and compactions resume with no flag, and keep working.
- **How to check:** whether `claude rm <short id>` (which takes the session off the background list, keeps its transcript, and deletes its worktree) followed by `claude --bg --resume <id> <settings>` continues the same id: on 2026-12-22 a conversation not on the list kept its id with flags. A worktree session can't go that way. Otherwise, whether Claude Code takes the settings inside the session (`/model`, `/effort`, the permission mode) from a resume without flags, or from a `--settings` file it reads again at each resume (it does read a rewritten one).
- **Status: Resolved on 2026-12-22 for sessions launched or resumed from a device.** The daemon runs them in a `claude -p` stream-json process of its own, which takes a new model, effort and permission mode in place (`set_model`, `apply_flag_settings`, `set_permission_mode`), with no restart and no copy ([ADR-0024](adr/0024-the-daemon-runs-device-sessions.md), [02-agent-adapters](spec/02-agent-adapters.md#settings)). Checked with Claude Code 2.1.354.

### Q21. Binding a launch without a check prompt

Can a launched session be bound without the check prompt, so that its first prompt is the user's instruction?

- **Impact:** every launch, and every restart and wake of a Claude Code session, runs a check turn: a short model call, a turn in the conversation's history, and the first prompt Codex shows for a launched thread. Claude Code's title for it no longer comes from the check prompt (`--name`, [02-agent-adapters](spec/02-agent-adapters.md#titles)).
- **What holds:** the environment of the command that starts `claude --bg` reaches neither the session nor its hooks, and `--bg` ignores `--session-id`. An `env` block in a `--settings` file (or inline JSON) does reach the `SessionStart`, `UserPromptSubmit` and `Stop` hooks, and Bash tools. `claude --bg` with no prompt starts an idle session, and `SessionStart` (source `startup`) fires. So a per-launch settings file could carry the secret, and the session could bind at `SessionStart`.
- **What stands in the way:** a resume with any flag starts a copy ([Q20](#q20-new-settings-for-a-claude-background-session)), so the settings file would have to keep one path for the session's life and be rewritten for each restart; a wake has no instruction of its own to resume with (an unsynced session keeps nothing queued), so it would still need a prompt; `SessionStart` carries no `permission_mode`, so the unsafe-mode check could only come at the first prompt; a Claude launch can bind before `--bg` names its session, and the instruction can't wait for that once it is the prompt; attachments would have to go on the command line; and for Codex, the first turn would run in `exec` with the approvals it routes there. The check turn is also what re-syncs a session in the lifecycle model.
- **Status: Resolved on 2026-12-22 for Claude Code, and on 2026-12-23 for Codex.** A Claude Code launch runs in the daemon's own process under an id the daemon chose (`--session-id`), so it binds as it starts, and its first input is the user's instruction ([ADR-0024](adr/0024-the-daemon-runs-device-sessions.md)). A Codex launch runs as a thread on the resident app-server, which the daemon starts itself (`thread/start`): it binds once Codex answers with the thread's id, and its first turn is the user's instruction (checked with Codex 0.179.0).

### Q22. Telling that Codex runs a thread elsewhere

How can the daemon tell, before it resumes a Codex thread, that no process of Codex runs it?

- **Impact:** a resume runs the thread on Codex's local app-server, and `thread/read` there says only whether that app-server runs a turn of it. A terminal at the Mac, a plain `codex exec` or the Codex app may hold the same thread in a process of its own, and the local app-server then reads its rollout and reports it `notLoaded` or `idle`. Two processes writing one rollout would interleave two conversations. The daemon refuses a thread whose rollout was written to in the last 2 minutes ([02-agent-adapters](spec/02-agent-adapters.md#resuming-a-conversation)), which is conservative but not sure: a turn of another process that writes nothing for longer (a long tool call, a question waiting at a terminal) isn't seen, and a thread that just ended can't be resumed for 2 minutes.
- **How to check:** whether Codex records which process holds a thread (a lock on the rollout, a field of its state database, a status a `thread/list` on another app-server reports); whether its TUI and app connect to the local app-server daemon, so that its status would cover them; whether `codex exec resume` refuses a thread another process holds.
- **Status: Narrowed on 2026-12-23** (Codex 0.179.0). The daemon resumes a thread on the resident app-server itself, as a client of it ([ADR-0024](adr/0024-the-daemon-runs-device-sessions.md)), and asks Codex rather than reading the rollout: `thread/read` there shows a turn that app-server runs, the terminal's included, and `thread/resume` is refused ("already has an active writer") while another app-server holds the thread, as the Codex app's does. The 2-minute guard is gone. Which process has a thread is told by its lock file before a resume ([ADR-0028](adr/0028-going-on-in-a-copy.md)). Still open: whether every process that writes a thread holds it that way (a plain `codex exec` with its own app-server, an older TUI), which only Codex can say. A `codex exec` an earlier version of denrei ran for a launch is known by its pid and start time, and holds its thread until it is gone ([03-session-lifecycle](spec/03-session-lifecycle.md#daemon-restart)).

### Q23. Claude Code session records that can't be read

Does Claude Code ever leave a record in `sessions/` that can't be read for long: one that names no process, or one of a live process that isn't JSON?

- **Impact:** right before it starts a process for a conversation, the daemon counts such a record as one that may have the conversation open at the Mac, and starts nothing until it can be read ([02-agent-adapters](spec/02-agent-adapters.md#where-a-claude-code-conversation-is)). A record that stays that way would stop every start of the daemon's, with "Claude Code's session records couldn't be read", until it is removed. Being written as it is read is covered by reading again (three reads, 100 ms apart).
- **How to check:** how Claude Code writes a record (in place or by renaming a temporary file, and that file's name), and whether a process killed while writing it leaves a partial file; whether files other than `<pid>.json` appear there.
- **Status: Open.** Raised on 2026-12-22, with Claude Code 2.1.354.

### Q24. Starting a Codex turn only on an idle thread

Can the daemon start a turn on a shared Codex thread so that Codex refuses it, rather than folds it in, when another client's turn runs?

- **Impact:** the daemon reads the thread right before each `turn/start` and sends nothing into a running turn ([02-agent-adapters](spec/02-agent-adapters.md#codex-1)). A turn a terminal starts between that read and the `turn/start` takes the device's instruction as more input, under the settings that terminal gave its turn, which may be full access.
- **How to check:** whether a later Codex has a `turn/start` that fails on an active thread (an expected status, or `turn/steer`'s `expectedTurnId` the other way round), or a queue (`thread/queue/add`) whose entries start as turns of their own with the settings they name.
- **Status: Open.** Raised on 2026-12-23, with Codex 0.179.0.
- **Note (2026-12-23):** whose turn it is in that moment is told by the turn's first user message (its `clientId`); a turn whose first message wasn't seen is unsure, and the daemon answers nothing in it for the Mac. Checked the same day against a throwaway Codex 0.179.0 app-server (its own `CODEX_HOME`, two clients on it: the daemon's driver through `denrei dev-client`, and a scripted client standing in for a terminal):
  - A `turn/start` sent while another client's turn runs is folded into that turn: Codex answers with that turn's id. On the sender's connection, that turn's `turn/started` and its first user message come before the answer.
  - A user message carries the `clientUserMessageId` it was sent with as its `clientId`, the folded one included; a client that sends none gets `null`.
  - A turn that names `cwd`, `runtimeWorkspaceRoots` and `environments` runs there whatever another client set before (`pwd` is the session's directory), and a write outside it is denied by the sandbox. Named none, the turn runs in the directory the other client moved the thread to.
  - A turn that names `sandboxPolicy` and `approvalPolicy` replaces a permission profile another client chose (`:danger-full-access` with `never`): the profile is cleared and the write outside is denied, while without them the same write succeeds. What the profile denied beyond a sandbox is lost with it ([below](#2026-12-24-codex-cli-01790-and-01800-permission-profiles)).
  - A thread no turn has run in yet has no rollout, and another client can't resume it until one has.
- **Note (2026-12-23):** two narrow cases are left as they are, both rooted in Codex not saying whose a turn is when it starts:
  - Two devices on one session, one tapping Stop and the other Allow on an approval of a turn not verified yet: if the Allow is handled first, it meets the stop and is declined, though the stop itself is then not sent. The request is declined, never accepted against the user's choice.
  - While a device's `/compact` sets its settings, a terminal starting a turn whose prompt begins like a background notice (`<task-notification>`) is shown under the compaction's generation, so a device's stop of the compaction can interrupt it.

### Q25. A hand-off to a terminal across a daemon restart

Should a Claude Code conversation handed to a terminal (`denrei resume`) stay kept for it when the daemon restarts in between?

- **Impact:** hand-offs are kept in memory ([02-agent-adapters](spec/02-agent-adapters.md#opening-them-at-the-mac)). A daemon that restarts while the terminal's agent has started but not yet written its session record (a fraction of a second as a rule) doesn't see it: an instruction from a device then starts the daemon's process too, and the two may write the conversation at once until the watcher sees the terminal. The model's `handedAlone` holds only for a hand-off asked for since the last restart.
- **How to check:** whether storing the asking process's pid and start time with the launch, and keeping the hand-off at the next start while that process lives, closes it without keeping conversations from devices for a process that has nothing to do with them.
- **Status: Open.** Raised on 2026-12-23.
- **Note (2026-12-23):** a second way to the same two writers: for a launch that has ended, the app offers Claude Code's own `claude --resume <id>` (`denrei resume` lists only bound launches), which no hand-off keeps. Run at the Mac while a device's resume of that conversation is starting, the daemon's process may start before the terminal's agent has written its record. Closing it would take `denrei resume` accepting a conversation of an ended launch (listed, released through a path that doesn't need rc on, its looks not ending the hand-off for an ended launch) and a device's resume that waits for the hand-off; a user can always type `claude --resume` there anyway.
- **Note (2026-12-23):** a third way, left as it is: a wrapper configured as the Claude Code command that starts Claude Code again after it crashed. The hand-off ends when the wrapper's first Claude Code has the conversation open, so an instruction waiting on the queue may start the daemon's process between the crash and the wrapper's next start. Keeping the hand-off while the wrapper lives would leave the queue waiting behind one that only stays open.

### Q26. Conversations in the Claude desktop app

How does a Claude Code conversation move between a device and the Claude desktop app?

- **Impact:** the desktop app keeps the conversation in the same transcripts as the terminal but has a session list of its own, so one a device started doesn't show there. Its Claude Code process for a conversation doesn't keep a device from it while it is idle ([ADR-0027](adr/0027-going-on-with-what-the-mac-has-open.md)); while it answers, or has background work or a schedule of its own, what a device sends waits. The app ends an idle one on its own after 15 to 30 minutes, as its log says ("Idle timeout reached", then "Pausing session … (idle_timeout)"), but not always: one was still there 10 hours after its timeout, and one with a schedule keeps the conversation that long.
- **How to check:** whether `claude --desktop --resume <id>` (documented by Claude Code) opens a conversation made with `-p`, so that the Mac app's menu could offer it; and what ends the desktop app's process for a conversation (archiving it, closing it, quitting the app), so that a device can say what to do.
- **Status: Open.** Raised on 2026-12-23, from Claude Code's documentation and the records on one Mac.
- **Note (2026-12-23):** using a conversation from a device while the app shows it is settled by [ADR-0027](adr/0027-going-on-with-what-the-mac-has-open.md), checked with a process started as the app starts it (`CLAUDE_CODE_ENTRYPOINT=claude-desktop`, stream-json), not with the app itself. A schedule made with `CronCreate` goes on in the next process that resumes the conversation, whichever program starts it, with nothing written to the transcript about it (Claude Code 2.1.357). What is left: whether the app's process shows `busy` and `waiting` in its record as that one did.

### Q27. The Android app on real devices

The app has run in an emulator, where a script can tell it where the Mac is, and on one phone, a Pixel 9 Pro Fold with Android 17 (2026-12-29). There it found the Mac on Wi-Fi, reached it over the internet from a cellular network, moved between the two paths and got notifications.

- **To check:** other phones; finding a Mac with `NsdManager` on a hotspot of the phone's and on the Personal Hotspot of an iPhone; one try to connect right after Wi-Fi went off that failed for a minute on that phone, not seen again; how soon a channel is resumed after the system froze the app; signing with the Keystore of several makers; on-device dictation in Japanese and English, and hands-free with a headset.

### Q28. Android's local network permission

Android 17 has a permission for the local network (`ACCESS_LOCAL_NETWORK`), which an app that targets it has to ask for. The app targets Android 16 (API 36), which doesn't.

- **To decide:** when the app asks, and what it says when it is refused, before it targets API 37.

## Checked behavior

Hook behavior the implementation relies on, checked against real builds.

### 2026-12-14, Claude Code 2.1.346: hook inputs and outputs

- Hook inputs carry `session_id`, `transcript_path`, `cwd`, `prompt_id`, `permission_mode` and `hook_event_name`.
- `PreToolUse` has `tool_use_id`. `PermissionRequest` has none, but has `permission_suggestions`.
- `Stop` has `stop_hook_active` and `last_assistant_message`.
- With `claude -p`, `UserPromptSubmit` for a plugin command arrives before `UserPromptExpansion`, with the same `prompt_id`.
- A `Stop` hook returning `decision: "block"` with a `reason` continues the conversation with that text, and the next `Stop` has `stop_hook_active: true`.
- A `PermissionRequest` answer with `behavior: "allow"` runs the tool.
- A `PreToolUse` deny with the stop message makes Claude report and end the turn.

### 2026-12-14, Claude Code 2.1.346: end to end with the M1 daemon

With the M1 daemon and plugin (`claude -p "/denrei:on"`): rc on, the `Stop` wait, delivering an instruction, mirroring tool calls and the final reply, an approval allowed from the client (linked to its `tool_use_id`), a stop from the client, and rc off releasing the wait.

### 2026-12-15, Codex CLI 0.177.4: plugins and hooks

- Plugins (`.codex-plugin/plugin.json` with `skills` and `hooks`) install from a marketplace with `codex plugin marketplace add` and `codex plugin add`. `.agents/plugins/marketplace.json` is preferred to `.claude-plugin/marketplace.json`.
- Plugin hooks start untrusted and run only once trusted; `hooks/list` on `codex app-server` reports each hook's `trustStatus`.
- Hook commands get `PLUGIN_ROOT` and the parent's environment.
- Hook events: `UserPromptSubmit`, `PreToolUse`, `PermissionRequest`, `PostToolUse`, `Stop`, `Interrupt`, `SessionStart`, `SessionEnd` and others; no `Notification`.
- Inputs carry `session_id`, `turn_id`, `transcript_path` (the rollout), `cwd`, `model` and `permission_mode`.
- `UserPromptSubmit` has the raw `$plugin:skill` text.
- `PreToolUse` for `apply_patch` has the patch in `tool_input.command`; `PostToolUse` has `tool_response` as text.
- `PermissionRequest` (a rerun outside the sandbox) has no `tool_use_id` and no `permission_suggestions`, and adds `description` to the rerun's `tool_input`.
- `Stop` has `stop_hook_active` and `last_assistant_message`; `decision: "block"` continues the same turn with `reason`.
- `Interrupt` fires when a turn is interrupted.
- `Interrupt` and `SessionEnd` timeouts are clamped to 3 s; 691200 s is accepted for `Stop` and `PermissionRequest`.
- The rollout's `turn_context` has `sandbox_policy`, `permission_profile` and `file_system_sandbox_policy`.
- `codex exec` waits on stdin unless it is closed.

### 2026-12-15, Codex CLI 0.177.4: end to end with the plugin

With the plugin installed from this repository and `codex exec '$denrei:on'` in the workspace-write sandbox (a script of its own, removed with [ADR-0025](adr/0025-no-agent-plugins.md)): rc on, the `Stop` wait, an instruction delivered from the client, its `apply_patch` mirrored with the patch as diff, the final reply mirrored, and rc off releasing the wait so that `exec` ends.

Not checked: the desktop app (its skill link format and hook review), and a session with `approval_policy = "never"` or `danger-full-access`.

### 2026-12-15, Claude Code 2.1.346: launching

With a temporary `CLAUDE_CONFIG_DIR` and a hook that blocks the first prompt (no model call):

- `claude --bg "<prompt>"` prints `backgrounded · <short id>` and the `claude attach`, `logs` and `stop` lines on stdout, and exits 0. The short id is the first 8 characters of the `session_id` that the hooks report.
- In a directory whose workspace trust wasn't accepted, it prints "Workspace not trusted. Run `claude` in <dir> once and accept the trust prompt, then retry." and exits 1.
- `--session-id` is ignored with `--bg` (with a warning).
- The session's hooks run under the background service, with the environment it started with, not the environment of a later `claude --bg`.
- The hooks are `SessionStart`, then `UserPromptSubmit` with the prompt as given and `permission_mode` `auto`. A `decision: "block"` keeps the prompt from the model, and the session stays idle.
- `--worktree` runs the session in `<dir>/.claude/worktrees/<name>` (the hooks' `cwd`). In a directory outside Git it still prints an id, and the session fails before its first hook ("Can only use --worktree in a git repository").
- `claude stop <short id>` prints `stopped <short id>`, fires `SessionEnd` (`reason: "other"`) and keeps the worktree. Stopping it again exits 0; an unknown id exits 1.
- `claude agents --json --all` lists `id`, `sessionId`, `cwd` and `state`.

### 2026-12-15, Codex CLI 0.177.4: launching

With a temporary `CODEX_HOME`, a placeholder API key and a hook that blocks the first prompt (no model call):

- `codex exec` runs the hooks as its own children, its command line (the prompt included) visible to `ps`. When `UserPromptSubmit` blocks, `exec` fires `SessionEnd` and exits 0.
- Without a login it exits 1 with "Not logged in" before any hook.
- `--worktree` runs the session in `$CODEX_HOME/worktrees/<id>/<dir name>`, a detached Git worktree of the directory.
- `codex queue --thread <id> --message <text> --resume` without a running local app-server queues the message, warns "could not resume thread … start a local daemon or specify a server with --remote" and exits 0. The message stays in Codex's queue and runs when the thread is next resumed.
- `codex app-server daemon start` starts the local app-server (under `$CODEX_HOME`) when it isn't running. With it running, `codex queue … --resume` resumes a thread that `exec` started and ended, and runs the message as a user turn whose hooks (`SessionStart`, `UserPromptSubmit` with the message as `prompt`, the thread's id as `session_id`) are children of that app-server.
- Hooks that aren't trusted don't run there (`--dangerously-bypass-hook-trust` applies only to the `exec` it is given to).

### 2026-12-22, Claude Code 2.1.354: names and resumes

- `claude agents --json --all` lists a background session whose process is still there, idle, as `state: done` with a `pid` and a `status` (`idle`); without `--all`, only those and the running ones are listed. One whose process has exited is `done` (or `stopped`) with neither.
- `--name <title>` writes `custom-title` and `agent-name` records, and the hooks' input carries it as `session_title` (`SessionStart`, `UserPromptSubmit`; not `Stop`). The title Claude Code makes (`ai-title`) is written too, but the one named is what Claude Code shows. `--bg` then prints `backgrounded · <short id> · <title>`. The title records are written again as the session goes on, so the end of the transcript has the latest.
- `claude --bg --resume <id>` of a session `claude agents` lists as a background one: with no other flag, it goes on under the same id ("woke session … with its saved options"), with the options it was started with, and reads a `--settings` file it was given again. With any flag it starts a copy under a new id, also with the same flags. Of a session that is running (an idle background one included), it starts a copy.
- `claude --bg --resume <id> <flags>` of a conversation not on the background list goes on under the same id, and the session is a background one with those options from then on. A resume without `--name` keeps the conversation's `custom-title`, but Claude Code makes a new `ai-title` from the resume's prompt, and `claude agents` then shows that name.
- `claude rm <short id>` takes a session off the list and keeps its transcript. `claude purge <path>` deletes a project's transcripts and its entry in `~/.claude.json`.

### 2026-12-22, Claude Code 2.1.354: the daemon's own process

Through `denrei dev-client` with a `DENREI_HOME` of its own, in a scratch directory, with Haiku:

- `claude -p --input-format stream-json --output-format stream-json --verbose --permission-prompt-tool stdio --session-id <id> --name <title>` starts with no check turn; the first user message is the first turn. It writes a session record `sessions/<pid>.json` with the daemon's child's own `pid`, the `sessionId`, `kind: interactive` and `entrypoint: sdk-cli`, and removes it as it exits.
- A `can_use_tool` request carries `tool_use_id` and `permission_suggestions`; an allow with `updatedInput` runs the tool. `set_permission_mode` and `set_model` are answered in place.
- An `interrupt` ends a turn under way with an error `result`; the process stays.
- `--resume <id>` (no `--fork-session`) goes on in the same transcript under the same id. The process reports its first turn (`system`/`init`) 0.11 to 0.15 seconds after it is started; a one-line instruction is answered in a median 1.2 seconds by a process started for it, against 0.5 seconds by one already running (four of each).
- `claude -p --resume <id> --fork-session --no-session-persistence` (the runs of `/context` and `/btw`) writes session records under new session ids, not the conversation's, and no transcript.
- `initialize` is answered within about 100 ms, before any user message, with `claude_code_version`, `current_permission_mode` and `pid`, but not the model. `system`/`init` comes only with a user message, once per turn. `--permission-mode bypassPermissions` takes effect in print mode with no other flag.
- A `PreToolUse` hook callback registered through `initialize` with no matcher is called for every tool call: for a `Read` in the project directory that Claude Code allows by itself, and in `bypassPermissions` too. Its input has `session_id`, `transcript_path`, `cwd`, `permission_mode`, `hook_event_name`, `tool_name`, `tool_input` and `tool_use_id`. An answer with `permissionDecision: "deny"` (or `decision: "block"`) blocks the call, with its reason in the tool's result; `continue: false` doesn't.
- After the daemon closes an idle process's input, the process has exited and its session record is gone about 0.5 seconds later, also right after an `interrupt`.

### 2026-12-22, Codex CLI 0.179.0: past threads and resumes

- `thread/list` (on a `codex app-server` over stdio) takes `cwd`, `limit`, `cursor`, `sortKey: "updated_at"`, `sourceKinds` (by default only interactive threads: `exec` ones need `exec` named) and `useStateDbOnly`. Each thread has `id`, `name`, `preview` (its first prompt), `updatedAt` (seconds), `cwd`, `status` and `ephemeral`; `nextCursor` is the next page's cursor. It answered in about 20 ms. Its protocol schema (`codex app-server generate-ts`) has `cwd` as a path or a list of paths, matching threads whose `cwd` is exactly one of them.
- `thread/read` with `includeTurns: false` on the local app-server daemon reads a thread it hasn't loaded, and says whether one runs (`status.type`: `notLoaded`, `idle`, `systemError`, or `active` with `activeFlags`). Its `thread.path` is the rollout's path (marked unstable in the protocol). On a `codex app-server` over stdio, `thread/list` and `thread/read` give `notLoaded` for the threads that app-server hasn't loaded.
- `thread/list` with a cursor that isn't one of its answers an error, code -32600, "invalid cursor: …".
- `codex exec resume --remote unix:// --skip-git-repo-check <thread id> <prompt>` of a thread `codex exec` started goes on with the same thread (one rollout), on the local app-server daemon. `exec resume` takes no `-s`, `-C` or `--approve-for-me`.

### 2026-12-23, Claude Code 2.1.357: schedules and background tasks in the daemon's kind of process

`claude -p --input-format stream-json --output-format stream-json --verbose --permission-prompt-tool stdio`, in a scratch directory, with Haiku and hook callbacks registered through `initialize`:

- **Schedules fire.** With nothing written to its input, the process started a turn for `CronCreate` (`* * * * *`) every minute, about 20 seconds after each was due, and for `ScheduleWakeup` (60 seconds) 27 seconds late: a `command_lifecycle` (`state: started`, `wakeup_source` `schedule_wakeup` or `loop_wakeup`; it names its command by `command_uuid`, and an instruction given with a `uuid` had `queued`, `started` and, after its `result`, `completed`), then `UserPromptSubmit`, `system`/`init` and a `result`, as for any turn.
- **What is said of them.** The tools' results have `id`, `recurring` and `nextFireAt` (`CronCreate`), or `scheduledFor` (`ScheduleWakeup`, without an id), in ms, with a fraction. The input of a `Stop` callback, which comes before the `result`, has `session_crons`: every schedule pending, with `id`, `schedule`, `recurring`, `prompt`, `next_fire_at`, and `loop: true` for a wakeup. One that came once is gone from the `Stop` of its turn. No message of the stream lists them.
- **`initialize` says what is under way.** Its answer has `work_in_flight`: `background_tasks` and `session_crons` (how many), `session_cron_list` (as a `Stop`'s `session_crons`) and `busy`. It had the recurring schedule of a conversation just resumed, before any turn. Sent again to the idle process, `initialize` was answered the same way with the list as it was then. Hooks given with the second one replaced those of the first, each called once per tool call; without hooks, the first ones stayed. 2.1.353, 2.1.355 and 2.1.356 answered both alike. After each answer comes a `background_tasks_changed` with the list as it is, also when nothing changed (checked on 2026-12-23 with 2.1.357).
- **A turn that fails has no `Stop`.** With a model that doesn't exist, a turn, one a schedule started included, ended with a `StopFailure` hook whose input has no `session_crons`, and an error `result`; the schedule stayed.
- **They outlive the process.** After its input was closed and the conversation resumed with `--resume`, `session_crons` had the recurring one again, and it fired. One that was to come once and was due while no process ran was gone after the resume, and didn't fire.
- **Background tasks.** `background_tasks_changed` lists all of them (`tasks`: `task_id`, `task_type` `local_bash` or `local_agent`, `description`, `subagent_type`) each time one starts, ends or moves to the background. Its description in the binary says to replace one's list with each, and that nothing is sent at startup. It is in the binaries of 2.1.346 and later.
  - A command that ran into its `timeout` went on in the background: its first `task_started` came then, with `is_backgrounded: true`.
  - A foreground subagent has a `task_started` with `is_backgrounded: false` as it starts. Moved (here by the control request `background_tasks`), it got `background_tasks_changed` and a `task_updated` with `patch: {"is_backgrounded": true}`, and no second `task_started`.
  - A background subagent that ended its turn with a command of its own running left `tasks` and stood in `waiting_task_ids` until the command ended and it went on.
  - A `Monitor` is a `local_bash` there, and `type` `monitor` in a `Stop`'s `background_tasks`.

### 2026-12-23, Claude Code 2.1.357 and Codex CLI 0.180.0: side questions

Through `denrei dev-client` with a `DENREI_HOME` of its own, in a trusted repository, with Haiku and gpt-5.6-luna at low effort:

- `side_question` was answered in 0.7 to 1.2 seconds while a `Bash` call of 25 seconds ran, and named the command that ran. The turn went on to its end; neither the transcript nor a later question to the conversation knew of the side questions. An `interrupt` of the turn didn't end a side question on its way.
- It is answered before any turn too, and by a process started for it: 1.2 seconds with the start.
- A control request Claude Code doesn't know is answered with `error_code: unsupported_request` and "Unsupported control request subtype: …". One taken back with `control_cancel_request` is answered with `error_code: side_question_cancelled`.
- Two questions on a conversation with 34,000 tokens cost $0.0004 each (`get_session_cost`), with 34,000 tokens read from the cache and none written to it.
- An ephemeral fork made during a turn, with `experimentalPredictionMode`, knew the command that ran. It took 60 to 90 ms to make. Its first question had 14,259 tokens of input, 13,968 of them from the cache. In the read-only sandbox it quoted a file, and a `touch` failed. The rollout of the session's thread had nothing of it.
- A question that asked for one started a subagent in the fork, and its command (`sleep 200`) ran on after the turn. `thread/list` with `ancestorThreadId` named it neither under the fork nor under the session's thread, and `thread/turns/list` refuses an ephemeral thread. The connection that made the fork heard the subagent's turns, with the fork's turn as their `rootTurnId`.
- `config: {"thread_unload_delay_secs": 1}` is taken by `thread/fork`: the fork was no longer loaded a second after it was unsubscribed from.
- What a fork can do was tried in a `CODEX_HOME` of its own, with a model provider that answers with scripted tool calls, an MCP server and hooks that leave a trace, and a rule that allows a `touch` (gpt-5.6-luna, gpt-6.2-sol, gpt-5.4 and gpt-5.2-codex):
  - With a read-only `sandboxPolicy` and `approvalPolicy: never`, the MCP server's tool ran, so did the hooks and the user's `notify` program, and the `touch` that the rule allows wrote its file outside the sandbox. A granular approval policy with `rules: false` didn't change that.
  - With a permission profile that denies reading a path, one that needn't exist, that `touch` failed, as other writes and `curl` did.
  - `mcp_servers` given as an object merges with the configuration by server: `{"<name>": {"enabled": false}}` turns one off, also one a project's configuration adds. A dotted key with a quoted name is refused.
  - `agents.enabled: false` takes the subagent tools away; `features.multi_agent: false` alone doesn't. The model may still read of them in the conversation; a call is answered "unsupported call".
  - A fork with a `config` runs with the configuration's model unless `model` names another.
  - `config/read` has the arguments an app-server was started with, over the user's and the project's configuration (a project's `web_search = "live"` too), but nothing of a thread's own `config`. An app-server started with the limits, beside the one the thread was on, forked it during a turn, and the fork knew the command that ran. As its input closed it exited, and its command, which was in a process group of its own, ended with it.
  - `experimentalPredictionMode` takes no `config` but the unload delay. With `experimentalDisablePredictionMcp` its MCP servers were off, and its hooks ran.
- With the user's own configuration (connectors, plugins with MCP servers, hooks), the fork was made and checked in 0.2 seconds, and named `apply_patch`, `exec_command`, `write_stdin`, `view_image` and the readers of MCP resources as its tools. End with a side question's command running left nothing of it 0.4 seconds later.
- A thread with no turn yet can't be forked: "no rollout found for thread id …".
- After several turns in a minute, some took 30 to 50 seconds: Codex was answered 429 and said "Reconnecting... 1/5" before it went on by itself.

### 2026-12-20, Claude Code 2.1.353: background tasks and subagents

- `SubagentStart` has `agent_id` and `agent_type`. `SubagentStop` adds `agent_transcript_path`, `last_assistant_message`, `stop_hook_active` and `background_tasks`. A subagent's hooks, tool hooks included, carry its `agent_id` and the session's latest `prompt_id` (a background subagent's, after its turn ended, that of the prompt that came since).
- `background_tasks` is `[]` when nothing runs.
- `Stop` has `background_tasks` (each with `id`, `type` `shell` or `subagent`, `status`, `description`, and `command` or `agent_type`) and `session_crons`. A background subagent's `id` is its `agent_id`.
- A finished background task arrives as a `UserPromptSubmit` whose `prompt` is a `<task-notification>` (with `<task-id>`, `<tool-use-id>`, `<output-file>`, `<status>` and `<summary>`), with a new `prompt_id`, and the agent goes on with it. It arrives only once no `Stop` hook runs: a task that finished while the hook waited was taken up when the hook returned.
- An `Agent` call ran in the background, its `PostToolUse` coming at once, also without `run_in_background`.

### 2026-12-20, Codex CLI 0.179.0: subagents

- `SubagentStart` and `SubagentStop` (with a `matcher`) come in the parent's session (`session_id`) with the subagent's own `turn_id`, `agent_id` and `agent_type` (`default`). `SubagentStart`'s `transcript_path` is the subagent's rollout; `SubagentStop` has the parent's, and adds `agent_transcript_path`, `last_assistant_message` and `stop_hook_active`.
- The subagent's tool hooks (`PreToolUse`, `PostToolUse`) come the same way: the parent's `session_id`, the subagent's `turn_id`, `agent_id` and rollout.
- The parent spawns and waits for its subagents with tools of its own (`collaborationspawn_agent`, `collaborationwait_agent`) within its turn, and its `Stop` has no background tasks.

### 2026-12-23, Codex CLI 0.179.0 and its app-server 0.180.0: what outlives a turn

With a scripted client of the user's resident app-server (which updates itself, and was 0.180.0 with the CLI at 0.179.0), and, for the interrupt, the background terminals and the approval request, of a `codex app-server` 0.179.0 over stdio, which did the same:

- `turn/interrupt` during a command is answered in about 50 ms, and `turn/completed` (`interrupted`) comes with it. The command runs on, in `thread/backgroundTerminals/list` (`itemId`, `processId`, `command`, `cwd`). `terminate` ends it at once (`terminated: true`, `false` for one that is gone), and so does `clean`; its `item/completed` (`failed`) follows. All three are refused without the experimental capability, and work on a connection that hasn't opened the thread. A turn over already gives "no active turn to interrupt".
- A running command is in neither `thread/items/list` nor `thread/turns/list`: only its `item/started` says which turn it is of. A command left running gives `item/completed`, with the ended turn's id, as it ends; no turn starts for it.
- A thread no client has open is unloaded about 60 seconds after it went idle (or was unsubscribed from), and its background command is gone with it. A turn whose client vanished went on to its end first; one that waited for an approval kept waiting, and `thread/resume` got the request again.
- A subagent (`subAgentActivity` with `agentThreadId`) runs on when its parent's turn is interrupted, and when the parent is unloaded. `thread/list` with `ancestorThreadId` lists it with its status. As it ends, its parent starts no turn. Its own turn's `rootTurnId` is the parent's turn whose work it does: a new task from a later turn starts a turn of the subagent's with that one's id, and a message to a subagent at work goes into the turn it runs, whose `rootTurnId` stays; either gives a `subAgentActivity` of kind `interacted` in the parent's turn. Its approval requests come to the clients of the parent, with its own thread's id.
- A process detached with `nohup … &` was gone as its command ended.
- `item/commandExecution/requestApproval` lists `accept`, `acceptWithExecpolicyAmendment` and `cancel` in `availableDecisions`, not `decline`; answered `decline`, the command is declined and the turn goes on. `apply_patch` outside the workspace is refused with no request.
- The terminal: Esc interrupts the turn and says "1 background terminal running · /ps to view · /stop to close"; `/stop` ends them; quitting during a turn asks whether to cancel it, leave it running, or stop it and exit. A command typed with `!` is a turn with no message, its item's `source` `userShell`, and isn't listed as a background terminal. `codex resume <id>` joins the thread the daemon has open; with a `-c` option it runs an app-server of its own and says "This conversation is open in another app".

### 2026-12-23, Claude Code 2.1.357 and Codex CLI 0.179.0: a plugin left installed

With denrei's plugins installed in a temporary `CLAUDE_CONFIG_DIR` and `CODEX_HOME`, their hooks trusted, the `denrei hook` of [ADR-0025](adr/0025-no-agent-plugins.md), and a fake model API:

- Claude Code (`-p`, a turn with a `Bash` call): `UserPromptSubmit`, `PreToolUse`, `PostToolUse` and `Stop` exit 0 with no output, and the turn runs as without the plugin. Codex (`exec`): `UserPromptSubmit` and `Stop` complete, and the turn runs.
- `/denrei:on` and `$denrei:on` are blocked at `UserPromptSubmit`, with no request to the model. Claude Code shows the reason; `codex exec` says only that the hook blocked it.
- `claude plugin uninstall denrei@denrei` and `claude plugin marketplace remove denrei` take the plugin out of `plugins/installed_plugins.json`. `codex plugin remove denrei@denrei` and `codex plugin marketplace remove denrei` take `[plugins."denrei@denrei"]` out of `config.toml`, and leave the trust of its hooks (`[hooks.state…]`) there.

### 2026-12-23, Claude Code 2.1.328 to 2.1.353: compaction appends

- Read from existing transcripts only (71 under `~/.claude/projects` with a `compact_boundary` record: 9 of conversations, 62 of subagents; versions 2.1.328, 2.1.346 and 2.1.353): each keeps the records from before its first `compact_boundary`, and each record's `uuid` appears once. Compaction appends a boundary and a summary, and doesn't rewrite the file. No compacted transcript of 2.1.356 was there to read (9 transcripts of it, none compacted).

### 2026-12-23, Claude Code 2.1.357: a conversation open at the Mac

Checked with sessions of our own: a terminal in a pseudo-terminal, and a stream-json process started with `CLAUDE_CODE_ENTRYPOINT=claude-desktop`, as the desktop app starts its own.

- `sessions/<pid>.json` has `entrypoint` (`cli`, `claude-desktop`, `sdk-cli`), `status` (`idle`, `busy`, `waiting`; in a terminal also `shell`, idle while a background command runs), `statusUpdatedAt`, `startedAt` and `procStart` (the start time as `ps -o lstart` gives it, in UTC).
- A stream-json process shows `idle` while a background command or a `Monitor` of its own runs, and `busy` while a background subagent does.
- The transcript has what each tool answered as `toolUseResult`: `backgroundTaskId` (a background command), `taskId` with `timeoutMs` and `persistent` (`Monitor`), `task_id` (`TaskStop`), `id` with `nextFireAt`, `recurring` and `maxAgeMs` (`CronCreate`), `id` alone (`CronDelete`), `scheduledFor` (`ScheduleWakeup`). A task's end is a `<task-notification>` with a `<status>`.
- A process that resumes a conversation takes over its schedules, and writes nothing about it. One that resumes a conversation whose background command didn't end takes a turn of its own at once, to tell the model.
- `SIGTERM` ends a terminal's Claude Code in 0.8 to 0.9 seconds with exit status 143, idle, during a turn, while an approval waits (what waited doesn't run) and with a background command, which ends too. It removes the session record and prints "Resume this session with: claude … --resume <id>". The next `--resume` has what was said, an interrupted turn's prompt included.
- An instruction given with a `uuid` (`{"type": "user", "uuid": …}`) is that record in the transcript. Every `assistant` record's `uuid` is the one of the stream's message, in turns with tools, one interrupted, one Claude Code began itself and `/compact`; so are tool results. Records it adds for the user (`isMeta`, a `<task-notification>`) come with no message.
- Its program is `~/.local/share/claude/versions/<version>` or `…/claude.app/Contents/MacOS/claude`.
- Suspended with Ctrl-Z (`SSTOP`), it goes on after `fg` as before. Its record keeps the status it had.

### 2026-12-24, Codex CLI 0.180.0: a thread another app-server has

Checked with `codex app-server` processes of our own on stdio, one of them the ChatGPT app's own executable (0.180.0-alpha.5), beside the resident app-server:

- The app-server that loads a thread keeps `thread-writer-locks/<thread>.lock` open from `thread/start` or `thread/resume` on, and removes it as it lets go. Killed, it leaves the file; another app-server's `thread/resume` then works, on the same file.
- `thread/read` elsewhere gives its name, directory, rollout, last model and effort, with status `notLoaded`. `thread/turns/list` lists a turn that runs as `interrupted`, `completedAt` null. A thread with no turn yet is `thread not loaded`, and `thread/fork` of it "no rollout found".
- `thread/fork` answers in about 30 ms. The copy's rollout has only a `session_meta` with `history_base` (the original's thread, and a place in its file): what was said is in `thread/turns/list` of the copy, not in its rollout. It has the original's name, approval policy, sandbox, developer instructions and dynamic tools, the configuration's model, and no goal. `beforeTurnId` works during that turn; before the first turn it gives an empty copy. `lastTurnId` takes only a turn that ended, not one left unfinished ("identifies an in-progress turn").
- `thread/delete` of the original is refused while a copy is there ("forked history still references it"). An archived thread is neither resumed nor forked ("is archived").
- `thread/start` with `ephemeral` answers in 20 ms with the approval policy and sandbox of the configuration, and leaves nothing.
- The terminal (0.180.0) opens a thread the app has to read, with "This conversation is open in another app" and the choice to try again (`r`) or fork it (`f`). The app shows the same of a thread the resident app-server has, with 再試行 and チャットを分岐. Neither shares it.
- The ChatGPT app (26.1218.42203) logs each thread it couldn't open, as it shows it (after "Failed to hydrate subagent route") and at each Try Again: `error [electron-message-handler] Failed to resume conversation conversationId=<id> errorMessage="thread <id> already has an active writer"`, in the directory of the day it was started on (UTC). With that line written by hand, the daemon let go of the thread, and the next try, 2.6 seconds after the first, opened it.
- Known gaps of the Codex side (2026-12-24), all of the Mac and a device doing something at the same time: a second End ends what the first one named, also if the Mac gave that subagent a new task between the two while the daemon had no connection; an approval such a subagent asks for right after the connection is back may be answered for its old owner; a device's turn runs with the user's own permission profile although the Mac just ran one read-only.
- What a session that is only read may still miss (2026-12-24): the images written with Open, if iOS ends the app before the Mac answers; a thread's first turn since the app opened it, if the app was killed within 2 seconds of opening it, until the next one; one that ended, with the app quit, in the 2 seconds after the daemon started, or before its thread was archived, until the session is opened again.
- An app-server keeps a thread for 60 seconds after its last client unsubscribed, so the app can take one the daemon let go of only then. With `config: {"thread_unload_delay_secs": 1}`, given as the thread is started or resumed, it was free after 1.1 seconds. On a thread that a client has open the setting is ignored. Given just before letting go (unsubscribe, resume with it, unsubscribe), it works, but the resume loads the thread again and starts its MCP servers anew, so the daemon does it only for a thread that is wanted in the app, or ended. Given from the start, a connection lost for a second would end what runs in the background, so it doesn't do that either.

### 2026-12-24, Codex CLI 0.179.0 and 0.180.0: permission profiles

With a `CODEX_HOME` of its own, a model provider that answers with scripted tool calls, and both versions, which did the same:

- `thread/start`, `thread/resume` and `thread/fork` answer with `activePermissionProfile` (`id`, `extends`): the configuration's `default_permissions`, `:workspace` with nothing configured, and null with `sandbox_mode` or after a turn that named a `sandboxPolicy`. `config/read` with `cwd` gives `default_permissions` and every profile; with `includeLayers`, each layer's own, the strongest first.
- `turn/start`, `thread/settings/update` and `thread/fork` take `permissions: <id>`, and refuse it beside a sandbox ("`permissions` cannot be combined with `sandboxPolicy`"), and an unknown one ("undefined profile"). After another client's `:danger-full-access` with `never`, a turn with `permissions` and `on-request` had the profile's limits again.
- The `sandbox` beside it is what the profile comes to: every place it writes outside the directory is in `writableRoots`, and network, on for any domain, in `networkAccess`. What it denies or only reads inside the directory isn't told. One that writes everywhere is `externalSandbox`, or `workspaceWrite` with `/`.
- A turn with a `sandboxPolicy` in a thread that ran with a profile still couldn't read what that denied, but wrote to a place the profile only reads. A fork with a `sandbox`, and one with a profile of its own, read what was denied.
- A thread resumed in a new process had the profile of its last turn that named one, and the configuration's after a `sandboxPolicy`.
- `thread/settings/updated` comes only when a setting changes, also as a turn starts, and may follow the answer of the `thread/settings/update` that changed it.

### 2026-12-24, Codex CLI 0.180.0: after a turn that failed

- After a turn that failed (the model's API answered with an error), `thread/read` says `systemError`, not `idle`, until the next turn, which starts as ever.

### 2026-12-24, Codex CLI 0.180.0: a thread shared with the ChatGPT app

The ChatGPT app can use the resident app-server, as one more client of the thread. Checked with the daemon and a scripted client that stood in for the app on one app-server (its own `CODEX_HOME`), and by what the app's code sends:

- The app gives a thread tools of its own (`dynamicTools`), a permission profile (`:workspace`, `:read-only`, `:danger-full-access`) or a sandbox with its folder under `$CODEX_HOME/visualizations` as an extra writable place, a reviewer (`guardian_subagent`, which Codex names `auto_review`), and one of the approval policies `on-request`, `never` and `{"granular": …}`.
- A call of such a tool (`item/tool/call`, its `callId` the item's id) is sent to every client of the thread. The first answer counts, an error too: the call then failed, though the app answered later. No `serverRequest/resolved` follows, only the item's `item/completed`. With the app gone, the turn waits for good.
- After a device's turn, the app's tools and its service tier were still the thread's, and the app's next turn ran, naming its settings or none. With none, it has what the device's turn named: the reviewer `user`, the sandbox, the model and the collaboration mode.

### 2026-12-24, Codex CLI 0.179.0 and 0.180.0: whose work a subagent does

With both kinds of collaboration tools (by the model: gpt-5.4 has one, gpt-6.2-sol the other), a scripted model, and two clients:

- `thread/turns/list` of a subagent gives each turn's `rootTurnId`: the turn of the thread whose work it is, a later one for a task given later. A message sent to a subagent at work leaves its turn, and that turn's root, as they were.
- `thread/items/list` with a `turnId` lists what a turn of the thread did with its subagents, also while it runs: `subAgentActivity` (`interacted`, `agentThreadId`), or `collabAgentToolCall` (`sendInput`, `receiverThreadIds`). So does `thread/turns/list` with `itemsView: full`; `summary` has only the messages, the one that opened the turn with its `clientId`.

### 2026-12-24, Claude Code 2.1.357 and Codex CLI 0.180.0: a plugin gone from its marketplace

In a temporary `CLAUDE_CONFIG_DIR` and `CODEX_HOME`, with this repository's URL sent to a local copy (`insteadOf`): denrei's plugins installed, then `plugins/` removed there and both marketplaces emptied (Claude Code's with `"renames": {"denrei": null}` and `"forceRemoveDeletedPlugins": true`), and the marketplaces updated.

- Claude Code: `claude plugin marketplace update denrei` succeeds and the plugin shows as disabled. After the next `claude -p` it is gone from `installed_plugins.json`; `claude plugin uninstall` then says that it isn't installed. `claude plugin validate` passes, with a warning that the marketplace has no plugins.
- Codex: `codex plugin marketplace upgrade denrei` succeeds. `codex plugin list` no longer shows the plugin, but `config.toml` keeps it enabled, the installed copy stays, and `hooks/list` of an app-server still has its hooks. The app-server starts, and starts a thread, with no error. `codex plugin remove denrei@denrei` still removes it.
- Not tried: a model turn, and Codex's own refresh of the marketplace at a start.

### 2026-12-24, the ChatGPT app 26.1218.42203 on the resident app-server

Started with `CODEX_APP_SERVER_WS_URL` ([08](spec/08-setup-and-operations.md#one-codex-for-the-chatgpt-app-too)), beside the resident app-server of Codex 0.180.0. What the app does with the setting was read in its bundle.

- With `ws+unix://localhost<socket>:/rpc` the app logs `Starting app-server connection hostId=local transport=websocket`, then the resident app-server's version, and starts no `app-server` of its own. A `codex exec-server` of its bundle still runs, for its cloud environments; it holds no thread.
- With no host in the address (`ws+unix:///…`) it goes through `socks5h://127.0.0.1:1080`, as for any host but `localhost`, `127.0.0.1` and `[::1]`, and fails to start ("connect ECONNREFUSED 127.0.0.1:1080").
- `CODEX_APP_SERVER_USE_LOCAL_DAEMON=1`, which reads as if it did the same, is taken only when the app has no configuration of its own to add. It adds some at every start.
- A thread the daemon had open was opened in the app (`codex://threads/<id>`) with no refusal, and a turn a device then started reached the app as it ran. A conversation the app had open went on from a device.
- The app gives each of its threads a writable folder, `$CODEX_HOME/visualizations/<year>/<month>/<day>/<thread id>`, which the daemon has to allow.
- Its log had no more errors than on its own app-server. Its browser and computer use weren't tried, nor an update of either side.
