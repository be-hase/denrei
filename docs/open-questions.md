# Open questions

When a question is resolved, put the conclusion into the spec (and an ADR when it is a decision), and set the status to Resolved with the date and the versions that were checked.

| # | Question | Impact | How to check | Status |
| --- | --- | --- | --- | --- |
| Q1 | Should sessions be mirrored (read-only) to devices even without rc on, so that "rc on" only controls whether the `Stop` hook waits? | Convenience vs. how much leaves the Mac by default | Decide after M3 from actual use. **2026-12-14 (resolved)**: No. Only sessions that are rc on (or launched from a device) appear on devices, like the official remote control. Nothing leaves the Mac for other sessions | Resolved |
| Q2 | Can a device turn on rc for a PC session at all? An idle session has no waiting hook, so an instruction can't be delivered until the next turn ends. Claude Code channels would solve this | Scope of "continue on the phone" | Check whether Claude Code channels are available in the target environments; check what `codex queue` can do for idle Codex threads. **2026-12-14 (resolved)**: Not supported. rc on is done only at the PC. Starting *new* sessions from a device stays in scope ([02-agent-adapters](spec/02-agent-adapters.md#launching-sessions-from-a-device)) | Resolved |
| Q3 | Codex delivery path: `Stop` hook feedback (models may treat it as data, not as a user turn), or `codex queue --thread … --resume` with the real text while the thread is idle on the resident app-server. Can `localImage` / `--image` be used for attachments on that path? | Whether instructions from the phone are acted on reliably by Codex | Real models, M4. **2026-12-14**: both paths are acceptable for the owner's environment; choose by reliability (does the model act on the instruction, does it show as a user turn in the TUI and the desktop app) | Open |
| Q4 | Does Claude Code ask for permission when `Read` reads a file outside the project, and does a `PreToolUse` `allow` for exactly that path skip the prompt in all permission modes? Does Codex `view_image` need approval outside the workspace? | Attachments without prompts | Real builds, M7 | Open |
| Q5 | Is reading the transcript (Claude JSONL, Codex rollout) incrementally for intermediate assistant text reliable enough? Are there hooks that carry this text directly? | Quality of the live timeline | Real builds, M1 / M4 | Open |
| Q6 | Behavior of very long `Stop` waits (days) across Mac sleep, for both agents | Weekend use | Observe in daily use | Open |
| Q7 | WebRTC libraries: `webrtc-rs` vs `str0m` on the host; the Google WebRTC framework vs a hidden `WKWebView` running `RTCPeerConnection` on iOS | M9 effort, binary size, reliability | Prototype both on the host; measure app size | Open |
| Q8 | Linux host support: which macOS-specific parts (launchd, paths, `getpeereid`, Keychain) need alternatives | Future scope | — | Open |
| Q9 | Markdown rendering library on iOS (a third-party renderer vs a small in-house one) | M3 | Prototype with real replies (tables, long code blocks) | **2026-12-14 (resolved)**: in-house. A small block parser (headings, lists, tasks, quotes, code, tables, rules) with inline styles from `AttributedString`; no dependency. Revisit if real replies render badly | Resolved |
| Q10 | How much do contextual strings improve `SpeechTranscriber` on mixed Japanese and code terms? Is `DictationTranscriber` better for short commands? | Voice input quality | Small benchmark with recorded prompts, M7 | Open |
| Q11 | Review of the handshake, the record layer, resumption and sealed messages. Could the channel use a standard protocol instead (Noise with P-256 is non-standard; TLS 1.3 with raw public keys is heavy)? | Security of 1.0 | External or self review with test vectors, M10 | Open |
| Q12 | Live Activity update budget: how many priority-5 and priority-10 updates per hour are delivered in practice, and does push-to-start work reliably for this use | Live Activity design | Measure, M8 | Open |
| Q13 | Can the Notification Service Extension use a key stored in the Secure Enclave for HPKE, so the device box key can also live there? | Key protection | Test on a device, M5 | Open |
| Q14 | Durable Object WebSocket limits in practice: message size, hibernation wake-up latency for an idle host connection, cost of a long-lived connection | Relay design | Measure, M2 | Open |

## Checked behavior

Hook behavior the implementation relies on, checked against real builds.

| Date | Version | Checked |
| --- | --- | --- |
| 2026-12-14 | Claude Code 2.1.346 | Hook inputs carry `session_id`, `transcript_path`, `cwd`, `prompt_id`, `permission_mode` and `hook_event_name`. `PreToolUse` has `tool_use_id`; `PermissionRequest` has none, but has `permission_suggestions`. `Stop` has `stop_hook_active` and `last_assistant_message`. With `claude -p`, `UserPromptSubmit` for a plugin command arrives before `UserPromptExpansion`, with the same `prompt_id`. A `Stop` hook returning `decision: "block"` with a `reason` continues the conversation with that text, and the next `Stop` has `stop_hook_active: true`. A `PermissionRequest` answer with `behavior: "allow"` runs the tool. A `PreToolUse` deny with the stop message makes Claude report and end the turn |
| 2026-12-14 | Claude Code 2.1.346 | End to end with the M1 daemon and plugin (`claude -p "/rca:on"`): rc on, the `Stop` wait, delivering an instruction, mirroring tool calls and the final reply, an approval allowed from the client (linked to its `tool_use_id`), a stop from the client, and rc off releasing the wait |
