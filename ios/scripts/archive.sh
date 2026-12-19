#!/usr/bin/env bash
# Archives the iOS app for App Store Connect and exports it
# (docs/spec/09-setup-and-operations.md#releasing).
#
#   DEVELOPMENT_TEAM=<team ID> DENREI_EXPORT_OPTIONS=<ExportOptions.plist> ios/scripts/archive.sh [output directory]
#   ios/scripts/archive.sh --verify <Denrei.xcarchive or Denrei.ipa>
#
# DEVELOPMENT_TEAM is your Apple Developer team ID. DENREI_EXPORT_OPTIONS is an export options
# plist with the method `app-store-connect`, or `release-testing` (ad hoc: for the devices
# registered to the team, installed with `xcrun devicectl device install app`). The script exports
# an .ipa and checks it; that .ipa, as checked, is what you upload (Transporter, or
# `xcrun altool --upload-app`) or install, so it never uploads itself, whatever the plist's
# `destination`. Optional:
#   DENREI_BUILD_NUMBER  the build number (CFBundleVersion) of the app and every extension;
#                        App Store Connect wants a higher one for each upload of a version
#   DENREI_ASC_KEY_PATH, DENREI_ASC_KEY_ID, DENREI_ASC_ISSUER_ID
#                        an App Store Connect API key, for signing without an account in Xcode
# The bundle IDs, App Groups and gateways come from ios/Config/Local.xcconfig, as in any build.
#
# Before archiving it refuses the example values (team, bundle IDs, gateway), a denrei-rtc built
# for tests or from other dependencies, Release settings meant for Debug, a missing app icon,
# and third-party notices out of date (scripts/third-party-notices.py --check). The archive is
# signed for development; the export signs it for distribution. Both are checked: every bundle
# has the same version and a privacy manifest, the app declares its encryption, usage strings
# and Bonjour service and carries this checkout's third-party notices, and no code has a test
# switch or a Debug-only hook; the export's signatures also verify, by an Apple distribution
# identity, with the production APNs environment and no get-task-allow. The build number is the one given: the export never
# changes it. --verify runs the checks on an archive (without the signature checks) or on an
# exported .ipa. The output directory (by default ios/build/release) gets Denrei.xcarchive and
# export/.
set -euo pipefail

ios=$(cd "$(dirname "$0")/.." && pwd)
root=$(cd "$ios/.." && pwd)
placeholder_team=ABCDE12345
extensions=(DenreiNotificationContent DenreiNotificationService DenreiShare DenreiWidgets)

fail() { echo "error: $*" >&2; exit 1; }
plist() { /usr/libexec/PlistBuddy -c "Print :$2" "$1" 2>/dev/null; }
# A value of a given type at a plutil key path (an array's is its count, a dictionary's its keys);
# nothing if the path is missing or of another type.
typed() { plutil -extract "$2" raw -expect "$3" -o - "$1" 2>/dev/null || true; }
# A scalar at a plutil key path as its XML element, such as <false/> or <string>…</string>, its
# lines joined, so the type and every character count; nothing if the path is missing.
value() { plutil -extract "$2" xml1 -o - "$1" 2>/dev/null | sed '1,3d;$d' | paste -sd ' ' - || true; }
# Sets a key of a plist, whether it is there or not.
plist_set() { /usr/libexec/PlistBuddy -c "Delete :$2" "$1" >/dev/null 2>&1 || true; /usr/libexec/PlistBuddy -c "Add :$2 $3 $4" "$1"; }
absolute() { (cd "$(dirname "$1")" && printf '%s/%s\n' "$(pwd)" "$(basename "$1")"); }
# A scratch directory of this run, removed when it ends.
scratch=$(mktemp -d "${TMPDIR:-/tmp}/denrei-archive.XXXXXX")
trap 'rm -rf "${scratch:?}"' EXIT

# Whether a privacy manifest declares `category` with `reason`.
declares() {
  local manifest=$1 category=$2 reason=$3 i=0 j
  while plist "$manifest" "NSPrivacyAccessedAPITypes:$i" >/dev/null; do
    if [[ "$(plist "$manifest" "NSPrivacyAccessedAPITypes:$i:NSPrivacyAccessedAPIType")" == "$category" ]]; then
      j=0
      while plist "$manifest" "NSPrivacyAccessedAPITypes:$i:NSPrivacyAccessedAPITypeReasons:$j" >/dev/null; do
        [[ "$(plist "$manifest" "NSPrivacyAccessedAPITypes:$i:NSPrivacyAccessedAPITypeReasons:$j")" == "$reason" ]] && return 0
        j=$((j + 1))
      done
    fi
    i=$((i + 1))
  done
  return 1
}

