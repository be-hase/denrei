# Denrei for Android

The Android app: Kotlin and Jetpack Compose, on the Rust cores [`denrei-device`](../daemon/crates/denrei-device), which connects to the Macs, and [`denrei-app`](../daemon/crates/denrei-app), which has the sessions. [docs/spec/10-android-app.md](../docs/spec/10-android-app.md) describes it.

## Building

It needs:

- JDK 21 (`mise install`)
- The Android SDK with the platform and the NDK that [`app/build.gradle.kts`](app/build.gradle.kts) names (`compileSdk`, `ndkVersion`). Say where it is in `ANDROID_HOME`, or as `sdk.dir` in `local.properties`
- The Rust targets: `rustup target add aarch64-linux-android x86_64-linux-android`

```sh
cd android
./gradlew :app:installDebug          # builds the core too, and installs the app on the connected device
./gradlew :app:testDebugUnitTest     # the unit tests, with the core built for this machine; the first run downloads Android for Robolectric
./gradlew :app:assembleRelease       # both ABIs, minified and unsigned
```

[Releasing](../docs/spec/08-setup-and-operations.md#the-android-app) says how a release is signed and published.

For the internet path, give the app your gateways in `android/local.properties`, which isn't committed ([Deploy your gateway](../docs/spec/08-setup-and-operations.md#deploy-your-gateway)):

```properties
denrei.gateway.development=https://…   # debug builds
denrei.gateway.production=https://…    # release builds
```

Without them the app works on the local network only. The gateway must be the one the Mac uses.

### Notifications

They need a gateway that sends through FCM ([gateway/README.md](../gateway/README.md)) and a Firebase project with an Android app in it for each build: `dev.hsbrysk.denrei.debug` for debug builds, or your own ids. Give the app the gateway's public notification key and the `google-services.json` of the project, which isn't committed either:

```properties
denrei.notify.development=…                          # debug builds
denrei.firebase.development=google-services.json     # a path from android/
denrei.notify.production=…                           # release builds
denrei.firebase.production=google-services-release.json
```

Without both, the build has no notifications.

### On a phone over Wi-Fi

```sh
android/scripts/install.sh      # from the repository root
```

It builds the app from this checkout as a release and updates it on the phone, with nothing to do there. The app uses the production gateway and gets its notifications (the `production` values of `local.properties`). It is signed with the Mac's debug key, so it takes no release key; Android accepts it only where the published app isn't installed, which has the same id, and the other way round. The debug app has an id, and so pairings, of its own. The Mac is awake and on the same Wi-Fi as the phone, whose **Wireless debugging** (in **Developer options**) is on. The app keeps its data. When Android refuses the update, the script fails and removes nothing.

Pair the phone with adb once: tap **Pair device with pairing code** in **Wireless debugging**, and give the SDK's adb the address and the code it shows.

```sh
ANDROID_ADB_SERVER_PORT=5099 <sdk>/platform-tools/adb pair <address>:<port>
```

Turn **Wireless debugging** off when nothing is being installed: while it is on, a computer paired with the phone can control it. The script stops the adb server it started, and leaves one that was running before.

## In an emulator

`scripts/android-emulator.py` runs a daemon with fake agents, and pairs the debug app with it. Its header says how.

## Dependencies

`gradle/libs.versions.toml` has the versions, and `app/gradle.lockfile` every library a release ships. After a change:

```sh
./gradlew :app:dependencies --configuration releaseRuntimeClasspath --write-locks
../scripts/third-party-notices.py
```
