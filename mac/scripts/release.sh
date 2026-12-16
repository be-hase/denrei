#!/usr/bin/env bash
# Builds the Mac app for release: Release, with the universal daemon bundled, signed with
# Developer ID and the hardened runtime, notarized and stapled, then zipped
# (docs/spec/09-setup-and-operations.md#releasing).
#
#   DEVELOPMENT_TEAM=<team ID> RCA_DEVELOPER_ID='Developer ID Application: <name> (<team ID>)' \
#   RCA_MAC_PROFILE=<provisioning profile name> NOTARY_PROFILE=<notarytool keychain profile> \
#     mac/scripts/release.sh [output directory]
#   mac/scripts/release.sh --local-check [output directory]
#
# RCA_MAC_PROFILE names a Developer ID provisioning profile for the app's bundle ID with Push
# Notifications. NOTARY_PROFILE is a profile saved with `xcrun notarytool store-credentials`.
# RCA_BUILD_NUMBER, optional, sets the build number (CFBundleVersion). The bundle ID and the
# gateways come from mac/Config/Local.xcconfig, as in any build; the script refuses the
# examples. The output directory (by default mac/build/release) gets the archive, the app and
# RCA-for-Mac-<version>-<build>.zip.
#
# --local-check needs no account: it builds the same Release app unsigned (with the universal
# daemon if mac/build/daemon/rca is one, otherwise a release daemon for this Mac's
# architecture), signs it ad hoc with the hardened runtime and the release entitlements, and
# runs the checks that don't need Developer ID: the signature verifies, both executables have
# the hardened runtime, no get-task-allow, the production APNs environment, and a daemon that
# is a release build without the end-to-end switch. Gatekeeper rejects an ad hoc signature,
# so it only shows what spctl says.
set -euo pipefail

mac=$(cd "$(dirname "$0")/.." && pwd)
root=$(cd "$mac/.." && pwd)
placeholder_team=ABCDE12345
app_name="RCA for Mac"

fail() { echo "error: $*" >&2; exit 1; }
plist() { /usr/libexec/PlistBuddy -c "Print :$2" "$1" 2>/dev/null; }

