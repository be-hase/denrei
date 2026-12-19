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
# A release updates itself (Sparkle): it needs the appcast's https URL and the EdDSA public key,
# DENREI_SPARKLE_FEED_URL and DENREI_SPARKLE_PUBLIC_KEY, from Local.xcconfig or the environment
# (which wins), and the script checks that the app carries them. For the official appcast, the
# build number must be above every one it lists. The Sparkle package resolves into
# mac/build/spm, where mac/scripts/publish.sh finds Sparkle's sign_update.
#
# --verify <app> runs the checks of a Developer ID release (below, after notarization) on an app
# built before: mac/scripts/publish.sh runs it on the app in the zip it publishes.
#
# --local-check needs no account: it builds the same Release app unsigned (with the universal
# daemon if mac/build/daemon/denrei is one, built from this checkout's Cargo.lock and manifests,
# otherwise a release daemon for this Mac's architecture), signs it ad hoc with the hardened
# runtime and the release entitlements, Sparkle's code first, and runs the checks that don't need
# Developer ID: the signature verifies, every executable has the hardened runtime and no
# get-task-allow, the production APNs environment, a daemon that is a release build without test
# switches, the pinned Sparkle without its XPC services, the update settings, and the third-party
# notices. The appcast and its key are optional here: given (both), they are checked as a
# release's; without them the app has no updater. Gatekeeper rejects an ad hoc signature, so it
# only shows what spctl says. Both first check that the third-party notices are up to date
# (scripts/third-party-notices.py --check).
set -euo pipefail

mac=$(cd "$(dirname "$0")/.." && pwd)
root=$(cd "$mac/.." && pwd)
placeholder_team=ABCDE12345
app_name="denrei for Mac"

fail() { echo "error: $*" >&2; exit 1; }
plist() { /usr/libexec/PlistBuddy -c "Print :$2" "$1" 2>/dev/null; }

