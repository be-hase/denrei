#!/usr/bin/env bash
# Builds, signs and checks the Android app that a release ships
# (docs/spec/08-setup-and-operations.md#the-android-app).
#
#   android/scripts/release.sh                  # android/build/release/denrei-android-<version>.apk
#   android/scripts/release.sh --unsigned       # builds and checks all but the signature, with no key
#   android/scripts/release.sh --verify <apk>   # the checks alone
#
# The signing key, a PKCS#12 or JKS file, and its password, each one way or the other:
#   DENREI_ANDROID_KEY_FILE          the file
#   DENREI_ANDROID_KEY_COMMAND       a command that prints it, such as a password manager's CLI;
#                                    kept in a private temporary directory while signing
#   DENREI_ANDROID_PASSWORD_FILE     a file with the password
#   DENREI_ANDROID_PASSWORD_COMMAND  a command that prints it
# The app must be signed with the certificate whose SHA-256 is in android/release-certificate.sha256:
# Android updates an installed app only with one signed by the same key. For your own build, name
# another in DENREI_ANDROID_CERTIFICATE.
#
# android/local.properties gives the build its gateway, notification key and Firebase project (the
# `production` values, android/README.md). Without one of them the script refuses.
set -euo pipefail
umask 077

android=$(cd "$(dirname "$0")/.." && pwd)
root=$(cd "$android/.." && pwd)
package=${DENREI_ANDROID_PACKAGE:-dev.hsbrysk.denrei}
certificate=${DENREI_ANDROID_CERTIFICATE:-$(cat "$android/release-certificate.sha256")}

