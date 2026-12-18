#!/usr/bin/env bash
# Checks that a release build of denrei has no test switch: neither the `e2e-unsignaled-classes`
# feature, which lets the internet path use loopback and private candidates, nor the
# `dev-client` feature, which lets any process of the user stand in for a device over the
# control socket, may be in a binary that ships.
#
#   scripts/check-release-build.sh [path/to/denrei ...]
#
# Without arguments it builds `cargo build --release -p denrei` and checks that binary. It also
# checks that the scripts that build what ships never turn either feature on. With
# DENREI_CHECK_E2E_BINARY set to a binary built with one of them, it first checks that the test
# would find the switch there, so a passing check means something. Each path must be a
# readable Mach-O file (thin or universal) or a static library archive: anything else, or a
# file it can't read through, fails the check.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
# Strings only a build with a feature contains: for e2e-unsignaled-classes, the configuration
# key and the dev-client's internet flag; for dev-client, the control socket's marker
# (denrei-daemon's DEV_CLIENT_BUILD, kept whatever the log level), its startup warning and the
# subcommand's help.
markers=(
  e2e_allow_unsignaled_classes
  "End-to-end test builds only"
  "denrei build with the dev-client feature: not for release"
  "development clients accepted (dev-client feature)"
  "Development builds with the dev-client feature only"
)

fail() {
  echo "$1" >&2
  exit 1
}

# The first bytes of a Mach-O file (64-bit, either byte order), a universal binary, or an
# `ar` archive.
check_binary() {
  local bin=$1 magic
  [[ -f "$bin" && -r "$bin" && -s "$bin" ]] || fail "$bin: not a readable, non-empty file"
  magic=$(LC_ALL=C od -An -N8 -tx1 "$bin" | tr -d ' \n') || fail "$bin: can't be read"
  case "$magic" in
    cffaedfe* | feedfacf* | cafebabe* | 213c617263683e0a) ;;
    *) fail "$bin: neither a Mach-O file nor a static library" ;;
  esac
}

# Exits 0 when `bin` has a marker, 1 when it has none; a failed read ends the check.
has_switch() {
  local bin=$1 m status
  check_binary "$bin"
  for m in "${markers[@]}"; do
    status=0
    LC_ALL=C grep -aqF -- "$m" "$bin" || status=$?
    case $status in
      0)
        echo "$bin: contains \"$m\"" >&2
        return 0
        ;;
      1) ;;
      *) fail "$bin: can't be read through" ;;
    esac
  done
  return 1
}

if [[ -n "${DENREI_CHECK_E2E_BINARY:-}" ]]; then
  if ! has_switch "$DENREI_CHECK_E2E_BINARY"; then
    echo "the check finds no switch in $DENREI_CHECK_E2E_BINARY, an e2e build: it checks nothing" >&2
    exit 1
  fi
fi

# The release build scripts build plain `-p denrei` and denrei-rtc, with no test features.
scripts=("$root"/mac/scripts/*.sh "$root"/ios/scripts/*.sh "$root"/scripts/build-rtc-xcframework.sh)
for script in "${scripts[@]}"; do
  [[ -f "$script" && -r "$script" ]] || fail "$script: missing"
  status=0
  grep -nE -- 'e2e-unsignaled-classes|dev-client|--all-features' "$script" || status=$?
  case $status in
    0) fail "$script turns on a test feature" ;;
    1) ;;
    *) fail "$script: can't be read" ;;
  esac
done

bins=("$@")
if [[ ${#bins[@]} -eq 0 ]]; then
  target_dir=${CARGO_TARGET_DIR:-"$root/daemon/target"}
  cargo build --release -p denrei --manifest-path "$root/daemon/Cargo.toml" --target-dir "$target_dir"
  bins=("$target_dir/release/denrei")
fi
for bin in "${bins[@]}"; do
  if has_switch "$bin"; then
    echo "$bin was built with a test feature (e2e-unsignaled-classes or dev-client): not for release" >&2
    exit 1
  fi
  echo "$bin: no test switch"
done
