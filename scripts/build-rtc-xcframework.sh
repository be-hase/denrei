#!/usr/bin/env bash
# Builds rca-rtc as a static library for iOS devices and the simulator (arm64), and wraps both
# in an xcframework with its C header (docs/adr/0012-webrtc-with-str0m.md).
#
#   scripts/build-rtc-xcframework.sh [output.xcframework]
#
# The default output is ios/build/RcaRtc.xcframework. The library is built with
# `cargo rustc --crate-type staticlib`, so it gets full LTO; it is optimized for size and
# keeps panic = "unwind", because rca-rtc catches panics at its ABI. RCA_RTC_OPT_LEVEL=s trades
# about 0.4 MB for speed.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
out=${1:-"$root/ios/build/RcaRtc.xcframework"}
work="$root/daemon/target/rtc-xcframework"
targets=(aarch64-apple-ios aarch64-apple-ios-sim)

export IPHONEOS_DEPLOYMENT_TARGET=${IPHONEOS_DEPLOYMENT_TARGET:-26.0}
export CARGO_PROFILE_RELEASE_OPT_LEVEL=${RCA_RTC_OPT_LEVEL:-z}
export CARGO_PROFILE_RELEASE_LTO=true
export CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1
export CARGO_PROFILE_RELEASE_PANIC=unwind

for t in "${targets[@]}"; do
  cargo rustc --manifest-path "$root/daemon/Cargo.toml" -p rca-rtc --release --lib \
    --crate-type staticlib --target "$t"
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
  lib="$root/daemon/target/$t/release/librca_rtc.a"
  args+=(-library "$lib" -headers "$work/include")
done
mkdir -p "$(dirname "$out")"
xcodebuild -create-xcframework "${args[@]}" -output "$out"

for t in "${targets[@]}"; do
  printf '%s: %s bytes\n' "$t" "$(stat -f %z "$root/daemon/target/$t/release/librca_rtc.a")"
done
echo "wrote $out"
