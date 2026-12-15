#!/usr/bin/env bash
# Checks that a release build of rca has no end-to-end switch: the `e2e-unsignaled-classes`
# feature, which lets the internet path use loopback and private candidates, must never be in
# a binary that ships.
#
#   scripts/check-release-build.sh [path/to/rca ...]
#
# Without arguments it builds `cargo build --release -p rca` and checks that binary. It also
# checks that the scripts that build what ships never turn the feature on. With
# RCA_CHECK_E2E_BINARY set to a binary built with the feature, it first checks that the test
# would find the switch there, so a passing check means something.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
# Strings only a build with the feature contains: the configuration key and the
# dev-client's internet flag.
markers=(e2e_allow_unsignaled_classes "End-to-end test builds only")

has_switch() {
  local bin=$1 m
  for m in "${markers[@]}"; do
    if LC_ALL=C grep -aqF -- "$m" "$bin"; then
      echo "$bin: contains \"$m\"" >&2
      return 0
    fi
  done
  return 1
}

if [[ -n "${RCA_CHECK_E2E_BINARY:-}" ]]; then
  if ! has_switch "$RCA_CHECK_E2E_BINARY" 2>/dev/null; then
    echo "the check finds no switch in $RCA_CHECK_E2E_BINARY, an e2e build: it checks nothing" >&2
    exit 1
  fi
fi

# The release build scripts build plain `-p rca`, with no features.
for script in "$root"/mac/scripts/*.sh "$root"/scripts/build-rtc-xcframework.sh; do
  if grep -nE -- 'e2e-unsignaled-classes|--all-features' "$script"; then
    echo "$script turns on a test feature" >&2
    exit 1
  fi
done

bins=("$@")
if [[ ${#bins[@]} -eq 0 ]]; then
  target_dir=${CARGO_TARGET_DIR:-"$root/daemon/target"}
  cargo build --release -p rca --manifest-path "$root/daemon/Cargo.toml" --target-dir "$target_dir"
  bins=("$target_dir/release/rca")
fi
for bin in "${bins[@]}"; do
  if has_switch "$bin"; then
    echo "$bin was built with the e2e-unsignaled-classes feature: not for release" >&2
    exit 1
  fi
  echo "$bin: no end-to-end switch"
done
