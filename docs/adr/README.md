# Architecture decision records

Each record states a decision, its context and its consequences, with the date it was made. A record that a later one changes says so in its status line, and the later one names it.

| ADR | Title | Status |
| --- | --- | --- |
| [0001](0001-attach-via-hooks.md) | Attach to agents through plugin hooks; don't run agents | Superseded by [0025](0025-no-agent-plugins.md) |
| [0002](0002-native-ios-app.md) | A native iOS app as the client | Accepted, amended by [0011](0011-official-builds-and-push-gateway.md) and [0031](0031-an-android-app-on-a-rust-core.md) |
| [0003](0003-rust-host.md) | Rust for the daemon and the hook client | Accepted, amended by [0010](0010-mac-app-runs-the-daemon.md), [0012](0012-webrtc-with-str0m.md) and [0025](0025-no-agent-plugins.md) |
| [0004](0004-relay-first-transport.md) | Relay first, WebRTC as an upgrade | Superseded by [0009](0009-direct-connections-only.md) and [0011](0011-official-builds-and-push-gateway.md) |
| [0005](0005-p256-identities-and-e2e.md) | P-256 identities and an end-to-end channel | Accepted |
| [0006](0006-attachments-as-files.md) | Images reach the agent as files referenced by path | Accepted, amended for Codex ([Q3](../open-questions.md#q3-codex-delivery-path)) and by [0025](0025-no-agent-plugins.md) |
| [0007](0007-on-device-speech.md) | On-device speech recognition | Accepted |
| [0008](0008-minimal-live-activity-content.md) | Minimal plaintext in Live Activities | Superseded by [0017](0017-signaling-through-a-relay.md) |
| [0009](0009-direct-connections-only.md) | Direct connections only, with signaling through push notifications | Accepted, amended by [0017](0017-signaling-through-a-relay.md) and [0018](0018-reaching-a-mac-through-another-mac.md) |
| [0010](0010-mac-app-runs-the-daemon.md) | A Mac app that runs the daemon | Accepted |
| [0011](0011-official-builds-and-push-gateway.md) | Official builds and a push gateway that carries no content | Accepted, amended by [0017](0017-signaling-through-a-relay.md) and [0034](0034-notifications-when-work-waits-for-the-user.md) |
| [0012](0012-webrtc-with-str0m.md) | WebRTC with str0m on both sides, behind one Rust crate | Accepted, amended by [0035](0035-the-iphone-app-on-the-device-core.md) |
| [0013](0013-mac-distribution.md) | Distributing denrei for Mac outside the App Store, with in-app updates | Accepted |
| [0014](0014-staying-connected-in-the-background.md) | Staying connected in the background with a continued processing task | Superseded by [0019](0019-letting-connections-go-in-the-background.md) |
| [0015](0015-local-network-only.md) | A local network only mode for a Mac | Accepted, amended by [0017](0017-signaling-through-a-relay.md), [0018](0018-reaching-a-mac-through-another-mac.md) and [0034](0034-notifications-when-work-waits-for-the-user.md) |
| [0016](0016-approvals-wait-until-the-user-is-at-the-mac.md) | Approvals of PC-started turns wait until the user is at the Mac | Superseded by [0025](0025-no-agent-plugins.md) |
| [0017](0017-signaling-through-a-relay.md) | Signaling through a relay the Mac stays connected to, and no push notifications | Accepted, amended by [0034](0034-notifications-when-work-waits-for-the-user.md) |
| [0018](0018-reaching-a-mac-through-another-mac.md) | Reaching a local-only Mac through another Mac on its network | Accepted, amended by [0034](0034-notifications-when-work-waits-for-the-user.md) |
| [0019](0019-letting-connections-go-in-the-background.md) | Letting connections go in the background | Accepted, amended by [0038](0038-one-list-for-every-mac.md) |
| [0020](0020-waking-launched-claude-sessions.md) | Waking launched Claude sessions by restarting them, for an instruction | Superseded by [0024](0024-the-daemon-runs-device-sessions.md) |
| [0021](0021-slash-commands-from-a-device.md) | Slash commands from a device: the model runs custom ones, the daemon runs built-ins | Accepted, amended on 2026-12-21, by [0024](0024-the-daemon-runs-device-sessions.md), by [0025](0025-no-agent-plugins.md) and by [0026](0026-side-chats.md) |
| [0022](0022-codex-permission-modes.md) | Codex permission modes in Claude Code's names, and never full access | Accepted, amended by [0024](0024-the-daemon-runs-device-sessions.md) and [0025](0025-no-agent-plugins.md) |
| [0023](0023-resuming-conversations-from-a-device.md) | Resuming conversations from a device, as launches of the same session | Accepted, amended by [0024](0024-the-daemon-runs-device-sessions.md) |
| [0024](0024-the-daemon-runs-device-sessions.md) | The daemon runs the sessions a device starts or resumes | Accepted, amended by [0025](0025-no-agent-plugins.md), [0027](0027-going-on-with-what-the-mac-has-open.md) and [0028](0028-going-on-in-a-copy.md) |
| [0025](0025-no-agent-plugins.md) | No agent plugins: denrei follows only the conversations it runs | Accepted, amended by [0027](0027-going-on-with-what-the-mac-has-open.md) |
| [0026](0026-side-chats.md) | Side chats use what the agents have for them, and never the conversation | Accepted |
| [0027](0027-going-on-with-what-the-mac-has-open.md) | Going on from a device with a conversation the Mac has open | Accepted |
| [0028](0028-going-on-in-a-copy.md) | Going on in a copy of a Codex conversation another app has open | Accepted, added to by [0029](0029-giving-codex-back-to-the-app.md) |
| [0029](0029-giving-codex-back-to-the-app.md) | Giving a Codex conversation back to the ChatGPT app | Accepted |
| [0030](0030-default-is-the-terminals-mode.md) | With no permission mode chosen, Claude Code runs in the terminal's | Accepted |
| [0031](0031-an-android-app-on-a-rust-core.md) | A native Android app, on a device core in Rust | Accepted, amended by [0033](0033-one-app-core-in-rust.md) and [0035](0035-the-iphone-app-on-the-device-core.md) |
| [0032](0032-opening-what-a-reply-names.md) | Opening the pages and images that a reply names | Accepted |
| [0033](0033-one-app-core-in-rust.md) | What the apps make of the Mac's messages is one core in Rust | Accepted |
| [0034](0034-notifications-when-work-waits-for-the-user.md) | Notifications when work waits for the user | Accepted, amended by [0039](0039-one-choice-of-notifications.md) |
| [0035](0035-the-iphone-app-on-the-device-core.md) | The iPhone app connects through the device core in Rust | Accepted |
| [0036](0036-the-android-app-comes-from-github.md) | The Android app comes from GitHub Releases first | Accepted |
| [0037](0037-stills-of-videos-from-our-own-program.md) | Stills of videos come from a small program of our own | Accepted |
| [0038](0038-one-list-for-every-mac.md) | One list for every Mac, each connected to by itself | Accepted |
| [0039](0039-one-choice-of-notifications.md) | One choice of notifications for all Macs | Accepted |
