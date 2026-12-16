#!/usr/bin/env bash
# Updates the string catalogs with the strings the compiler found in the code: new ones are
# added (to translate), and ones no longer in the code are removed, or marked stale if they
# were translated.
#
#   ios/scripts/sync-strings.sh [--check] [--mac] <derived data directory>
#
# after building the app for the simulator (with --mac, the Mac app), Debug, into that
# directory:
#
#   xcodebuild build -project ios/RCA.xcodeproj -scheme RCA -destination 'generic/platform=iOS Simulator' \
#     -derivedDataPath <derived data directory>
#   xcodebuild build -project mac/RCAMac.xcodeproj -scheme RCAMac -derivedDataPath <derived data directory>
#
# --check changes nothing, and fails if a catalog is out of date.
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
check=no
app=ios
while [[ "${1:-}" == --* ]]; do
  case "$1" in
    --check) check=yes ;;
    --mac) app=mac ;;
    *) break ;;
  esac
  shift
done
[[ $# -eq 1 && -d "$1" ]] || { echo "usage: $0 [--check] [--mac] <derived data directory>" >&2; exit 2; }
products="$1/Build/Intermediates.noindex"
scratch=$(mktemp -d "${TMPDIR:-/tmp}/rca-strings.XXXXXX")
trap 'rm -rf "${scratch:?}"' EXIT

# Each target's build directory, and its catalog.
catalogs=(
  "RCA.build/Debug-iphonesimulator/RCA.build|RCA/Resources/Localizable.xcstrings"
  "RCA.build/Debug-iphonesimulator/RCAWidgets.build|RCAWidgets/Localizable.xcstrings"
  "RCA.build/Debug-iphonesimulator/RCAShare.build|RCAShare/Localizable.xcstrings"
  "RCA.build/Debug-iphonesimulator/RCANotificationContent.build|RCANotificationContent/Localizable.xcstrings"
  "RCA.build/Debug-iphonesimulator/RCANotificationService.build|RCANotificationService/Localizable.xcstrings"
  "RCAKit.build/Debug-iphonesimulator/RCAKit.build|RCAKit/Sources/RCAKit/Localizable.xcstrings"
)
if [[ $app == mac ]]; then
  catalogs=(
    "RCAMac.build/Debug/RCAMac.build|RCAMac/Resources/Localizable.xcstrings"
    "RCAControl.build/Debug/RCAControl.build|RCAControl/Sources/RCAControl/Localizable.xcstrings"
  )
fi
# This Mac's architecture: a Debug build always has it.
arch=$(uname -m)

status=0
for entry in "${catalogs[@]}"; do
  from="$products/${entry%%|*}"
  catalog="$root/$app/${entry#*|}"
  objects="$from/Objects-normal/$arch"
  # The source files of the last build, one a line.
  sources=("$objects"/*.SwiftFileList)
  [[ -f "${sources[0]}" ]] || { echo "no $arch build in $from: build the app into $1 first" >&2; exit 1; }
  sed 's/\\\(.\)/\1/g' "${sources[0]}" > "$scratch/sources"
  data=()
  while IFS= read -r -d '' file; do
    # One of a source file that has left the target since is an earlier build's.
    source=$(plutil -extract source raw -o - "$file") || { echo "$file: names no source" >&2; exit 1; }
    grep -Fxq -- "$source" "$scratch/sources" || continue
    data+=("$file")
  done < <(find "$objects" -name '*.stringsdata' -print0 2>/dev/null)
  [[ ${#data[@]} -gt 0 ]] || { echo "no strings in $from: build the app into $1 first" >&2; exit 1; }
  copy="$scratch/Localizable.xcstrings"
  cp "$catalog" "$copy"
  xcrun xcstringstool sync "$copy" --stringsdata "${data[@]}"
  if cmp -s "$copy" "$catalog"; then continue; fi
  if [[ $check == yes ]]; then
    echo "$app/${entry#*|} is out of date: run ios/scripts/sync-strings.sh" >&2
    diff -u "$catalog" "$copy" >&2 || true
    status=1
  else
    cp "$copy" "$catalog"
    echo "updated $app/${entry#*|}"
  fi
done
exit $status
