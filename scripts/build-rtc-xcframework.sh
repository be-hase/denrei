#!/usr/bin/env bash
# Builds rca-rtc as a static library for iOS devices and the simulator (arm64), and wraps both
# in an xcframework with its C header (docs/adr/0012-webrtc-with-str0m.md).
#
#   scripts/build-rtc-xcframework.sh [output.xcframework]
#
# The default output is ios/build/RcaRtc.xcframework. The library is built with
# `cargo rustc --crate-type staticlib`, so it gets full LTO; it is optimized for size and
# keeps panic = "unwind", because rca-rtc catches panics at its ABI. RCA_RTC_OPT_LEVEL=s trades
# about 0.4 MB for speed. Cargo builds into CARGO_TARGET_DIR if it is set, daemon/target
# otherwise; the script passes that directory to Cargo explicitly and packages only archives
# that this run built.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
out=${1:-"$root/ios/build/RcaRtc.xcframework"}
target_dir=${CARGO_TARGET_DIR:-"$root/daemon/target"}
work="$target_dir/rtc-xcframework"
targets=(aarch64-apple-ios aarch64-apple-ios-sim)

export IPHONEOS_DEPLOYMENT_TARGET=${IPHONEOS_DEPLOYMENT_TARGET:-26.0}
export CARGO_PROFILE_RELEASE_OPT_LEVEL=${RCA_RTC_OPT_LEVEL:-z}
export CARGO_PROFILE_RELEASE_LTO=true
export CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1
export CARGO_PROFILE_RELEASE_PANIC=unwind

archive() { printf '%s/%s/release/librca_rtc.a' "$target_dir" "$1"; }

for t in "${targets[@]}"; do
  # A stale archive must not survive a failed or redirected build.
  rm -f "$(archive "$t")"
  cargo rustc --manifest-path "$root/daemon/Cargo.toml" --target-dir "$target_dir" \
    -p rca-rtc --release --lib --crate-type staticlib --target "$t"
  if [[ ! -s "$(archive "$t")" ]]; then
    echo "error: cargo didn't produce $(archive "$t")" >&2
    exit 1
  fi
done

rm -rf "$work" "$out"
mkdir -p "$work/include"
cp "$root/daemon/crates/rca-rtc/include/rca_rtc.h" "$work/include/"
cat > "$work/include/module.modulemap" <<'MAP'
module RcaRtc {
    header "rca_rtc.h"
    export *
}
MAP

args=()
for t in "${targets[@]}"; do
  args+=(-library "$(archive "$t")" -headers "$work/include")
done
mkdir -p "$(dirname "$out")"
xcodebuild -create-xcframework "${args[@]}" -output "$out"

for t in "${targets[@]}"; do
  printf '%s: %s bytes\n' "$t" "$(stat -f %z "$(archive "$t")")"
done
echo "wrote $out"
