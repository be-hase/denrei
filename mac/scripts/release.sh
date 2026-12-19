#!/usr/bin/env bash
# Builds the Mac app for release: Release, with the universal daemon bundled, signed with
# Developer ID and the hardened runtime, notarized and stapled, then zipped
# (docs/spec/09-setup-and-operations.md#releasing).
#
#   DEVELOPMENT_TEAM=<team ID> mac/scripts/release.sh [output directory]
#   DEVELOPMENT_TEAM=<team ID> DENREI_DEVELOPER_ID='Developer ID Application: <name> (<team ID>)' \
#   DENREI_MAC_PROFILE=<provisioning profile name> NOTARY_PROFILE=<notarytool keychain profile> \
#     mac/scripts/release.sh [output directory]
#   mac/scripts/release.sh --local-check [output directory]
#
# With only DEVELOPMENT_TEAM, Xcode signs and notarizes with the Apple account added in Xcode's
# Settings > Accounts: it makes the Developer ID certificate and provisioning profile when they are
# missing, and sends the app to Apple's notary service as part of the export.
# With the other three, the script signs with that identity and profile and notarizes with
# notarytool: DENREI_MAC_PROFILE names a Developer ID provisioning profile for the app's bundle ID
# with Push Notifications, and NOTARY_PROFILE is a profile saved with
# `xcrun notarytool store-credentials`. Give all three or none.
# DENREI_BUILD_NUMBER, optional, sets the build number (CFBundleVersion). The bundle ID and the
# gateways come from mac/Config/Local.xcconfig, as in any build; the script refuses the
# examples. The output directory (by default mac/build/release) gets the archive, the app and
# denrei-for-Mac-<version>-<build>.zip.
#
# --local-check needs no account: it builds the same Release app unsigned (with the universal
# daemon if mac/build/daemon/denrei is one, built from this checkout's Cargo.lock and manifests,
# otherwise a release daemon for this Mac's architecture), signs it ad hoc with the hardened runtime and the release entitlements, and
# runs the checks that don't need Developer ID: the signature verifies, both executables have
# the hardened runtime, no get-task-allow, the production APNs environment, a daemon that
# is a release build without test switches, and the third-party notices. Gatekeeper rejects an
# ad hoc signature, so it only shows what spctl says. Both first check that the third-party
# notices are up to date (scripts/third-party-notices.py --check).
set -euo pipefail

mac=$(cd "$(dirname "$0")/.." && pwd)
root=$(cd "$mac/.." && pwd)
placeholder_team=ABCDE12345
app_name="denrei for Mac"

fail() { echo "error: $*" >&2; exit 1; }
plist() { /usr/libexec/PlistBuddy -c "Print :$2" "$1" 2>/dev/null; }

# The app's and the daemon's signatures, as `kind` (developer-id or adhoc) needs them.
verify_app() {
  local app=$1 kind=$2 team=${3:-}
  local helper="$app/Contents/Helpers/denrei" entitlements="${app:?}.entitlements.plist"
  [[ -x "$helper" ]] || fail "$app has no Contents/Helpers/denrei"
  "$root/scripts/check-release-build.sh" "$helper" >/dev/null ||
    fail "the bundled daemon was built with a test feature"
  [[ "$(plist "$app/Contents/Info.plist" DenreiPushEnvironment)" == production ]] ||
    fail "DenreiPushEnvironment isn't production: not a Release build"
  # Debug builds draw made-up screens when this is in their environment.
  if LC_ALL=C grep -raq DENREI_DEMO_SCREENS "$app/Contents/MacOS"; then
    fail "the app has a Debug-only hook: not a Release build"
  fi
  local resources="$app/Contents/Resources" strings icon assets
  icon=$(plist "$app/Contents/Info.plist" CFBundleIconName) || true
  assets=$(xcrun assetutil --info "$resources/Assets.car" 2>/dev/null) || true
  [[ -n "$icon" && "$assets" == *"\"Name\" : \"$icon\""* ]] || fail "the app has no icon"
  [[ -f "$resources/ThirdPartyNotices.txt" ]] && cmp -s "$resources/ThirdPartyNotices.txt" "$mac/DenreiMac/Resources/ThirdPartyNotices.txt" ||
    fail "the app's ThirdPartyNotices.txt is missing or not this checkout's"
  for strings in "$resources" "$resources/DenreiControl_DenreiControl.bundle/Contents/Resources"; do
    [[ -s "$strings/ja.lproj/Localizable.strings" ]] || fail "$strings has no Japanese"
  done
  [[ -n "$(plist "$resources/ja.lproj/InfoPlist.strings" NSLocalNetworkUsageDescription)" ]] ||
    fail "the local network prompt has no Japanese"
  codesign --verify --deep --strict --verbose=2 "$app" || fail "the app's signature doesn't verify"

  local code details
  for code in "$helper" "$app"; do
    details=$(codesign -d --verbose=4 "$code" 2>&1)
    grep -qE '^CodeDirectory .*flags=[^ ]*runtime' <<<"$details" || fail "$code: no hardened runtime"
    codesign -d --entitlements - --xml "$code" >"$entitlements" 2>/dev/null || true
    [[ "$(plist "$entitlements" com.apple.security.get-task-allow)" != true ]] ||
      fail "$code: get-task-allow is on"
    if [[ "$kind" == developer-id ]]; then
      grep -q '^Authority=Developer ID Application' <<<"$details" || fail "$code: not signed with Developer ID"
      grep -qx "TeamIdentifier=$team" <<<"$details" || fail "$code: not signed by team $team"
      grep -q '^Timestamp=' <<<"$details" || fail "$code: no secure timestamp (notarization needs one)"
    fi
  done
  codesign -d --entitlements - --xml "$app" >"$entitlements" 2>/dev/null || true
  [[ "$(plist "$entitlements" com.apple.developer.aps-environment)" == production ]] ||
    fail "the app's aps-environment entitlement isn't production"
  rm -f "$entitlements"
  if [[ "$kind" == developer-id ]]; then
    # Push needs the profile that grants the entitlement.
    [[ -f "$app/Contents/embedded.provisionprofile" ]] || fail "the app has no embedded provisioning profile"
  fi
  echo "$app: $kind signature, hardened runtime, production APNs, daemon ($(lipo -archs "$helper")) without test switches"
}

