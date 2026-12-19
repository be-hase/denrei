#!/usr/bin/env bash
# Takes the App Store screenshots: runs the DenreiScreens UI tests (made-up data, Debug build)
# on an iPhone with a 6.9-inch display and an iPad with a 13-inch display, in English and
# Japanese, light, with a clean status bar.
#
#   ios/scripts/app-store-screenshots.sh [output directory]   # default: ios/build/app-store/screenshots
#
# Each device and language gets a folder, <output>/<device>/<en|ja>/, with every screen the
# tests take, and <output>/upload/<device>/<en|ja>/ the ones that go to App Store Connect,
# numbered in their order (ios/AppStore/README.md). It exits 1 when a screen failed, after taking the rest. Needs ios/build/DenreiRtc.xcframework (scripts/build-rtc-xcframework.sh) and the
# simulators below (Xcode > Settings > Components); DENREI_SCREENSHOT_IPHONE and
# DENREI_SCREENSHOT_IPAD name others, or skip that device when empty. It changes the
# simulators' language and appearance. Look at the screenshots before uploading them: a
# banner of the system's own can still come up over a screen.
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
out=${1:-$root/ios/build/app-store/screenshots}
mkdir -p "$out"; out=$(cd "$out" && pwd)
iphone=${DENREI_SCREENSHOT_IPHONE-iPhone 17 Pro Max}
ipad=${DENREI_SCREENSHOT_IPAD-iPad Pro 13-inch (M4)}
failed=0
dd=$root/ios/build/dd-screens

[[ -d $root/ios/build/DenreiRtc.xcframework ]] || { echo "build denrei-rtc first: scripts/build-rtc-xcframework.sh" >&2; exit 1; }

udid() {
  xcrun simctl list devices available -j | python3 -c '
import json, sys
name = sys.argv[1]
for devices in json.load(sys.stdin)["devices"].values():
    for d in devices:
        if d["name"] == name:
            print(d["udid"]); sys.exit(0)
sys.exit("no available simulator named " + name)' "$1"
}

cd "$root/ios"
xcodegen generate --quiet
xcodebuild build-for-testing -quiet -project Denrei.xcodeproj -scheme DenreiScreens \
  -destination 'generic/platform=iOS Simulator' -derivedDataPath "$dd" ARCHS=arm64 CODE_SIGN_IDENTITY=-

for device in "$iphone" "$ipad"; do
  [[ -n $device ]] || continue
  id=$(udid "$device")
  for lang in en ja; do
    locale=$([[ $lang == ja ]] && echo ja_JP || echo en_US)
    dir=$out/${device// /-}/$lang
    rm -rf "$dir" "$dir.xcresult"; mkdir -p "$dir"
    xcrun simctl shutdown "$id" 2>/dev/null || true
    xcrun simctl boot "$id"
    # The Live Activity and the notification are drawn by the system, in its own language.
    xcrun simctl spawn "$id" defaults write -g AppleLanguages -array "$lang"
    xcrun simctl spawn "$id" defaults write -g AppleLocale -string "$locale"
    xcrun simctl shutdown "$id"
    xcrun simctl boot "$id"
    xcrun simctl bootstatus "$id" >/dev/null
    xcrun simctl ui "$id" appearance light
    xcrun simctl status_bar "$id" override --time 9:41 --dataNetwork wifi --wifiMode active --wifiBars 3 \
      --cellularMode active --cellularBars 4 --batteryState charged --batteryLevel 100 --operatorName ""
    # The system shows its own banners for a while after a boot (such as Apple Intelligence's):
    # let them pass before the first screen.
    sleep "${DENREI_SCREENSHOT_SETTLE:-90}"
    echo "== $device, $lang"
    TEST_RUNNER_DENREI_SHOTS=$dir TEST_RUNNER_DENREI_LOOK=$lang-light \
      xcodebuild test-without-building -quiet -project Denrei.xcodeproj -scheme DenreiScreens \
        -destination "id=$id" -derivedDataPath "$dd" -resultBundlePath "$dir.xcresult" \
      || { echo "some screens failed on $device ($lang): see $dir.xcresult" >&2; failed=1; }
    xcrun simctl status_bar "$id" clear
  done
  xcrun simctl shutdown "$id"
done
# The ones to upload, in order (ios/AppStore/README.md). On iPad only the app's own screens:
# the system keeps its own notifications there between runs.
pick() {
  local device=$1; shift
  [[ -n $device ]] || return 0
  for lang in en ja; do
    local from=$out/${device// /-}/$lang to=$out/upload/${device// /-}/$lang i=1
    rm -rf "$to"; mkdir -p "$to"
    for name in "$@"; do
      cp "$from/$lang-light-$name.png" "$to/$i-$name.png" || failed=1
      i=$((i + 1))
    done
  done
}
rm -rf "$out/upload"
pick "$iphone" 04-session-markdown 06-approval-command 17-notification-expanded 05-session-tools-diff \
  15-live-activity-lock-screen 10-launch 02-pairing-words
pick "$ipad" 04-session-markdown 06-approval-command 05-session-tools-diff 10-launch 02-pairing-words
echo "screenshots in $out, the ones to upload in $out/upload"
exit $failed
