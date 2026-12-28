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

For the internet path, give the app your gateways in `android/local.properties`, which isn't committed ([Deploy your gateway](../docs/spec/08-setup-and-operations.md#deploy-your-gateway)):

```properties
denrei.gateway.development=https://…   # debug builds
denrei.gateway.production=https://…    # release builds
```

Without them the app works on the local network only. The gateway must be the one the Mac uses.

## In an emulator

`scripts/android-emulator.py` runs a daemon with fake agents, and pairs the debug app with it. Its header says how.

## Dependencies

`gradle/libs.versions.toml` has the versions, and `app/gradle.lockfile` every library a release ships. After a change:

```sh
./gradlew :app:dependencies --configuration releaseRuntimeClasspath --write-locks
../scripts/third-party-notices.py
```