# The licenses the app shows (Acknowledgements) match the crates the daemon is built from.
"$root/scripts/third-party-notices.py" --check --app mac || fail "the third-party notices are out of date"

if [[ "${1:-}" == --local-check ]]; then
  out=${2:-"$mac/build/local-check"}
  universal="$mac/build/daemon/denrei"
  inputs=$("$root/scripts/third-party-notices.py" --inputs-digest)
  # The universal daemon only if it was built from this checkout's Cargo.lock and manifests.
  if [[ -x "$universal" ]] && lipo "$universal" -verify_arch arm64 x86_64 2>/dev/null &&
    [[ "$(cat "$mac/build/daemon/denrei.inputs.sha256" 2>/dev/null)" == "$inputs" ]]; then
    daemon=$universal
    archs="arm64 x86_64"
  else
    target_dir=${CARGO_TARGET_DIR:-"$root/daemon/target"}
    cargo build --release --locked -p denrei --manifest-path "$root/daemon/Cargo.toml" --target-dir "$target_dir"
    daemon="$target_dir/release/denrei"
    archs=$(uname -m)
  fi
  mkdir -p "$out"
  out=$(cd "$out" && pwd)
  app="$out/$app_name.app"
  rm -rf "${out:?}/dd" "${app:?}"
  cd "$mac"
  xcodegen generate --quiet
  xcodebuild build -project DenreiMac.xcodeproj -scheme DenreiMac -configuration Release \
    -destination 'generic/platform=macOS' -derivedDataPath "$out/dd" -quiet \
    CODE_SIGNING_ALLOWED=NO ARCHS="$archs" ONLY_ACTIVE_ARCH=NO DENREI_DAEMON_BINARY="$daemon"
  ditto "$out/dd/Build/Products/Release/$app_name.app" "$app"
  cat >"$out/entitlements.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>com.apple.developer.aps-environment</key>
	<string>production</string>
</dict>
</plist>
PLIST
  # As the build signs: the daemon first, then the app around it.
  bundle_id=$(plist "$app/Contents/Info.plist" CFBundleIdentifier)
  codesign --force --options runtime --identifier "$bundle_id.denrei" --sign - "$app/Contents/Helpers/denrei"
  codesign --force --options runtime --entitlements "$out/entitlements.plist" --sign - "$app"
  verify_app "$app" adhoc
  echo "spctl (an ad hoc signature is rejected; a notarized release says 'accepted' and 'source=Notarized Developer ID'):"
  spctl -a -t exec -vv "$app" 2>&1 | sed 's/^/  /' || true
  exit 0
fi

