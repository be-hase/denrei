# ADR-0002: A native iOS app as the client

- Status: Accepted
- Date: 2026-12-14

## Context

A PWA would avoid the App Store, Xcode and the Apple Developer Program. But the parts that make remote control pleasant on a phone are native: notifications you can act on, rich approval views, Live Activities and the Dynamic Island, a share extension, the Secure Enclave, on-device speech recognition, the camera and paste, and quick resume after iOS suspends the app.

## Decision

Build a SwiftUI app for iOS and iPadOS 26 or later, with Notification Service and Content extensions, a Share extension and a Widget extension for Live Activities. The owner builds and signs it with their own Apple Developer account.

## Consequences

- An Apple Developer Program membership is required (for push, App Groups and extensions).
- No Android or desktop browser client in v1.
- iOS 26 as the minimum allows `SpeechAnalyzer`, current SwiftUI APIs and Live Activity features without fallbacks.
- Protocol and crypto are implemented twice (Rust and Swift), held together by shared test vectors.