# The checks of a Denrei.app; with `signed` yes, also its distribution signature.
verify_app() {
  local app=$1 signed=$2 work=$3
  [[ -d "$app" ]] || fail "no app at $app"
  local version build
  version=$(plist "$app/Info.plist" CFBundleShortVersionString) || fail "Denrei.app has no version"
  build=$(plist "$app/Info.plist" CFBundleVersion) || fail "Denrei.app has no build number"
  local bundles=("$app") name
  for name in "${extensions[@]}"; do
    [[ -d "$app/PlugIns/$name.appex" ]] || fail "Denrei.app lacks $name.appex"
    bundles+=("$app/PlugIns/$name.appex")
  done

  local b exe code pair
  for b in "${bundles[@]}"; do
    name=$(basename "$b")
    [[ "$(plist "$b/Info.plist" CFBundleShortVersionString)" == "$version" ]] ||
      fail "$name: version $(plist "$b/Info.plist" CFBundleShortVersionString), not the app's $version"
    [[ "$(plist "$b/Info.plist" CFBundleVersion)" == "$build" ]] ||
      fail "$name: build $(plist "$b/Info.plist" CFBundleVersion), not the app's $build"
    [[ -f "$b/PrivacyInfo.xcprivacy" ]] || fail "$name has no PrivacyInfo.xcprivacy"
    plutil -lint -s "$b/PrivacyInfo.xcprivacy" || fail "$name: PrivacyInfo.xcprivacy doesn't parse"
    [[ "$(value "$b/PrivacyInfo.xcprivacy" NSPrivacyTracking)" == "<false/>" ]] || fail "$name: NSPrivacyTracking isn't false"
    # No tracking domains, and the collected data types of App Store Connect: Device ID, then
    # Other Data Types, each not linked, not tracking, for App Functionality alone
    # (docs/spec/09-setup-and-operations.md#privacy).
    local manifest="$b/PrivacyInfo.xcprivacy" i c kind
    [[ "$(typed "$manifest" NSPrivacyTrackingDomains array)" == 0 &&
      "$(typed "$manifest" NSPrivacyCollectedDataTypes array)" == 2 ]] ||
      fail "$name: PrivacyInfo.xcprivacy must have no tracking domains and two collected data types"
    i=0
    for kind in DeviceID OtherDataTypes; do
      c=NSPrivacyCollectedDataTypes.$i
      [[ "$(typed "$manifest" "$c" dictionary | sort | tr '\n' ' ')" == "NSPrivacyCollectedDataType NSPrivacyCollectedDataTypeLinked NSPrivacyCollectedDataTypePurposes NSPrivacyCollectedDataTypeTracking " &&
        "$(value "$manifest" "$c.NSPrivacyCollectedDataType")" == "<string>NSPrivacyCollectedDataType$kind</string>" &&
        "$(value "$manifest" "$c.NSPrivacyCollectedDataTypeLinked")" == "<false/>" &&
        "$(value "$manifest" "$c.NSPrivacyCollectedDataTypeTracking")" == "<false/>" &&
        "$(typed "$manifest" "$c.NSPrivacyCollectedDataTypePurposes" array)" == 1 &&
        "$(value "$manifest" "$c.NSPrivacyCollectedDataTypePurposes.0")" == "<string>NSPrivacyCollectedDataTypePurposeAppFunctionality</string>" ]] ||
        fail "$name: PrivacyInfo.xcprivacy's collected data type $i isn't $kind, not linked, not tracking, for App Functionality"
      i=$((i + 1))
    done
    for pair in NSPrivacyAccessedAPICategoryFileTimestamp:C617.1 NSPrivacyAccessedAPICategoryUserDefaults:CA92.1 \
      NSPrivacyAccessedAPICategoryUserDefaults:1C8F.1; do
      declares "$b/PrivacyInfo.xcprivacy" "${pair%%:*}" "${pair#*:}" ||
        fail "$name: PrivacyInfo.xcprivacy doesn't declare ${pair%%:*} with ${pair#*:}"
    done
    # Xcode's Debug builds move the code into a debug dylib: never in a release.
    if [[ -n "$(find "$b" \( -name '*.debug.dylib' -o -name '__preview.dylib' \) -print -quit)" ]]; then
      fail "$name: has a debug dylib: not a Release build"
    fi
    exe="$b/$(plist "$b/Info.plist" CFBundleExecutable)"
    [[ -s "$exe" ]] || fail "$name has no executable"
    # Without it the extension stops as it starts, and an expanded approval shows nothing.
    if [[ "$name" == DenreiNotificationContent.appex ]]; then
      otool -L "$exe" | grep UserNotificationsUI.framework >/dev/null || fail "$name doesn't link UserNotificationsUI"
    fi
  done

  # Every Mach-O file in the app, extensions and frameworks included.
  local found=0
  while IFS= read -r -d '' code; do
    LC_ALL=C file -b "$code" | grep '^Mach-O' >/dev/null || continue
    found=$((found + 1))
    [[ -s "$code" && -r "$code" ]] || fail "$code can't be read"
    # denrei-rtc is linked into every executable: none may have the end-to-end switch.
    "$root/scripts/check-release-build.sh" "$code" >/dev/null || fail "$code: built with an end-to-end test feature"
    # Debug-only hooks read these from the launch environment. Each name is longer than 15
    # bytes: a shorter one may be in the code's instructions only, where this doesn't see it.
    if LC_ALL=C grep -aqE 'DENREI_PAIR_LINK|DENREI_OPEN_SESSION|DENREI_DEMO_SCREENS' "$code"; then
      fail "$code: has a Debug-only hook: not a Release build"
    fi
  done < <(find "$app" -type f -print0)
  (( found >= ${#bundles[@]} )) || fail "found $found executables in Denrei.app, fewer than its ${#bundles[@]} bundles"

  [[ -f "$app/ThirdPartyNotices.txt" ]] && cmp -s "$app/ThirdPartyNotices.txt" "$ios/Denrei/Resources/ThirdPartyNotices.txt" ||
    fail "Denrei.app's ThirdPartyNotices.txt is missing or not this checkout's"

  local info="$app/Info.plist" key
  [[ "$(plist "$info" ITSAppUsesNonExemptEncryption)" == true ]] || fail "Denrei.app: ITSAppUsesNonExemptEncryption isn't true"
  [[ "$(plist "$info" DenreiPushEnvironment)" == production ]] || fail "Denrei.app: DenreiPushEnvironment isn't production"
  plist "$info" NSBonjourServices | grep '_denrei\._tcp' >/dev/null || fail "Denrei.app: NSBonjourServices lacks _denrei._tcp"
  for key in NSCameraUsageDescription NSMicrophoneUsageDescription NSSpeechRecognitionUsageDescription \
    NSLocalNetworkUsageDescription NSFaceIDUsageDescription; do
    [[ -n "$(plist "$info" "$key")" ]] || fail "Denrei.app: no $key"
  done

  if [[ "$signed" == yes ]]; then
    codesign --verify --deep --strict "$app" || fail "Denrei.app: the signature doesn't verify"
    for b in "${bundles[@]}"; do
      name=$(basename "$b")
      codesign -d --verbose=2 "$b" 2>&1 | grep -E '^Authority=(Apple Distribution|iPhone Distribution):' >/dev/null ||
        fail "$name: not signed by an Apple distribution identity"
      codesign -d --entitlements - --xml "$b" >"$work/entitlements.plist" 2>/dev/null ||
        fail "$name: can't read its entitlements"
      [[ -s "$work/entitlements.plist" ]] || fail "$name: no entitlements"
      [[ "$(plist "$work/entitlements.plist" get-task-allow)" != true ]] ||
        fail "$name: get-task-allow is on: signed for development, not distribution"
    done
    codesign -d --entitlements - --xml "$app" >"$work/entitlements.plist" 2>/dev/null
    [[ "$(plist "$work/entitlements.plist" aps-environment)" == production ]] ||
      fail "Denrei.app: aps-environment isn't production"
  fi
  echo "Denrei.app $version ($build) and ${#extensions[@]} extensions check out$([[ "$signed" == yes ]] && echo ", signed for distribution")"
}

verify_archive() {
  local archive=$1
  [[ -d "$archive/Products/Applications/Denrei.app" ]] || fail "$archive has no Products/Applications/Denrei.app"
  echo -n "$archive: "
  verify_app "$archive/Products/Applications/Denrei.app" no "$scratch"
}

verify_ipa() {
  local ipa=$1 work
  work=$(mktemp -d "$scratch/ipa.XXXXXX")
  ditto -x -k "$ipa" "$work/unzipped" || fail "$ipa doesn't unzip"
  echo -n "$ipa: "
  verify_app "$work/unzipped/Payload/Denrei.app" yes "$work"
}

if [[ "${1:-}" == --verify ]]; then
  [[ $# -eq 2 ]] || fail "usage: $0 --verify <Denrei.xcarchive or Denrei.ipa>"
  # The app's notices are compared with the checkout's, which must be up to date.
  "$root/scripts/third-party-notices.py" --check --app ios || fail "the third-party notices are out of date"
  case "$2" in
    *.ipa) verify_ipa "$(absolute "$2")" ;;
    *) verify_archive "$(absolute "${2%/}")" ;;
  esac
  exit 0
fi

# What an archive needs, all given, none an example.
team=${DEVELOPMENT_TEAM:-}
[[ -n "$team" ]] || fail "set DEVELOPMENT_TEAM to your Apple Developer team ID"
[[ "$team" != "$placeholder_team" ]] || fail "DEVELOPMENT_TEAM is the example team $placeholder_team: use your own"
[[ "$team" =~ ^[A-Z0-9]{10}$ ]] || fail "DEVELOPMENT_TEAM ($team) isn't a team ID (ten letters and digits)"
options=${DENREI_EXPORT_OPTIONS:-}
[[ -n "$options" ]] || fail "set DENREI_EXPORT_OPTIONS to an export options plist (method app-store-connect or release-testing)"
[[ -f "$options" ]] || fail "no export options plist at $options"
options=$(absolute "$options")
plutil -lint -s "$options" || fail "$options doesn't parse"
method=$(plist "$options" method || true)
[[ "$method" == app-store-connect || "$method" == app-store || "$method" == release-testing || "$method" == ad-hoc ]] ||
  fail "$options: method is '${method:-none}', not app-store-connect or release-testing"
options_team=$(plist "$options" teamID || true)
[[ -z "$options_team" || "$options_team" == "$team" ]] || fail "$options: teamID $options_team, not $team"
# Taken now: the plist may be in the output directory, which is cleared below. Exported here,
# and the build number kept.
export_options="$scratch/ExportOptions.plist"
cp "$options" "$export_options"
plist_set "$export_options" destination string export
plist_set "$export_options" manageAppVersionAndBuildNumber bool false
build_number=${DENREI_BUILD_NUMBER:-}
[[ -z "$build_number" || "$build_number" =~ ^[0-9]+(\.[0-9]+){0,2}$ ]] ||
  fail "DENREI_BUILD_NUMBER ($build_number) must be one to three numbers separated by periods"
auth=()
if [[ -n "${DENREI_ASC_KEY_PATH:-}${DENREI_ASC_KEY_ID:-}${DENREI_ASC_ISSUER_ID:-}" ]]; then
  [[ -f "${DENREI_ASC_KEY_PATH:-}" && -n "${DENREI_ASC_KEY_ID:-}" && -n "${DENREI_ASC_ISSUER_ID:-}" ]] ||
    fail "an App Store Connect API key needs DENREI_ASC_KEY_PATH (an existing file), DENREI_ASC_KEY_ID and DENREI_ASC_ISSUER_ID"
  auth=(-authenticationKeyPath "$(absolute "$DENREI_ASC_KEY_PATH")" -authenticationKeyID "$DENREI_ASC_KEY_ID"
    -authenticationKeyIssuerID "$DENREI_ASC_ISSUER_ID")
fi
out=${1:-"$ios/build/release"}
mkdir -p "$out"
out=$(cd "$out" && pwd)

# The denrei-rtc the app links: the default one, without test features.
[[ -z "${DENREI_RTC_XCFRAMEWORK+set}" ]] || fail "DENREI_RTC_XCFRAMEWORK is set: release builds link ios/build/DenreiRtc.xcframework"
rtc="$ios/build/DenreiRtc.xcframework/ios-arm64/libdenrei_rtc.a"
[[ -s "$rtc" ]] || fail "no $rtc: run scripts/build-rtc-xcframework.sh"
"$root/scripts/check-release-build.sh" "$rtc" >/dev/null || fail "$rtc was built with an end-to-end test feature"

# The licenses the app shows (Settings, Acknowledgements) match the crates of denrei-rtc: the
# notices are up to date, and the library was built from the same Cargo.lock and manifests.
"$root/scripts/third-party-notices.py" --check --app ios || fail "the third-party notices are out of date"
stamp="$ios/build/DenreiRtc.inputs.sha256"
inputs=$("$root/scripts/third-party-notices.py" --inputs-digest)
[[ -f "$stamp" && "$(<"$stamp")" == "$inputs" ]] ||
  fail "ios/build/DenreiRtc.xcframework wasn't built from this checkout's Cargo.lock and manifests: run scripts/build-rtc-xcframework.sh"

# The app icon: a 1024x1024 image.
icon="$ios/Denrei/Resources/Assets.xcassets/AppIcon.appiconset"
icon_file=$(plutil -extract images.0.filename raw -o - "$icon/Contents.json" 2>/dev/null || true)
[[ -n "$icon_file" && -f "$icon/$icon_file" ]] || fail "the app icon has no image: add a 1024x1024 PNG to $icon"
[[ "$(sips -g format -g pixelWidth -g pixelHeight "$icon/$icon_file" 2>/dev/null |
  awk '/format|pixel(Width|Height)/ { printf "%s ", $2 }')" == "png 1024 1024 " ]] ||
  fail "the app icon $icon_file isn't a 1024x1024 PNG"

cd "$ios"
xcodegen generate --quiet
settings=$(xcodebuild -project Denrei.xcodeproj -target Denrei -configuration Release -showBuildSettings \
  DEVELOPMENT_TEAM="$team" 2>/dev/null)
setting() { awk -v k="$1" '$1 == k && $2 == "=" { sub(/^[^=]*= /, ""); print; exit }' <<<"$settings"; }
[[ " $(setting SWIFT_ACTIVE_COMPILATION_CONDITIONS) " != *" DEBUG "* ]] || fail "the Release configuration sets DEBUG"
[[ "$(setting ENABLE_TESTABILITY)" != YES ]] || fail "the Release configuration enables testability"
prefix=$(setting DENREI_BUNDLE_PREFIX)
gateway=$(setting DENREI_GATEWAY_URL)
[[ -n "$prefix" && "$prefix" != com.example.* ]] ||
  fail "the bundle ID is the example ${prefix:-(none)}: set DENREI_BUNDLE_PREFIX in ios/Config/Local.xcconfig"
[[ "$gateway" =~ ^https://[^/]+ ]] || fail "the production gateway ($gateway) isn't an https URL"
gateway_host=${gateway#https://}
gateway_host=${gateway_host%%/*}
[[ "$gateway_host" != *.invalid && "$gateway_host" != *example* ]] ||
  fail "the production gateway is the example $gateway: set DENREI_GATEWAY_URL_PRODUCTION in ios/Config/Local.xcconfig"

archive="$out/Denrei.xcarchive"
rm -rf "${archive:?}" "${out:?}/export"
xcodebuild archive -project Denrei.xcodeproj -scheme Denrei -configuration Release \
  -destination 'generic/platform=iOS' -archivePath "$archive" \
  -allowProvisioningUpdates ${auth[@]+"${auth[@]}"} \
  DEVELOPMENT_TEAM="$team" ${build_number:+CURRENT_PROJECT_VERSION="$build_number"}
verify_archive "$archive"

# Exported, signed for distribution, and checked as it will be uploaded.
xcodebuild -exportArchive -archivePath "$archive" -exportOptionsPlist "$export_options" -exportPath "$out/export" \
  -allowProvisioningUpdates ${auth[@]+"${auth[@]}"}
ipa=$(find "$out/export" -maxdepth 1 -name '*.ipa' -print -quit)
[[ -n "$ipa" ]] || fail "the export made no .ipa"
verify_ipa "$ipa"
echo "exported $ipa (bundle ID $prefix, gateway $gateway): upload this file with Transporter or xcrun altool"
