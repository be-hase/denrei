# ADR-0033: What the apps make of the Mac's messages is one core in Rust

- Status: Accepted
- Date: 2026-12-27
- Amends [ADR-0031](0031-an-android-app-on-a-rust-core.md) (the Android app has the sessions)

## Context

Between the connection and the screens, an app has rules of its own: what a session is called, which rows its timeline has, what became of an instruction, which words go back into the composer, what an approval's end means for a tool that was running. The iOS app has them in Swift and the Android app in Kotlin, about as many lines in each. Each rule is written, tested and corrected twice, and a conversation window in the Mac app would share the Swift ones or have them a third time.

The scenarios in `protocol/scenarios` say what both apps must show, step by step, and `scripts/scenarios.py compare` plays random ones in both. So the rules can move to another language with a check for each of them.

## Decision

- The rules are one Rust crate, `denrei-app`. It has no screen, no connection, no clock and no language: the app hands over the Mac's messages, what the user does and the time, and gets back what changed. A text comes as its key in the string catalogs with what fills it, and the app translates it.
- An app keeps a copy of what it was told, in the form its screens need, and changes that copy only as the core says. It has no rule of its own for what the core covers.
- What moves are the rules that have nothing to do with a platform. Screens, notifications, voice, the camera, keys and the lock stay in the apps.
- It moves in steps, Android first, as that app isn't released: the sessions with their timelines, queue, approvals and side chat; then launches, New Session, the settings and the slash commands. The iOS app follows, with both versions compared before the Swift one goes. A conversation window in the Mac app is made on the core.
- There is one core. No rule is added to an app that another app needs too, once its part has moved.

## Alternatives

- **Swift for all of them.** The iOS and Mac apps would share it as it is. On Android, Swift is young, and its runtime and Foundation add to the app; the Android app loads a Rust library already.
- **Kotlin Multiplatform.** It would put a Kotlin runtime in the iOS and Mac apps, beside the Rust library they link already.
- **Two implementations, held together by the scenarios.** What there was. The scenarios find where the apps differ, but every rule is still written twice.
- **A binding generator (UniFFI).** It makes types for each language, and calls for each field. Here one call takes and gives JSON, as the device core does, which costs a few microseconds a message and needs no generated code.

## Consequences

- A change to a rule is made once, in `denrei-app`. Its tests play the scenarios without an app.
- The unit tests of the Android app load the core built for the machine they run on.
- A message is read twice on the way to the screen, once by the core and once, as what changed, by the app.
- Until the iOS app has moved, a change to a rule is made in Swift too, and `scripts/scenarios.py compare` says whether both do the same. (2026-12-27: it is on the core, with what the user is told when a request fails; the words for errors of the connection alone are DenreiKit's, as the connection is. 2026-12-28: they are the core's too, with [ADR-0035](0035-the-iphone-app-on-the-device-core.md).)
- The iOS app links the core in one static library with the internet path (`denrei-ios`): two Rust static libraries in one app clash.
- With both apps on the core, comparing them says little about a rule. A change to one is compared with the app of an earlier commit (`scripts/scenarios.py compare --against`).