# The Sparkle package: where it resolves, and the version mac/project.yml pins.
spm="$mac/build/spm"
sparkle_version=$(sed -n '/^  Sparkle:/,/^  [^ ]/s/^ *exactVersion: *//p' "$mac/project.yml")
[[ "$sparkle_version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "mac/project.yml pins no exact Sparkle version"
official_feed=https://denrei.hsbrysk.dev/appcast.xml

# The appcast and its key: both or neither (no updater), and a release needs both.
check_updates() {
  local feed=$1 key=$2 required=$3 host
  if [[ -z "$feed$key" ]]; then
    [[ "$required" != yes ]] ||
      fail "a release updates itself: set DENREI_SPARKLE_FEED_URL and DENREI_SPARKLE_PUBLIC_KEY (in mac/Config/Local.xcconfig or the environment)"
    return 0
  fi
  [[ -n "$feed" && -n "$key" ]] || fail "set both DENREI_SPARKLE_FEED_URL and DENREI_SPARKLE_PUBLIC_KEY, or neither"
  [[ "$feed" =~ ^https://[^/]+/ ]] || fail "the appcast ($feed) isn't an https URL"
  host=${feed#https://}
  host=${host%%/*}
  [[ "$host" != *.invalid && "$host" != *example* ]] || fail "the appcast is the example $feed"
  [[ "$key" =~ ^[A-Za-z0-9+/]{43}=$ ]] ||
    fail "DENREI_SPARKLE_PUBLIC_KEY ($key) isn't an EdDSA public key, 32 bytes in base64 (in an .xcconfig, write a \"//\" in it as \"/\$()/\")"
}

# The Sparkle package the build used has the license file the notices carry.
check_sparkle_license() {
  cmp -s "$spm/checkouts/Sparkle/LICENSE" "$root/scripts/licenses/swift/Sparkle-$sparkle_version/LICENSE" ||
    fail "the Sparkle package in $spm has another LICENSE than scripts/licenses/swift/Sparkle-$sparkle_version/LICENSE"
}

# The app's signatures, of all the code in it, as `kind` (developer-id or adhoc) needs them; its
# daemon, Sparkle, and the update settings, for the appcast and key in $feed and $public_key.
verify_app() {
  local app=$1 kind=$2 team=${3:-}
  local helper="$app/Contents/Helpers/denrei" entitlements
  entitlements=$(mktemp "${TMPDIR:-/tmp}/denrei-entitlements.XXXXXX")
  local info="$app/Contents/Info.plist" sparkle="$app/Contents/Frameworks/Sparkle.framework"
  [[ -x "$helper" ]] || fail "$app has no Contents/Helpers/denrei"
  "$root/scripts/check-release-build.sh" "$helper" >/dev/null ||
    fail "the bundled daemon was built with a test feature"
  [[ "$(plist "$info" DenreiPushEnvironment)" == production ]] ||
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
  # Updates: the appcast and key it was given, Sparkle's checks on, and the pinned Sparkle with no
  # XPC services.
  [[ "$(plist "$info" SUFeedURL)" == "$feed" && "$(plist "$info" SUPublicEDKey)" == "$public_key" ]] ||
    fail "the app's SUFeedURL and SUPublicEDKey aren't '$feed' and '$public_key'"
  local key value
  if [[ -n "$feed" ]]; then
    # Set as 06-security says; the two left out would stop a change of key in a zip update.
    for key in SUEnableAutomaticChecks:true SUEnableSystemProfiling:false SUAllowsPackageUpdates:false \
      SUVerifyUpdateBeforeExtraction: SURequireSignedFeed: SUSendProfileInfo: SUAutomaticallyUpdate:; do
      value=$(plist "$info" "${key%%:*}") || value=
      [[ "$value" == "${key#*:}" ]] || fail "the app's ${key%%:*} is '$value', not '${key#*:}'"
    done
  fi
  [[ "$(plist "$sparkle/Versions/B/Resources/Info.plist" CFBundleShortVersionString)" == "$sparkle_version" ]] ||
    fail "the app has no Sparkle.framework of version $sparkle_version, the one mac/project.yml pins"
  [[ ! -e "$sparkle/Versions/B/XPCServices" && ! -e "$sparkle/XPCServices" ]] ||
    fail "the app has Sparkle's XPC services, which mac/scripts/prepare-sparkle.sh removes"
  codesign --verify --deep --strict --verbose=2 "$app" || fail "the app's signature doesn't verify"

  # The code in the app, inside out, each with its executable: nothing else may be in it.
  local code details file arch archs i files
  local codes=("$helper" "$sparkle/Versions/B/Autoupdate" "$sparkle/Versions/B/Updater.app" "$sparkle" "$app")
  local executables=("$helper" "$sparkle/Versions/B/Autoupdate" "$sparkle/Versions/B/Updater.app/Contents/MacOS/Updater"
    "$sparkle/Versions/B/Sparkle" "$app/Contents/MacOS/$app_name")
  files=$(mktemp "${TMPDIR:-/tmp}/denrei-files.XXXXXX")
  find "$app" -type f -print0 >"$files" || fail "can't list the files in $app"
  while IFS= read -r -d '' file; do
    if lipo -archs "$file" >/dev/null 2>&1; then
      printf '%s\n' "${executables[@]}" | grep -qxF "$file" || fail "the app has code this script doesn't check: $file"
    fi
  done <"$files"
  rm -f "$files"
  for i in "${!codes[@]}"; do
    code=${codes[$i]}
    archs=$(lipo -archs "${executables[$i]}") && [[ -n "$archs" ]] || fail "${executables[$i]}: can't read its architectures"
    # Each architecture has its own signature.
    for arch in $archs; do
      details=$(codesign -d --verbose=4 --arch "$arch" "$code" 2>&1) || fail "$code ($arch): can't read its signature: $details"
      grep -qE '^CodeDirectory .*flags=[^ ]*runtime' <<<"$details" || fail "$code ($arch): no hardened runtime"
      codesign -d --entitlements - --xml --arch "$arch" "$code" >"$entitlements" 2>/dev/null ||
        fail "$code ($arch): can't read its entitlements"
      [[ "$(plist "$entitlements" com.apple.security.get-task-allow)" != true ]] ||
        fail "$code ($arch): get-task-allow is on"
      if [[ "$kind" == developer-id ]]; then
        grep -q '^Authority=Developer ID Application' <<<"$details" || fail "$code ($arch): not signed with Developer ID"
        grep -qx "TeamIdentifier=$team" <<<"$details" || fail "$code ($arch): not signed by team $team"
        grep -q '^Timestamp=' <<<"$details" || fail "$code ($arch): no secure timestamp (notarization needs one)"
      fi
    done
  done
  codesign -d --entitlements - --xml "$app" >"$entitlements" 2>/dev/null || fail "$app: can't read its entitlements"
  [[ "$(plist "$entitlements" com.apple.developer.aps-environment)" == production ]] ||
    fail "the app's aps-environment entitlement isn't production"
  rm -f "$entitlements"
  if [[ "$kind" == developer-id ]]; then
    # Push needs the profile that grants the entitlement.
    [[ -f "$app/Contents/embedded.provisionprofile" ]] || fail "the app has no embedded provisioning profile"
  fi
  echo "$app: $kind signatures, hardened runtime, production APNs, daemon ($(lipo -archs "$helper")) without test switches, Sparkle $sparkle_version, updates ${feed:-off}"
}

# The checks a release passes before and after notarization.
check_signed() {
  verify_app "$1" developer-id "$team"
  # Universal, all the code in it.
  local code sparkle="$1/Contents/Frameworks/Sparkle.framework/Versions/B"
  for code in "$1/Contents/MacOS/$app_name" "$1/Contents/Helpers/denrei" "$sparkle/Sparkle" "$sparkle/Autoupdate" \
    "$sparkle/Updater.app/Contents/MacOS/Updater"; do
    lipo "$code" -verify_arch arm64 x86_64 || fail "$code isn't universal (it has: $(lipo -archs "$code"))"
  done
}

# The licenses the app shows (Acknowledgements) match the crates the daemon is built from.
"$root/scripts/third-party-notices.py" --check --app mac || fail "the third-party notices are out of date"

# --verify <app>: the checks of a Developer ID release, on an app built before, for
# mac/scripts/publish.sh. The team is the app's own, which all the code in it must have.
if [[ "${1:-}" == --verify ]]; then
  app=${2:?usage: $0 --verify <app>}
  [[ -d "$app" ]] || fail "no app at $app"
  team=$(codesign -d --verbose=2 "$app" 2>&1 | sed -n 's/^TeamIdentifier=//p')
  [[ "$team" =~ ^[A-Z0-9]{10}$ ]] || fail "$app isn't signed by a team"
  feed=$(plist "$app/Contents/Info.plist" SUFeedURL) || feed=
  public_key=$(plist "$app/Contents/Info.plist" SUPublicEDKey) || public_key=
  check_updates "$feed" "$public_key" yes
  check_signed "$app"
  exit 0
fi

if [[ "${1:-}" == --local-check ]]; then
  out=${2:-"$mac/build/local-check"}
  # The appcast and key given in the environment, if any; otherwise those of Local.xcconfig, read
  # back from the app.
  feed=${DENREI_SPARKLE_FEED_URL-}
  public_key=${DENREI_SPARKLE_PUBLIC_KEY-}
  check_updates "$feed" "$public_key" no
  updates=()
  [[ -z "$feed" ]] || updates=(DENREI_SPARKLE_FEED_URL="$feed" DENREI_SPARKLE_PUBLIC_KEY="$public_key")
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
    -destination 'generic/platform=macOS' -derivedDataPath "$out/dd" -clonedSourcePackagesDirPath "$spm" -quiet \
    CODE_SIGNING_ALLOWED=NO ARCHS="$archs" ONLY_ACTIVE_ARCH=NO DENREI_DAEMON_BINARY="$daemon" \
    ${updates[@]+"${updates[@]}"}
  check_sparkle_license
  ditto "$out/dd/Build/Products/Release/$app_name.app" "$app"
  if [[ -z "$feed" ]]; then
    feed=$(plist "$app/Contents/Info.plist" SUFeedURL) || feed=
    public_key=$(plist "$app/Contents/Info.plist" SUPublicEDKey) || public_key=
    check_updates "$feed" "$public_key" no
  fi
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
  # As the build signs: Sparkle's helpers and Sparkle, the daemon, then the app around them.
  bundle_id=$(plist "$app/Contents/Info.plist" CFBundleIdentifier)
  sparkle="$app/Contents/Frameworks/Sparkle.framework"
  for code in "$sparkle/Versions/B/Autoupdate" "$sparkle/Versions/B/Updater.app" "$sparkle"; do
    codesign --force --options runtime --sign - "$code"
  done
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
settings=$(xcodebuild -project DenreiMac.xcodeproj -target DenreiMac -configuration Release -showBuildSettings \
  -clonedSourcePackagesDirPath "$spm" 2>/dev/null)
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
feed=${DENREI_SPARKLE_FEED_URL:-$(setting DENREI_SPARKLE_FEED_URL)}
public_key=${DENREI_SPARKLE_PUBLIC_KEY:-$(setting DENREI_SPARKLE_PUBLIC_KEY)}
check_updates "$feed" "$public_key" yes
# Sparkle offers a release only above the running app's build number: for the official appcast,
# above every build it lists (mac/scripts/publish.sh checks it again).
if [[ "$feed" == "$official_feed" ]]; then
  python3 -I "$mac/scripts/appcast.py" check-build "$root/site/appcast.xml" "${build_number:-$(setting CURRENT_PROJECT_VERSION)}" ||
    fail "set DENREI_BUILD_NUMBER to a whole number above the newest build in site/appcast.xml"
fi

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
  -destination 'generic/platform=macOS' -archivePath "$archive" -clonedSourcePackagesDirPath "$spm" \
  ${provisioning[@]+"${provisioning[@]}"} \
  DEVELOPMENT_TEAM="$team" "${sign[@]}" OTHER_CODE_SIGN_FLAGS=--timestamp \
  DENREI_DAEMON_BINARY="$mac/build/daemon/denrei" \
  DENREI_SPARKLE_FEED_URL="$feed" DENREI_SPARKLE_PUBLIC_KEY="$public_key" \
  ${build_number:+CURRENT_PROJECT_VERSION="$build_number"}
check_sparkle_license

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