fail() { echo "error: $*" >&2; exit 1; }
absolute() { [[ "$1" == /* ]] && echo "$1" || echo "$PWD/$1"; }
# What the caller named, before the script changes directories.
caller=$PWD
key=${DENREI_ANDROID_KEY_FILE:+$(absolute "$DENREI_ANDROID_KEY_FILE")}
password=${DENREI_ANDROID_PASSWORD_FILE:+$(absolute "$DENREI_ANDROID_PASSWORD_FILE")}

sdk=${ANDROID_HOME:-$(sed -n 's/^sdk\.dir=//p' "$android/local.properties" 2>/dev/null)}
[[ -n "$sdk" && -d "$sdk/build-tools" ]] || fail "no Android SDK with build tools: set ANDROID_HOME"
sdk=$(absolute "$sdk")
export ANDROID_HOME=$sdk
tools=$sdk/build-tools/$(ls "$sdk/build-tools" | sort -V | tail -n 1)
work=$(mktemp -d "${TMPDIR:-/tmp}/denrei-android.XXXXXX")
trap 'rm -rf "${work:?}"' EXIT

# Checks an APK; with a second argument, all but its signature.
verify() {
  local apk=$1 badging abis certs
  badging=$("$tools/aapt2" dump badging "$apk") || fail "not an APK that can be read: $apk"
  [[ "$badging" == "package: name='$package' "* ]] || fail "the app isn't $package: ${badging%%$'\n'*}"
  ! grep -qE '^(application-debuggable|testOnly)' <<<"$badging" || fail "the app is debuggable or for tests only"
  # Debug builds are told where a Mac is this way (MainActivity.kt).
  unzip -q -o "$apk" 'classes*.dex' -d "$work/dex"
  ! grep -qa 'denrei\.services' "$work"/dex/classes*.dex || fail "the app has a hook of the debug builds"
  abis=$(unzip -Z1 "$apk" 'lib/*/libdenrei_device.so' | cut -d/ -f2 | sort | paste -sd' ' -)
  [[ "$abis" == "arm64-v8a x86_64" ]] || fail "the core is there for '$abis', not for arm64-v8a and x86_64"
  "$tools/zipalign" -c -P 16 4 "$apk" >/dev/null || fail "the app isn't aligned for 16 KB pages"
  unzip -p "$apk" assets/ThirdPartyNotices.txt | cmp -s - "$android/app/src/main/assets/ThirdPartyNotices.txt" ||
    fail "the app's third-party notices aren't those of this checkout"
  [[ $# -gt 1 ]] && return
  certs=$("$tools/apksigner" verify --print-certs "$apk") || fail "the app's signature doesn't verify"
  [[ "$(grep -c 'certificate SHA-256 digest' <<<"$certs")" == 1 ]] || fail "the app has more than one signer"
  [[ "$(sed -n 's/.*certificate SHA-256 digest: //p' <<<"$certs")" == "$certificate" ]] ||
    fail "the app isn't signed with the release key: installed apps would refuse it"
}

signed=yes
case "${1:-}" in
  --verify)
    [[ $# -eq 2 && -f "$2" ]] || fail "usage: $0 --verify <apk>"
    verify "$2"
    echo "ok: $2"
    exit 0
    ;;
  --unsigned) signed=no ;;
  "") ;;
  *) fail "usage: $0 [--unsigned | --verify <apk>]" ;;
esac

if [[ $signed == yes ]]; then
  [[ -n "${DENREI_ANDROID_KEY_FILE:-}${DENREI_ANDROID_KEY_COMMAND:-}" ]] ||
    fail "give the signing key: DENREI_ANDROID_KEY_FILE or DENREI_ANDROID_KEY_COMMAND"
  [[ -n "${DENREI_ANDROID_PASSWORD_FILE:-}${DENREI_ANDROID_PASSWORD_COMMAND:-}" ]] ||
    fail "give the key's password: DENREI_ANDROID_PASSWORD_FILE or DENREI_ANDROID_PASSWORD_COMMAND"
  # The app says which commit it is from, and publish.sh puts the release's tag there.
  [[ -z "$(git -C "$root" status --porcelain --untracked-files=all)" ]] || fail "the checkout has changes: commit or remove them first"
fi
for value in gateway notify firebase; do
  line=$(sed -n "s/^denrei\.$value\.production=//p" "$android/local.properties" 2>/dev/null | tail -n 1 | tr -d '[:space:]')
  [[ -n "$line" ]] || fail "android/local.properties has no denrei.$value.production"
  [[ ! "$line" =~ example|\.invalid ]] || fail "denrei.$value.production is an example: $line"
done
python3 "$root/scripts/third-party-notices.py" --check || fail "the third-party notices aren't up to date"

cd "$android"
./gradlew :app:testDebugUnitTest :app:assembleRelease "-Pdenrei.commit=$([[ $signed == no ]] || git rev-parse HEAD)" </dev/null
built=$android/app/build/outputs/apk/release/app-release-unsigned.apk
version=$("$tools/aapt2" dump badging "$built" | sed -n "1s/.* versionName='\([^']*\)'.*/\1/p")
[[ "$version" =~ ^[0-9]+(\.[0-9]+){1,2}$ ]] || fail "the version ($version) isn't two or three numbers"
"$tools/zipalign" -f -P 16 4 "$built" "$work/app.apk"

out=$android/build/release
name=denrei-android-$version
if [[ $signed == no ]]; then
  verify "$work/app.apk" unsigned
  echo "ok, but unsigned: $built"
  exit 0
fi

if [[ -z "$key" ]]; then
  key=$work/key
  (cd "$caller" && bash -c "$DENREI_ANDROID_KEY_COMMAND") >"$key" || fail "DENREI_ANDROID_KEY_COMMAND failed"
fi
if [[ -z "$password" ]]; then
  password=$work/password
  (cd "$caller" && bash -c "$DENREI_ANDROID_PASSWORD_COMMAND") >"$password" || fail "DENREI_ANDROID_PASSWORD_COMMAND failed"
fi
"$tools/apksigner" sign --ks "$key" --ks-pass "file:$password" "$work/app.apk" || fail "apksigner couldn't sign the app"
rm -f "$work/key" "$work/password"
verify "$work/app.apk"

mkdir -p "$out"
install -m 644 "$work/app.apk" "$out/$name.apk"
# What a stack trace of this build needs to be read.
install -m 644 "$android/app/build/outputs/mapping/release/mapping.txt" "$out/$name-mapping.txt"
echo "$out/$name.apk"