# The app's and the daemon's signatures, as `kind` (developer-id or adhoc) needs them.
verify_app() {
  local app=$1 kind=$2 team=${3:-}
  local helper="$app/Contents/Helpers/rca" entitlements="${app:?}.entitlements.plist"
  [[ -x "$helper" ]] || fail "$app has no Contents/Helpers/rca"
  "$root/scripts/check-release-build.sh" "$helper" >/dev/null ||
    fail "the bundled daemon was built with an end-to-end test feature"
  [[ "$(plist "$app/Contents/Info.plist" RCAPushEnvironment)" == production ]] ||
    fail "RCAPushEnvironment isn't production: not a Release build"
  # Debug builds draw made-up screens when this is in their environment.
  if LC_ALL=C grep -raq RCA_DEMO_SCREENS "$app/Contents/MacOS"; then
    fail "the app has a Debug-only hook: not a Release build"
  fi
  local resources="$app/Contents/Resources" strings icon assets
  icon=$(plist "$app/Contents/Info.plist" CFBundleIconName) || true
  assets=$(xcrun assetutil --info "$resources/Assets.car" 2>/dev/null) || true
  [[ -n "$icon" && "$assets" == *"\"Name\" : \"$icon\""* ]] || fail "the app has no icon"
  for strings in "$resources" "$resources/RCAControl_RCAControl.bundle/Contents/Resources"; do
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

if [[ "${1:-}" == --local-check ]]; then
  out=${2:-"$mac/build/local-check"}
  universal="$mac/build/daemon/rca"
  if [[ -x "$universal" ]] && lipo "$universal" -verify_arch arm64 x86_64 2>/dev/null; then
    daemon=$universal
    archs="arm64 x86_64"
  else
    target_dir=${CARGO_TARGET_DIR:-"$root/daemon/target"}
    cargo build --release -p rca --manifest-path "$root/daemon/Cargo.toml" --target-dir "$target_dir"
    daemon="$target_dir/release/rca"
    archs=$(uname -m)
  fi
  mkdir -p "$out"
  out=$(cd "$out" && pwd)
  app="$out/$app_name.app"
  rm -rf "${out:?}/dd" "${app:?}"
  cd "$mac"
  xcodegen generate --quiet
  xcodebuild build -project RCAMac.xcodeproj -scheme RCAMac -configuration Release \
    -destination 'generic/platform=macOS' -derivedDataPath "$out/dd" -quiet \
    CODE_SIGNING_ALLOWED=NO ARCHS="$archs" ONLY_ACTIVE_ARCH=NO RCA_DAEMON_BINARY="$daemon"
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
  codesign --force --options runtime --identifier "$bundle_id.rca" --sign - "$app/Contents/Helpers/rca"
  codesign --force --options runtime --entitlements "$out/entitlements.plist" --sign - "$app"
  verify_app "$app" adhoc
  echo "spctl (an ad hoc signature is rejected; a notarized release says 'accepted' and 'source=Notarized Developer ID'):"
  spctl -a -t exec -vv "$app" 2>&1 | sed 's/^/  /' || true
  exit 0
fi

# What a release needs, all given, none an example.
team=${DEVELOPMENT_TEAM:-}
identity=${RCA_DEVELOPER_ID:-}
profile=${RCA_MAC_PROFILE:-}
notary=${NOTARY_PROFILE:-}
[[ -n "$team" ]] || fail "set DEVELOPMENT_TEAM to your Apple Developer team ID"
[[ "$team" != "$placeholder_team" ]] || fail "DEVELOPMENT_TEAM is the example team $placeholder_team: use your own"
[[ "$team" =~ ^[A-Z0-9]{10}$ ]] || fail "DEVELOPMENT_TEAM ($team) isn't a team ID (ten letters and digits)"
[[ -n "$identity" ]] || fail "set RCA_DEVELOPER_ID to your signing identity, 'Developer ID Application: <name> ($team)'"
[[ "$identity" == "Developer ID Application"* ]] || fail "RCA_DEVELOPER_ID ($identity) isn't a Developer ID Application identity"
[[ "$identity" == *"($team)" ]] || fail "RCA_DEVELOPER_ID ($identity) isn't team $team's"
[[ -n "$profile" ]] || fail "set RCA_MAC_PROFILE to the name of the app's Developer ID provisioning profile (with Push Notifications)"
[[ -n "$notary" ]] || fail "set NOTARY_PROFILE to a profile saved with xcrun notarytool store-credentials"
security find-identity -v -p codesigning | grep -qF "\"$identity\"" ||
  fail "no valid signing identity '$identity' in the keychain"
build_number=${RCA_BUILD_NUMBER:-}
[[ -z "$build_number" || "$build_number" =~ ^[0-9]+(\.[0-9]+){0,2}$ ]] ||
  fail "RCA_BUILD_NUMBER ($build_number) must be one to three numbers separated by periods"

out=${1:-"$mac/build/release"}
mkdir -p "$out"
out=$(cd "$out" && pwd)

cd "$mac"
xcodegen generate --quiet
settings=$(xcodebuild -project RCAMac.xcodeproj -target RCAMac -configuration Release -showBuildSettings 2>/dev/null)
setting() { awk -v k="$1" '$1 == k && $2 == "=" { sub(/^[^=]*= /, ""); print; exit }' <<<"$settings"; }
bundle_id=$(setting RCA_MAC_BUNDLE_ID)
gateway=$(setting RCA_GATEWAY_URL)
[[ -n "$bundle_id" && "$bundle_id" != com.example.* ]] ||
  fail "the bundle ID is the example ${bundle_id:-(none)}: set RCA_MAC_BUNDLE_ID in mac/Config/Local.xcconfig"
[[ "$gateway" =~ ^https://[^/]+ ]] || fail "the production gateway ($gateway) isn't an https URL"
gateway_host=${gateway#https://}
gateway_host=${gateway_host%%/*}
[[ "$gateway_host" != *.invalid && "$gateway_host" != *example* ]] ||
  fail "the production gateway is the example $gateway: set RCA_GATEWAY_URL_PRODUCTION in mac/Config/Local.xcconfig"

# The universal daemon, a release build without test switches (the build phase checks too).
"$mac/scripts/build-universal-daemon.sh"
"$root/scripts/check-release-build.sh" "$mac/build/daemon/rca"

archive="$out/RCAMac.xcarchive"
app="$out/$app_name.app"
rm -rf "${archive:?}" "${app:?}"
xcodebuild archive -project RCAMac.xcodeproj -scheme RCAMac -configuration Release \
  -destination 'generic/platform=macOS' -archivePath "$archive" \
  DEVELOPMENT_TEAM="$team" CODE_SIGN_STYLE=Manual CODE_SIGN_IDENTITY="$identity" \
  PROVISIONING_PROFILE_SPECIFIER="$profile" OTHER_CODE_SIGN_FLAGS=--timestamp \
  RCA_DAEMON_BINARY="$mac/build/daemon/rca" \
  ${build_number:+CURRENT_PROJECT_VERSION="$build_number"}
ditto "$archive/Products/Applications/$app_name.app" "$app"
verify_app "$app" developer-id "$team"
# Universal, the app and the daemon it runs.
for code in "$app/Contents/MacOS/$app_name" "$app/Contents/Helpers/rca"; do
  lipo "$code" -verify_arch arm64 x86_64 || fail "$code isn't universal (it has: $(lipo -archs "$code"))"
done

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
xcrun stapler validate "$app"
assessment=$(spctl -a -t exec -vv "$app" 2>&1) || fail "Gatekeeper rejects the app: $assessment"
grep -q 'source=Notarized Developer ID' <<<"$assessment" || fail "Gatekeeper doesn't see it as notarized: $assessment"

version=$(plist "$app/Contents/Info.plist" CFBundleShortVersionString)
build=$(plist "$app/Contents/Info.plist" CFBundleVersion)
zip="$out/RCA-for-Mac-$version-$build.zip"
rm -f "$zip"
ditto -c -k --sequesterRsrc --keepParent "$app" "$zip"
echo "$zip"
shasum -a 256 "$zip"
