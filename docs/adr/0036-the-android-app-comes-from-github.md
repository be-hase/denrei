# ADR-0036: The Android app comes from GitHub Releases first

- Status: Accepted
- Date: 2026-12-28

## Context

The Android app needs a way to its users. Google Play asks a developer with a personal account made after November 2023 for a closed test before anything is public: at least 12 testers who stay in it for 14 days without a break. Denrei has no such group yet. Android also installs an app from a file, once the user allows the browser or file manager to do so.

## Decision

- The app is an APK on the repository's GitHub Releases, where the Mac app is too, under tags of its own (`android-v<version>`).
- It is signed with a key of our own, and the certificate's SHA-256 is in the repository. The same key can be given to Google Play later, so that an app from either place can update the other.
- Google Play stays open: the people who use the APK can be the testers it asks for.

## Alternatives

- **Google Play from the start.** It updates apps by itself and users know it, but the test comes first.
- **F-Droid.** It builds apps itself and takes none with Firebase's library, which notifications need ([ADR-0034](0034-notifications-when-work-waits-for-the-user.md)).
- **An updater in the app.** It would need the permission to install apps, in an app that controls a Mac. A user who wants updates can point an app such as Obtainium at the releases.

## Consequences

- Users allow an installation from outside a store, and Android warns them about it.
- Nobody is told of a new version, a security fix included.
- Google plans to have Android install only apps of developers who registered with it, from stores or not. Denrei then has to register its name and key.
- A lost signing key can't be replaced ([08-setup-and-operations](../spec/08-setup-and-operations.md#the-android-signing-key)).