# What a release needs, all given, none an example.
team=${DEVELOPMENT_TEAM:-}
identity=${DENREI_DEVELOPER_ID:-}
profile=${DENREI_MAC_PROFILE:-}
notary=${NOTARY_PROFILE:-}
[[ -n "$team" ]] || fail "set DEVELOPMENT_TEAM to your Apple Developer team ID"
[[ "$team" != "$placeholder_team" ]] || fail "DEVELOPMENT_TEAM is the example team $placeholder_team: use your own"
[[ "$team" =~ ^[A-Z0-9]{10}$ ]] || fail "DEVELOPMENT_TEAM ($team) isn't a team ID (ten letters and digits)"
# Manual signing with all three, or Xcode's automatic signing and notarization with none.
if [[ -n "$identity$profile$notary" ]]; then
  signing=manual
  [[ -n "$identity" ]] || fail "set DENREI_DEVELOPER_ID to your signing identity, 'Developer ID Application: <name> ($team)', or unset DENREI_MAC_PROFILE and NOTARY_PROFILE to let Xcode sign"
  [[ "$identity" == "Developer ID Application"* ]] || fail "DENREI_DEVELOPER_ID ($identity) isn't a Developer ID Application identity"
  [[ "$identity" == *"($team)" ]] || fail "DENREI_DEVELOPER_ID ($identity) isn't team $team's"
  [[ -n "$profile" ]] || fail "set DENREI_MAC_PROFILE to the name of the app's Developer ID provisioning profile (with Push Notifications), or unset DENREI_DEVELOPER_ID and NOTARY_PROFILE to let Xcode sign"
  [[ -n "$notary" ]] || fail "set NOTARY_PROFILE to a profile saved with xcrun notarytool store-credentials, or unset DENREI_DEVELOPER_ID and DENREI_MAC_PROFILE to let Xcode sign"
  security find-identity -v -p codesigning | grep -F "\"$identity\"" >/dev/null ||
    fail "no valid signing identity '$identity' in the keychain"
else
  signing=automatic
  # How long to wait for Apple's notary service, in seconds.
  notary_wait=${DENREI_NOTARY_WAIT:-3600}
  [[ "$notary_wait" =~ ^[1-9][0-9]{0,5}$ ]] ||
    fail "DENREI_NOTARY_WAIT ($notary_wait) must be a number of seconds, 1 to 999999"
fi
build_number=${DENREI_BUILD_NUMBER:-}
[[ -z "$build_number" || "$build_number" =~ ^[0-9]+(\.[0-9]+){0,2}$ ]] ||
  fail "DENREI_BUILD_NUMBER ($build_number) must be one to three numbers separated by periods"

out=${1:-"$mac/build/release"}
mkdir -p "$out"
out=$(cd "$out" && pwd)
# One release at a time in an output directory, so no other run replaces the app being checked.
lock="$out/.release.lock"
mkdir "$lock" 2>/dev/null || fail "another release is running in $out (or one was stopped: remove $lock)"
trap 'rmdir "$lock" 2>/dev/null || true' EXIT

cd "$mac"
xcodegen generate --quiet
settings=$(xcodebuild -project DenreiMac.xcodeproj -target DenreiMac -configuration Release -showBuildSettings 2>/dev/null)
setting() { awk -v k="$1" '$1 == k && $2 == "=" { sub(/^[^=]*= /, ""); print; exit }' <<<"$settings"; }
bundle_id=$(setting DENREI_MAC_BUNDLE_ID)
gateway=$(setting DENREI_GATEWAY_URL)
[[ -n "$bundle_id" && "$bundle_id" != com.example.* ]] ||
  fail "the bundle ID is the example ${bundle_id:-(none)}: set DENREI_MAC_BUNDLE_ID in mac/Config/Local.xcconfig"
