# ADR-0013: Distributing denrei for Mac outside the App Store, with in-app updates

- Status: Accepted
- Date: 2026-12-19

## Context

denrei for Mac runs the `denrei` daemon as its child process ([ADR-0010](0010-mac-app-runs-the-daemon.md)). The daemon reads and writes the user's own files: the agents' configuration and history in `~/.claude` and `~/.codex`, the transcripts it mirrors, the project directories where it starts the agents for launches, its own data in `~/Library/Application Support/denrei` and its configuration in `~/.config/denrei`. It installs a command-line tool into `~/.local/bin`, and it runs `claude` and `codex`, which run whatever the user's sessions run.

The Mac App Store requires the App Sandbox. A sandboxed app, and every process it starts, is confined to its container and to files the user picks in an open panel. That rules out reading `~/.claude`, starting the agents in their projects, and running the daemon as it is.

Outside the App Store, the app must reach users some other way, and it must keep itself up to date: the daemon, the CLI and the protocol revision ship inside it, and an old app eventually stops working with a newer iPhone app ([05-protocol](../spec/05-protocol.md#versions-and-compatibility)).

## Decision

- **Developer ID.** The app is signed with Developer ID, with the hardened runtime, and notarized, as [ADR-0010](0010-mac-app-runs-the-daemon.md) states. It isn't sandboxed.
- **GitHub Releases.** Each release is a zip of the notarized, stapled app, attached to the release `v<version>` of the repository. The zip is the only artifact: the same file is the download, the update and what the Homebrew cask installs.
- **Sparkle 2 for in-app updates.** The app checks an appcast once a day, without asking first, and from its menu (**Check for Updates…**). The appcast is `https://denrei.hsbrysk.dev/appcast.xml`, on the project's website (GitHub Pages), and its items point at the zips on GitHub Releases.
  - Each update is signed with the project's EdDSA (Ed25519) key, and the app holds the public key. The app installs an update only if its signature verifies with that key, or if the new app is signed with Developer ID by the same team. The second way lets a release replace a lost or leaked key; for a zip it needs the check after extraction, so the app doesn't require the signature before extraction, nor a signed appcast.
  - No system profile is sent, and Sparkle's XPC services, which only sandboxed apps use, are left out of the app.
  - Only builds given an appcast and a key at build time have an updater. A self-built app has none unless its builder sets up their own.
- **A Homebrew cask** in the tap `be-hase/homebrew-tap`: `brew install --cask be-hase/tap/denrei`. It installs the same zip, checks its SHA-256, and declares `auto_updates true`: the app updates itself, and `brew upgrade` replaces it only when it is older than the cask.
- **One script publishes a release** (`mac/scripts/publish.sh`): it checks the zip (signature, notarization, stapled ticket, version and build number), signs it, checks that the previous release's apps accept it, creates the GitHub release, adds the item to the appcast, and writes the cask. Build numbers only grow.

## Consequences

- The app can do what denrei needs: run the daemon, read the agents' files and start them, as the user.
- Installing needs no App Store account and no developer account: a download from GitHub, or one Homebrew command.
- Updates reach users within a day of a release, without Homebrew or the App Store. The app replaces itself as a whole: the daemon and the CLI inside it are always the new version, and the app restarts its daemon as at every start.
- The project keeps one more secret, the EdDSA private key, beside the Developer ID certificate. Neither the website nor the GitHub account alone can make the app install code: they can withhold updates, but an update the app accepts needs the key or the team's Developer ID identity ([06-security](../spec/06-security.md#updates-of-denrei-for-mac)). Either one can replace the other: a lost key is replaced by a release from the same team, and no release changes both.
- Users can see what an update check sends: the app fetches the appcast from the website and the zip from GitHub, which see the Mac's IP address, the app's version in the User-Agent and the preferred languages. The privacy policy says so.
- The appcast is a file in the repository, and goes live when the website is deployed: a release is published by pushing it.
- Sparkle is the one third-party Swift package the app ships, pinned to one release; its license is in the app's third-party notices.
