# 10. Android app

Related ADRs: [0031](../adr/0031-an-android-app-on-a-rust-core.md), [0033](../adr/0033-one-app-core-in-rust.md), [0007](../adr/0007-on-device-speech.md), [0019](../adr/0019-letting-connections-go-in-the-background.md), [0034](../adr/0034-notifications-when-work-waits-for-the-user.md)

The Android app does what the iOS app does, by the same rules. [07-ios-app](07-ios-app.md) describes the screens, what they say and when, for both; this page has what is Android's own. Where the two differ, this page holds for Android.

It runs on Android 10 (API 29) or later, on phones and tablets, and is built from `android/` ([android/README.md](../../android/README.md)). It is released as an APK on GitHub Releases ([08-setup-and-operations](08-setup-and-operations.md#the-android-app)).

## Parts

| Part | What |
| --- | --- |
| `daemon/crates/denrei-device` | The device core: pairing, finding a Mac, the channels and their resumption, relay requests, unpairing. A Rust library in the app |
| `daemon/crates/denrei-app` | The sessions, in the same library: what a session is called, its timeline and how it is laid out, what became of an instruction, the approval and what its rules say, the composer's text, the slash commands with those its palette lists, the side chat, the launches, New Session's form with its lists of directories and past conversations, the Resume sheet, what runs in the background of a session with a subagent's log, what may be done with a session, what End Sessions lists and says, what the pickers of a model, an effort and a permission mode show, and what the user is told when something asked of a Mac didn't work, from the Mac's messages and what the user does |
| `core/` (Kotlin) | What the device core asks of the platform, and what the app asks of both: keys, the list of Macs, discovery, the network's state, speech |
| `model/` | The Macs, what their sessions, background tasks, launches, New Session and Resume show as `denrei-app` says it, and images. Used on the main thread |
| `ui/` | The screens, in Jetpack Compose |
| `strings/Android.xcstrings` | Texts of this app alone ([Texts](#texts)) |

The app and `denrei-app` talk through `open`, for the sessions of a Mac, and `tell`, with a message of the Mac's, something the user did, or what else the app knows of the Mac: whether it is connected, what it said it takes for each agent, and what a session there runs with when nothing is chosen. `tell` answers with what changed: fields of a session, rows added, replaced or removed, entries of the timeline (a row, a notice with its count, tool calls next to each other, a fold), launches with what of them the app keeps across its restarts, what is written and not sent, which it keeps too (in its preferences), fields of New Session and Resume, and the list of End Sessions. What to ask the Mac for these two forms is an answer of `tell` too: the app sends it, and tells what came of it. For Background Tasks, what changed in the sheet is in the answer to what was done in it. The app makes the same changes in its copy, which the screens show. A question that depends on nothing but what is in it goes to `ask`: what a picker shows, the text of a code of the Mac's ([05-protocol](05-protocol.md#text-codes)), or what the user is told of a refusal or a lost connection, by its code and what was asked. Texts of the app come as their keys in the string catalogs. The app keeps them so and translates them when it shows them, as its language can change while it runs. All of it is JSON, on the main thread, and what can't be read changes nothing.

The app and the device core talk through `create`, and `call` with a command as JSON. The device core calls back with its events, and for what the platform does:

| Asked of the platform | How |
| --- | --- |
| Signing with the device's identity | A P-256 key made in the Android Keystore, which it never leaves |
| The box key, the notification key and the list of Macs | Files in the app's no-backup directory, encrypted with an AES-256-GCM key of the Keystore, each under its own name |
| Finding Macs on the network | `NsdManager` browses `_denrei._tcp`; the core compares the names with the discovery tags of the paired Macs |
| How the network changes | `ConnectivityManager`: the interfaces in use, and whether there is only the cellular network |
| Requests to the gateway | HTTPS by the system's stack |

If the keys or the list of Macs can't be read, the app says so and starts nothing: it never takes an unreadable list for an empty one, nor makes a new identity in place of one that is there.

## Differences from the iOS app

The look is Material's, in the colors of [the iOS app](07-ios-app.md#colors), its grays included (`Theme.kt`); the colors of the user's wallpaper aren't used. A switch that is on has the accent color, and a check mark. Lists look like those of Android's own settings: rows on a rounded fill with a small gap between them, titles of sections in the accent color, a setting's value below its name (in Resume, beside it where there is room), and no arrow on a row that opens something.

- **Navigation.** The three tabs are a bar at the bottom, the Macs to pick from are chips, and **+** of the Sessions tab floats above its list. A session, a launch and a Mac's page open above the tabs, with the system's back; the bar stays under a Mac's page. Back from the Macs or the settings goes to the sessions. New Session, Resume, Side Chat, Background Tasks and a diff in full are pages over them, closed with **✕** or back. A session's row has its actions in a menu, by its **⋮** or by holding the row, in place of swipes.
- **Lock.** Unlocking the app, and confirming an approval, use the device's own: a fingerprint or a face, or the screen lock. The biometric is of the strong class; Android 10 can't be asked for that together with the screen lock, so there it may be a weak one. With **Lock the app** on, the list of recent apps doesn't show what the app showed. While the app is locked, only the lock screen exists: nothing of the sessions is laid out behind it. Once unlocked, the screens are as they were left, New Session and the pairing sheet too, with what was being written in them. A session's new name is there when Rename is opened again. Except for what is kept unsent, it is in memory only.
- **Other apps' windows.** An app may be allowed to draw over others, and could cover an approval to get a tap on **Allow**. While an approval is shown, Android 12 and later hide such windows (`HIDE_OVERLAY_WINDOWS`, a permission that asks the user nothing). On Android 10 and 11, a touch on the approval that comes while another app's window is over it is ignored, and the card says so; the rest of the screen stays in use. Windows of the system, such as the keyboard, stay. An accessibility service can still tap for the user.
- **Voice.** Dictation uses the recognizer on the device (`SpeechRecognizer.createOnDeviceSpeechRecognizer`, Android 12 or later). Where there is none there is no mic button, and the settings say why: audio never goes over the network. The recognizer stops at each pause; the app goes on listening until the user stops. The project's vocabulary is passed on Android 13 or later. Replies are read by the system's text-to-speech. Hands-free sends at the recognizer's own pause, and listens only while a headset is connected.
- **Appearance.** On Android 12 or later the screen shown while the app starts has the appearance chosen in the settings too, and Android keeps it for the app.
- **Code** in replies is colored by the language its block names, with the Highlights library, in the colors of the iOS app. It knows 17 programming languages, among them TypeScript, Python, Swift, Kotlin, Rust, Go and the shell; the rest, JSON, YAML, HTML, CSS and SQL included, stays in one color, and so does a block that names no language or is longer than 8,000 characters. It colors keywords, strings, numbers, comments and annotations, and no names of types or functions. A diff has the colors of its lines, as on iOS.
- **Pickers.** Where Resume lets the settings be chosen, it has a row each for the model, the effort and, if there are any to choose from, the permission mode, as on iOS. **Model and Permissions** of New Session, and a session's **Model and Effort**, are pages with the choices in sight, earlier models behind **Earlier Models**.
- **Images** come from the system's photo picker, which needs no permission, from the camera app, which needs the camera permission because the app has it for the QR scanner, and from the clipboard.
- **Videos** are compressed and played with Google's [Media3](https://github.com/androidx/media), in the app's process: it sends nothing, and what it would tell the system's media metrics is turned off. HDR is turned into SDR. The controls are Material's, over the video after a tap.
- **Files a reply names** open as on iOS, a page in the system's `WebView` under an address that is nowhere on the web (`https://<random>.invalid`), another one each time, so that no page sees what another stored. What a page stored is deleted when it closes, or, if the app ended before that, when the next page opens. There are no cookies. Safe Browsing is off in it, so that the addresses it loads aren't sent to Google.
- **Debug builds** can be told where a Mac is, for an emulator whose network doesn't show it: `scripts/android-emulator.py` tells them where it is.

## Sharing to a session

The app takes text and images from other apps' share sheets. It shows what was shared and the sessions that haven't ended, by Mac, the most recently used first; one that isn't connected has **Try Again**. The chosen session opens with the text and the images in its composer, after what was written there, and the user sends them. Nothing is sent before, and nothing is kept for later.

- A page's title, when the app that shares gives it apart from the link, goes on a line before it.
- All images come, also past what an instruction takes: the user removes some before sending.
- What is shared while the sheet still asks for a session is added to what it has.
- Only what other apps provide is read (`content:` links, none of the app's own files).
- With the app locked, the sheet comes after it is unlocked.

## Widget

**Needs You**, for the Home Screen, shows how many sessions need the user, the name of the first and when the app saw that. It follows the rules of [the iOS widget](07-ios-app.md#widget): only the app updates it, when that changes on a connected Mac; a Mac not connected since keeps what it last showed. What it shows is kept for each Mac, and goes with a Mac that is forgotten. Tapping it opens the app, at the session when only one needs the user.

## In the background

The app keeps no connection in the background and runs no service. Its channels let go of their transports when it leaves the screen, and are resumed when it comes back ([04-transport](04-transport.md)). While it is closed, a Mac reaches the user with a [notification](#notifications).

## Notifications

A Mac notifies this device on the same occasions as [an iPhone](07-ios-app.md#notifications), with the same two switches for all Macs, the same words and the same places: the Settings tab, and a Mac's page for what is about that Mac. They come through Firebase Cloud Messaging (FCM), so they need Google Play services. The app has them in a build with a gateway's notification key and a Firebase project ([android/README.md](../../android/README.md#notifications)).

- **Allowing them.** On Android 13 or later the app shows Android's question once: when it is open and unlocked, there is a Mac that can notify this device, and a switch is on. After a no, the switches' place leads to Android's settings. On earlier versions notifications are on until the user turns them off there. Android lists the two kinds as channels, **When work waits for you** and **When work is finished**, whose sound the user can change. A channel turned off in Android's settings hides its notifications; the Mac still sends them.
- **Registering.** The app registers with FCM only while notifications are allowed and a switch is on and there is a Mac that can send them, and takes that back otherwise. The token is its Firebase installation id. There is no Analytics, and FCM's delivery reports are off.
- **Telling the Mac.** The device core does it: the app gives it the permission and the token (`notifies`), and the core sends each Mac `notify.set` when that, the switches or the hubs change, by the rules of the iOS app. An event `notify` says whether a Mac left the last one unanswered.
- **Showing one.** FCM hands the app data alone, also when it isn't running, and the app shows the text: the core opens the message (`read_notification`). A later one of a session takes the place of the one before, and one that comes after a later one was shown isn't shown. One that comes again is silent. The fixed text shows for a message that doesn't open, for an unknown reason, and for an event older than two days. One from a Mac that isn't paired shows nothing.
- **In the app.** A tap opens the session, behind the app's lock when it is on. A session on the screen has no notifications, and those of a Mac go when it is forgotten.

None come before the first unlock after a restart, or after the app was stopped by force in Android's settings, until it is opened again. Android may hold them back to save power.

## Texts

The app is in English and Japanese. Its texts are the iOS app's string catalogs, read at build time with `android/strings/Android.xcstrings` over them: a text of its own, or its own wording of one of theirs ("this phone" where the other says "this iPhone"). The words are those of [the glossary](../../ios/GLOSSARY.md). A unit test fails for a text in the code, `denrei-app`'s included, that has no Japanese, or whose holes differ.

## Tests

- `android/app/src/test`: unit tests of the models, the texts and the list of Macs, on the JVM, with the Rust library built for the machine they run on.
- `denrei-app` plays the shared scenarios ([protocol/scenarios](../../protocol/scenarios/README.md)) in its own tests.
- The device core is checked against a real daemon without a device: `scripts/device-e2e.py`.
- `scripts/android-emulator.py` runs a daemon with fake agents for the app in an emulator, to try the screens, and with `--notify` notifications too ([08-setup-and-operations](08-setup-and-operations.md#running-the-android-app-in-the-emulator)).
