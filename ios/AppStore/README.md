# The App Store record

What the iOS app's record in App Store Connect says, and how to fill it in. The build itself is made and checked by `ios/scripts/archive.sh` ([08-setup-and-operations](../../docs/spec/08-setup-and-operations.md#the-ios-app)).

## Files

`metadata/` has the texts in the layout that fastlane's `deliver` reads, so they can be pasted by hand or uploaded by a tool:

| File | App Store Connect field | Limit |
| --- | --- | --- |
| `<locale>/name.txt` | Name | 30 characters |
| `<locale>/subtitle.txt` | Subtitle | 30 characters |
| `<locale>/promotional_text.txt` | Promotional Text (changes without a review) | 170 characters |
| `<locale>/description.txt` | Description | 4000 characters |
| `<locale>/release_notes.txt` | What's New in This Version | 4000 characters |
| `<locale>/keywords.txt` | Keywords, separated by commas | 100 bytes (a Japanese character takes 3) |
| `<locale>/support_url.txt`, `marketing_url.txt`, `privacy_url.txt` | Support URL, Marketing URL, Privacy Policy URL | |
| `copyright.txt` | Copyright | |
| `review_information/notes.txt` | App Review Information > Notes | 4000 characters |

The locales are `en-US` (the primary language) and `ja`. The texts follow the website (`site/index.html`, `site/ja/index.html`); a change to what the app does changes both. The keywords leave out the app's name and other companies' trademarks, which the name, subtitle and description already carry or must not.

## The record

| Field | Value |
| --- | --- |
| Platform | iOS (the app also runs on iPad: `TARGETED_DEVICE_FAMILY` 1,2) |
| Name | Denrei Mobile (the Home Screen says Denrei) |
| Primary language | English (U.S.) |
| Bundle ID | `io.github.be-hase.denrei` |
| SKU | `denrei-ios` |
| User access | Full access |
| Primary category | Developer Tools |
| Secondary category | Productivity |
| Content rights | No third-party content: the app shows only what the user's own Mac sends, their own sessions, and fetches content from no service of its own |
| Price | Free, no in-app purchases |
| Availability | Every country or region except France and China mainland. France needs a French encryption declaration ([Export compliance](../../docs/spec/08-setup-and-operations.md#export-compliance)), China mainland an ICP filing number; add either once it exists. Not on Apple silicon Macs, where the app is untried |
| Version release | Manually, after approval |

### Age rating

Every answer is None or No, which gives 4+: no violence, sexual content, profanity, horror, substances, medical content, gambling, contests or loot boxes; no unrestricted web access (the app has no web browser of its own), no user-generated content shared between users, no messaging between users, no advertising, no age assurance. The agent's replies are the user's own sessions on their own Mac.

### App Privacy

Data used to track you: none. Data not linked to you: **Device ID** and **Other Data Types**, each for App Functionality. Why, and how it must match the privacy manifests and the gateway, is in [Privacy](../../docs/spec/08-setup-and-operations.md#privacy). The privacy policy is `site/privacy/`.

### Export compliance

Asked for each build: [Export compliance](../../docs/spec/08-setup-and-operations.md#export-compliance).

### EU trader status

The Digital Services Act asks every developer distributing in the EU whether they are a trader. A trader's address, phone number and email are shown on the App Store in the EU. This is the publisher's decision, made once for the account (Business > Agreements).

## Screenshots

```sh
scripts/build-rtc-xcframework.sh
ios/scripts/app-store-screenshots.sh          # ios/build/app-store/screenshots/<device>/<en|ja>/
```

The script runs the `DenreiScreens` UI tests, which show the app's screens with made-up data, on an iPhone with a 6.3-inch display (1206 × 2622, for the 6.1- and 6.3-inch slot that App Store Connect requires) and an iPad with a 13-inch display (2064 × 2752), in English and Japanese, light, with the status bar at 9:41. App Store Connect scales them for the other displays. It copies the ones to upload into `ios/build/app-store/screenshots/upload/<device>/<en|ja>/`, numbered from 1 in the order below, the same on both:

| # | Screen | Shows |
| --- | --- | --- |
| 1 | `04-session-markdown` | A session's timeline: the agent's reply |
| 2 | `06-approval-command` | An approval in the app |
| 3 | `05-session-tools-diff` | The tools the agent ran, and a diff |
| 4 | `12-many` | The sessions of every Mac, of both agents: what waits for an answer, what runs |
| 5 | `10-launch` | Launching a new session |
| 6 | `02-pairing-words` | Pairing: the six words |

Look at every screenshot before uploading: a banner of the system's own can still come up over a screen.

## App Review

- **Sign-in required:** no. The app has no accounts.
- **Notes:** `metadata/review_information/notes.txt`, which say what the attached video shows. The reviewers can't use the app without a Mac running an agent, so the video shows it in use with a real agent: pairing, starting a session in the app, following it, approvals, the reply and the next instruction. It is recorded in the simulator, next to pictures of Denrei for Mac. The notes' steps start with using Claude Code once in a directory: the app lists only directories where the agent has been used. It goes in the attachment field of App Review Information.
- **Contact:** the publisher's name, phone and email, entered in App Store Connect only.

## Submitting

1. Archive, export and check the build: `ios/scripts/archive.sh` ([The iOS app](../../docs/spec/08-setup-and-operations.md#the-ios-app)).
2. Upload the `.ipa` it checked, with Transporter or `xcrun altool --upload-app`.
3. In TestFlight, answer export compliance, then install the build from TestFlight and try it against the released Denrei for Mac and the production gateway: pairing on the same network and over the internet, connecting over the internet, an approval, and connecting again when the app comes back from the background.
4. Fill in the version from `metadata/`, add the screenshots and the review notes, choose the build, and submit for review.
