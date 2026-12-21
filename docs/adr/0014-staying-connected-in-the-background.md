# ADR-0014: Staying connected in the background with a continued processing task

- Status: Superseded by [ADR-0019](0019-letting-connections-go-in-the-background.md)
- Date: 2026-12-20

## Context

The iOS app lets every channel's transport go when it leaves the foreground, and resumes the channel when it comes back ([04-transport](../spec/04-transport.md#connection-lifecycle-device)). Over the local network that costs little. Over the internet it costs a new attempt each time: an offer by push to the Mac app, an answer by push back, then ICE. APNs can hold a push to the Mac app for minutes ([Q14](../open-questions.md#q14-push-delivery-for-signaling)), so a user who sends an instruction, switches apps and comes back may wait that long again.

What the user wants is to ask for a connection, leave the app while it is made, and find the Mac still connected when they come back.

iOS suspends an app soon after it leaves the foreground, and its sockets with it. The ways to keep running are narrow:

- `beginBackgroundTask` gives about 30 s, which the app already uses to send the outbox.
- Background modes for audio, location, VoIP (PushKit with CallKit) and others are for those uses: the app does none of them, and App Review rejects an app that uses one for something else.
- A background `URLSession` runs HTTP transfers out of process. It can't hold a WebRTC data channel or a TCP channel of the app's own.
- A `BGContinuedProcessingTask` (iOS 26) continues work the user started in the foreground, for as long as iOS allows, while the system shows its progress and lets the user stop it.

## Decision

- **A continued processing task keeps the app running** while the user keeps Macs connected. Opening a Mac (with one paired Mac, opening the app opens it), or tapping **Connect** on it, is the user's request to connect to it, and the connection is the work the task continues. The app holds one task for all such Macs, and ends it when none is kept ([07-ios-app](../spec/07-ios-app.md#lifecycle)).
- **The user decides which Macs stay connected.** Each Mac has **Connect** and **Close Connection**. A Mac stays connected, in the foreground and in the background, from the user opening it or tapping **Connect** until they tap **Close Connection**. The app still doesn't connect on its own to Macs the user hasn't opened.
- **iOS's text stays as submitted.** iOS shows the task's banner again when its text changes, so the task says "Keeping your Macs connected" and doesn't follow each Mac's state. The app posts a local notification when a kept Mac connects in the background.
- **When the task ends**, because iOS or the user stopped it, the app lets the connections go as it does on going to the background, and doesn't ask for another until the user opens or connects to a Mac.

## Consequences

- A Mac reached over the internet costs an attempt when its connection is lost (a network change it can't follow, a failure), not one per visit to the app. Waiting for it can happen outside the app.
- iOS shows a banner at the top of the screen while the app is in the background with Macs kept. The app can't make it smaller; the user can swipe it into the Dynamic Island. Its presence tells the user the app is still running.
- A kept channel holds its keepalives in the background (every 20 s, and ICE consent checks on the internet path). On a cellular network that keeps the radio from its lowest power state between them. The cost hasn't been measured.
- The task's intended use is finite work the user started. Whether App Review accepts it for a connection that runs until the user closes it is open: builds outside the App Store (ad hoc) aren't affected. If it is refused, the app falls back to letting transports go in the background, as before this record.
