#!/usr/bin/env bash
# Builds the iOS app from this checkout as a release, checks it and installs it on an iPhone or iPad
# over Wi-Fi (docs/spec/08-setup-and-operations.md#a-release-build-on-your-iphone).
#
#   ios/scripts/install.sh <build number>
#
# The app is what archive.sh exports for `release-testing` (ad hoc): the Release configuration, on
# the production gateway, for the devices registered to the team. It is updated in place and keeps
# its data.
#
# The device is paired with this Mac and on its network, or on a cable. It is looked for first:
# when it isn't there, nothing is built. This script never uploads anything. With more than one
# device, DENREI_DEVICE names the one to use, by its name or identifier in
# `xcrun devicectl list devices`.
#
# The build number is one to three numbers separated by periods. The team is DEVELOPMENT_TEAM, or
# the one in ios/Config/Local.xcconfig. The output goes to ios/build/install, so a build to upload,
# in ios/build/release, stays as it is.
set -euo pipefail

ios=$(cd "$(dirname "$0")/.." && pwd)
root=$(cd "$ios/.." && pwd)

fail() { echo "error: $*" >&2; exit 1; }

[[ $# -eq 1 && "$1" =~ ^[0-9]+(\.[0-9]+){0,2}$ ]] || fail "usage: $0 <build number>, such as 2 or 1.1"
build=$1
team=${DEVELOPMENT_TEAM:-$(sed -n 's/^DEVELOPMENT_TEAM *= *\([A-Z0-9]*\).*/\1/p' "$ios/Config/Local.xcconfig" 2>/dev/null || true)}
[[ -n "$team" ]] || fail "no team: set DEVELOPMENT_TEAM, here or in ios/Config/Local.xcconfig"

scratch=$(mktemp -d "${TMPDIR:-/tmp}/denrei-install.XXXXXX")
trap 'rm -rf "${scratch:?}"' EXIT

# The devices that can be reached, one a line: identifier, tab, name.
devices() {
  xcrun devicectl list devices --timeout 15 --json-output "$scratch/devices.json" >/dev/null
  /usr/bin/python3 -I - "$scratch/devices.json" "${DENREI_DEVICE:-}" <<'PY'
import json, sys
for d in json.load(open(sys.argv[1]))["result"]["devices"]:
    kind, link = d["hardwareProperties"], d["connectionProperties"]
    name = d["deviceProperties"].get("name", "")
    if kind.get("platform") == "iOS" and kind.get("reality") == "physical" and link.get("pairingState") == "paired" \
            and link.get("tunnelState") != "unavailable" and sys.argv[2] in ("", d["identifier"], name):
        print(d["identifier"], name, sep="\t")
PY
}

found=$(devices)
[[ -n "$found" ]] || fail "no iPhone or iPad can be reached from this Mac${DENREI_DEVICE:+ as \"$DENREI_DEVICE\"}: nothing was built.
Unlock it on the same network as this Mac. TestFlight is the way to one that is elsewhere"
[[ "$found" != *$'\n'* ]] || fail "more than one device: name one in DENREI_DEVICE
$found"
device=${found%%$'\t'*}
name=${found#*$'\t'}

commit=$(git -C "$root" rev-parse --short HEAD)
[[ -z "$(git -C "$root" status --porcelain)" ]] || commit="$commit with changes"
echo "== building $commit as build $build for $name"
# Always: archive.sh sees that its dependencies are this checkout's, not that its code is.
"$root/scripts/build-rtc-xcframework.sh" </dev/null

options=$scratch/ExportOptions.plist
plutil -create xml1 "$options"
plutil -insert method -string release-testing "$options"
plutil -insert teamID -string "$team" "$options"
out=$ios/build/install
DEVELOPMENT_TEAM=$team DENREI_EXPORT_OPTIONS=$options DENREI_BUILD_NUMBER=$build "$ios/scripts/archive.sh" "$out" </dev/null

ipa=$out/export/Denrei.ipa
[[ -f "$ipa" ]] || fail "no $ipa"
info=$out/Denrei.xcarchive/Products/Applications/Denrei.app/Info.plist
bundle=$(plutil -extract CFBundleIdentifier raw -o - "$info")
version=$(plutil -extract CFBundleShortVersionString raw -o - "$info")

echo "== installing on $name"
xcrun devicectl device install app --device "$device" "$ipa"
xcrun devicectl device info apps --device "$device" --bundle-id "$bundle" --json-output "$scratch/apps.json" >/dev/null
/usr/bin/python3 -I - "$scratch/apps.json" "$version" "$build" <<'PY' || fail "$name doesn't have $version ($build) afterwards"
import json, sys
apps = json.load(open(sys.argv[1]))["result"]["apps"]
sys.exit([(a["version"], a["bundleVersion"]) for a in apps] != [tuple(sys.argv[2:])])
PY
echo "Installed Denrei $version ($build), $commit, on $name"
