# ADR-0002: A native iOS app as the client

- Status: Accepted, amended by [ADR-0011](0011-official-builds-and-push-gateway.md) and [ADR-0031](0031-an-android-app-on-a-rust-core.md) (an Android app)
- Date: 2026-12-14

## Context

A PWA would avoid the App Store, Xcode and the Apple Developer Program. But much of what remote control needs on a phone is native: notifications you can act on, approval views with the command or the diff, Live Activities and the Dynamic Island, a share extension, the Secure Enclave, on-device speech recognition, the camera and paste, and quick resume after iOS suspends the app.

## Decision

Build a SwiftUI app for iOS and iPadOS 26 or later, with Notification Service and Content extensions, a Share extension, and a Widget extension for Live Activities and a widget ([07-ios-app](../spec/07-ios-app.md#targets)). It is distributed as an official build; owners may also build and sign it themselves ([ADR-0011](0011-official-builds-and-push-gateway.md)).

## Consequences

- The project needs an Apple Developer Program membership (for push, App Groups and extensions), and so does anyone who builds the app themselves. People who install the official build don't.
- No Android or desktop browser client in v1.
- iOS 26 as the minimum allows `SpeechAnalyzer`, current SwiftUI APIs and Live Activity features without fallbacks.
- Protocol and crypto are implemented twice (Rust and Swift), held together by shared test vectors.
