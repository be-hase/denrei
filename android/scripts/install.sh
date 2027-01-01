#!/usr/bin/env bash
# Builds the app from this checkout as a release and installs it on an Android phone over Wi-Fi
# (android/README.md#on-a-phone-over-wi-fi).
#
#   android/scripts/install.sh
#
# The app is the Release build, on the production gateway and with its notifications, but signed with
# this Mac's debug key, so that it takes no release key. It has the id of the published app, which
# Android therefore can't have next to it or put in its place: either is removed before the other.
#
# The phone is on the same network as this Mac, with wireless debugging on, and paired with adb once.
# Emulators and phones on a cable are left alone. With more than one phone, ANDROID_SERIAL names the
# one to use, as `adb devices` does.
#
# The app is updated in place and keeps its data. If Android refuses the update, the script fails:
# it never removes an app.
#
# adb gets a server on a port of its own, 5099 or ANDROID_ADB_SERVER_PORT: one that something else
# started may not be allowed on the local network, and then finds no phone. The script stops the
# server when it ends, unless one was there before.
set -euo pipefail

android=$(cd "$(dirname "$0")/.." && pwd)
root=$(cd "$android/.." && pwd)
export ANDROID_ADB_SERVER_PORT=${ANDROID_ADB_SERVER_PORT:-5099}

fail() { echo "error: $*" >&2; exit 1; }

[[ $# -eq 0 ]] || fail "usage: $0"
sdk=${ANDROID_HOME:-$(sed -n 's/^sdk\.dir=//p' "$android/local.properties" 2>/dev/null || true)}
sdk=${sdk:-$HOME/Library/Android/sdk}
adb=$sdk/platform-tools/adb
[[ -x "$adb" ]] || fail "no adb in $sdk: set ANDROID_HOME"
export ANDROID_HOME=$sdk

# The phones that are ready, one serial a line.
phones() {
  "$adb" devices | awk -F'\t' -v only="${ANDROID_SERIAL:-}" \
    '$2 == "device" && $1 ~ /\._adb-tls-connect\._tcp$/ && (only == "" || $1 == only) { print $1 }'
}

# Looked for before the build, which takes longer. adb connects to a paired phone by itself, a few
# seconds after its server starts.
if ! nc -z 127.0.0.1 "$ANDROID_ADB_SERVER_PORT" 2>/dev/null; then
  trap '"$adb" kill-server >/dev/null 2>&1 || true' EXIT
fi
"$adb" start-server
phone=
for _ in $(seq 20); do
  phone=$(phones)
  [[ -z "$phone" ]] || break
  sleep 1
done
[[ -n "$phone" ]] || fail "no phone found. Turn on its wireless debugging, on the same Wi-Fi as this Mac.
A phone that isn't paired yet: android/README.md says how"
one() {
  [[ "$1" != *$'\n'* ]] || fail "more than one phone: name one in ANDROID_SERIAL
$1"
}
one "$phone"
model=$("$adb" -s "$phone" shell getprop ro.product.model </dev/null | tr -d '\r')

commit=$(git -C "$root" rev-parse --short HEAD)
[[ -z "$(git -C "$root" status --porcelain)" ]] || commit="$commit with changes"
echo "== building $commit for $model"
(cd "$android" && ./gradlew :app:assembleRelease -Pdenrei.sign=debug </dev/null)

# Another phone may have been found since.
one "$(phones)"
echo "== installing on $model"
"$adb" -s "$phone" install -r "$android/app/build/outputs/apk/release/app-release.apk" </dev/null
echo "Installed Denrei ($commit) on $model"
echo "Turn off the phone's wireless debugging until the next time: while it is on, a paired computer can control the phone."