[[ "$gateway" =~ ^https://[^/]+ ]] || fail "the production gateway ($gateway) isn't an https URL"
gateway_host=${gateway#https://}
gateway_host=${gateway_host%%/*}
[[ "$gateway_host" != *.invalid && "$gateway_host" != *example* ]] ||
  fail "the production gateway is the example $gateway: set DENREI_GATEWAY_URL_PRODUCTION in mac/Config/Local.xcconfig"

# The universal daemon, a release build without test switches (the build phase checks too).
"$mac/scripts/build-universal-daemon.sh"
"$root/scripts/check-release-build.sh" "$mac/build/daemon/denrei"

archive="$out/DenreiMac.xcarchive"
app="$out/$app_name.app"
rm -rf "${archive:?}" "${app:?}"
[[ "$signing" == manual ]] || rm -rf "${out:?}/export" "${out:?}/notarized"
if [[ "$signing" == manual ]]; then
  provisioning=()
  sign=(CODE_SIGN_STYLE=Manual CODE_SIGN_IDENTITY="$identity" PROVISIONING_PROFILE_SPECIFIER="$profile")
else
  # Xcode signs the archive for development; the export re-signs it with Developer ID.
  provisioning=(-allowProvisioningUpdates)
  sign=(CODE_SIGN_STYLE=Automatic CODE_SIGN_IDENTITY="Apple Development" PROVISIONING_PROFILE_SPECIFIER=)
fi
xcodebuild archive -project DenreiMac.xcodeproj -scheme DenreiMac -configuration Release \
  -destination 'generic/platform=macOS' -archivePath "$archive" ${provisioning[@]+"${provisioning[@]}"} \
  DEVELOPMENT_TEAM="$team" "${sign[@]}" OTHER_CODE_SIGN_FLAGS=--timestamp \
  DENREI_DAEMON_BINARY="$mac/build/daemon/denrei" \
  ${build_number:+CURRENT_PROJECT_VERSION="$build_number"}

# The checks a release passes before and after notarization.
check_signed() {
  verify_app "$1" developer-id "$team"
  # Universal, the app and the daemon it runs.
  local code
  for code in "$1/Contents/MacOS/$app_name" "$1/Contents/Helpers/denrei"; do
    lipo "$code" -verify_arch arm64 x86_64 || fail "$code isn't universal (it has: $(lipo -archs "$code"))"
  done
}

if [[ "$signing" == manual ]]; then
  ditto "$archive/Products/Applications/$app_name.app" "$app"
  check_signed "$app"
  # Notarized as a zip of the app, then the ticket is stapled to the app itself.
  upload="$out/notarize.zip"
  ditto -c -k --keepParent "$app" "$upload"
  xcrun notarytool submit "$upload" --keychain-profile "$notary" --wait --output-format json >"$out/notary.json" ||
    fail "notarytool failed: $(cat "$out/notary.json" 2>/dev/null)"
  status=$(plutil -extract status raw -o - "$out/notary.json" 2>/dev/null || true)
  if [[ "$status" != Accepted ]]; then
    id=$(plutil -extract id raw -o - "$out/notary.json" 2>/dev/null || true)
    if [[ -n "$id" ]]; then xcrun notarytool log "$id" --keychain-profile "$notary" >&2 || true; fi
    fail "notarization ended '${status:-unknown}'"
  fi
  rm -f "$upload"
  xcrun stapler staple "$app"
else
  # Developer ID export options: first exported here to be checked, then sent to the notary service.
  export_options() {
    cat >"$out/ExportOptions-$1.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>method</key>
	<string>developer-id</string>
	<key>signingStyle</key>
	<string>automatic</string>
	<key>teamID</key>
	<string>$team</string>
	<key>destination</key>
	<string>$1</string>
</dict>
</plist>
PLIST
  }
  export_options export
  xcodebuild -exportArchive -archivePath "$archive" -exportPath "$out/export" \
    -exportOptionsPlist "$out/ExportOptions-export.plist" -allowProvisioningUpdates
  check_signed "$out/export/$app_name.app"
  export_options upload
  xcodebuild -exportArchive -archivePath "$archive" -exportPath "$out/export" \
    -exportOptionsPlist "$out/ExportOptions-upload.plist" -allowProvisioningUpdates
  # The notarized app comes back from the archive once the notary service has accepted it; until
  # then exportNotarizedApp fails. A rejection shows in Xcode's Organizer window, with its log.
  echo "waiting for Apple's notary service (up to $notary_wait s; Xcode's Organizer window shows the status)..."
  deadline=$((SECONDS + notary_wait))
  until xcodebuild -exportNotarizedApp -archivePath "$archive" -exportPath "$out/notarized" \
    >"$out/notarized.log" 2>&1; do
    left=$((deadline - SECONDS))
    ((left > 0)) || {
      cat "$out/notarized.log" >&2
      fail "no notarized app after $notary_wait s: see the archive in Xcode's Organizer window"
    }
    sleep $((left < 30 ? left : 30))
  done
  ditto "$out/notarized/$app_name.app" "$app"
  xcrun stapler validate "$app" >/dev/null 2>&1 || xcrun stapler staple "$app"
fi
check_signed "$app"
xcrun stapler validate "$app"
assessment=$(spctl -a -t exec -vv "$app" 2>&1) || fail "Gatekeeper rejects the app: $assessment"
grep -q 'source=Notarized Developer ID' <<<"$assessment" || fail "Gatekeeper doesn't see it as notarized: $assessment"

version=$(plist "$app/Contents/Info.plist" CFBundleShortVersionString)
build=$(plist "$app/Contents/Info.plist" CFBundleVersion)
zip="$out/denrei-for-Mac-$version-$build.zip"
rm -f "$zip"
ditto -c -k --sequesterRsrc --keepParent "$app" "$zip"
echo "$zip"
shasum -a 256 "$zip"
