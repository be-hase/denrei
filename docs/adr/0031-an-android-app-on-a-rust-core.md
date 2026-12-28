# ADR-0031: A native Android app, on a device core in Rust

- Status: Accepted, amended by [ADR-0033](0033-one-app-core-in-rust.md) and [ADR-0035](0035-the-iphone-app-on-the-device-core.md) (the iPhone app is on the device core too)
- Date: 2026-12-26
- Amends [ADR-0002](0002-native-ios-app.md) (no Android client)

## Context

The iOS app is the only client. Much of what a phone adds to remote control is native on Android too: hardware-backed keys, on-device speech, the camera, the share sheet, a widget, and quick resume after the system freezes the app.

The device side of the protocol is the hard part of a client: the handshake and the record layer, resumption, choosing between the paths, signaling, pairing and unpairing. In Swift it is about as large as the daemon's side of it, and each rule was tested against the daemon more than once.

## Decision

- The Android app is native: Kotlin and Jetpack Compose, for Android 10 (API 29) or later, in `android/`.
- The device side of the protocol is a Rust crate, `denrei-device`, on `denrei-proto` and `denrei-rtc`. The app loads it as a library and talks to it in JSON over two JNI functions. It keeps the paired Macs' connections; the app has the sessions, the screens and what is stored.
- The platform does what only it can: the signing key stays in the Android Keystore and signs through a callback, the system's service discovery finds Macs, and the system's HTTP stack reaches the gateway.
- The iOS app keeps its Swift implementation. The shared vectors and the end-to-end checks hold the two together.

## Alternatives

- **The protocol a third time, in Kotlin.** Another implementation of the most delicate code, which could be tested against a daemon only on a device or an emulator. The Rust core runs on the Mac against a real daemon (`scripts/device-e2e.py`).
- **Kotlin Multiplatform, Flutter or React Native, for both apps.** A rewrite of an app that works, and its native parts (the Keystore, speech, widgets, sharing) would still be written per platform.
- **The iOS app on the Rust core too.** Possible later. It gains nothing for users now, and risks what works.

## Consequences

- Building the Android app needs the Android SDK and NDK, and the Rust targets for Android.
- A change to the session lifecycle on the device side changes DenreiKit and `denrei-device`.
