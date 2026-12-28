#!/usr/bin/env bash
# Builds the Rust code of the iPhone's app, denrei-rtc, denrei-app and denrei-device in one static library
# (daemon/crates/denrei-ios), for iOS devices, the simulator and macOS (arm64), and wraps them in an
# xcframework with their C headers (docs/adr/0012-webrtc-with-str0m.md,
# docs/adr/0033-one-app-core-in-rust.md). DenreiKit links it as the binary target DenreiRtc
# (ios/DenreiKit/Package.swift): the app takes the iOS slices, and `swift test` and
# denrei-swift-dev on the Mac take the macOS one.
#
#   scripts/build-rtc-xcframework.sh [output.xcframework]
#
# The default output is ios/build/DenreiRtc.xcframework, where DenreiKit looks for it; build it before
# `swift build`, `swift test`, xcodegen or xcodebuild, and again after one of the crates changes. The
# library is built with `cargo rustc --crate-type staticlib`, so it gets full LTO; it is
# optimized for size and keeps panic = "unwind", because panics are caught at the ABI.
# DENREI_RTC_OPT_LEVEL=s trades about 0.4 MB for speed. denrei-app and the JSON it reads and
# writes have "s" already: every message of a Mac goes through them, and that halves the time they
# take for about 0.3 MB. DENREI_RTC_FEATURES passes Cargo features to every slice, for test builds
# only (scripts/internet-e2e.py says which): it needs an output of its own, so the default output,
# the one the app links, never has them. Cargo builds into CARGO_TARGET_DIR if it is set,
# daemon/target otherwise; the script passes that directory to Cargo explicitly and packages only
# archives that this run built. Next to the output it writes <name>.inputs.sha256, the digest of
# the toolchain, daemon/Cargo.lock and the manifests it was built from
# (scripts/third-party-notices.py --inputs-digest), which ios/scripts/archive.sh checks.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
out=${1:-"$root/ios/build/DenreiRtc.xcframework"}
target_dir=${CARGO_TARGET_DIR:-"$root/daemon/target"}
work="$target_dir/rtc-xcframework"
stamp="${out%.xcframework}.inputs.sha256"
targets=(aarch64-apple-ios aarch64-apple-ios-sim aarch64-apple-darwin)
features=()
if [[ -n "${DENREI_RTC_FEATURES:-}" ]]; then
  if [[ $# -eq 0 ]]; then
    echo "error: DENREI_RTC_FEATURES is for test builds: give them an output of their own" >&2
    exit 1
  fi
  features=(--features "$DENREI_RTC_FEATURES")
fi

export IPHONEOS_DEPLOYMENT_TARGET=${IPHONEOS_DEPLOYMENT_TARGET:-26.0}
export MACOSX_DEPLOYMENT_TARGET=${MACOSX_DEPLOYMENT_TARGET:-26.0}
export CARGO_PROFILE_RELEASE_OPT_LEVEL=${DENREI_RTC_OPT_LEVEL:-z}
export CARGO_PROFILE_RELEASE_LTO=true
export CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1
export CARGO_PROFILE_RELEASE_PANIC=unwind
core=()
for crate in denrei-app serde_json; do core+=(--config "profile.release.package.$crate.opt-level=\"s\""); done

archive() { printf '%s/%s/release/libdenrei_ios.a' "$target_dir" "$1"; }

# Taken before the build, so a manifest that changes meanwhile makes the stamp stale.
rm -f "$stamp"
inputs=$("$root/scripts/third-party-notices.py" --inputs-digest)
for t in "${targets[@]}"; do
  # A stale archive must not survive a failed or redirected build.
  rm -f "$(archive "$t")"
  cargo rustc --manifest-path "$root/daemon/Cargo.toml" --target-dir "$target_dir" --locked \
    -p denrei-ios --release --lib --crate-type staticlib --target "$t" "${core[@]}" \
    ${features[@]+"${features[@]}"}
  if [[ ! -s "$(archive "$t")" ]]; then
    echo "error: cargo didn't produce $(archive "$t")" >&2
    exit 1
  fi
done

rm -rf "$work" "$out"
mkdir -p "$work/include"
cp "$root/daemon/crates/denrei-rtc/include/denrei_rtc.h" "$root"/daemon/crates/denrei-ios/include/*.h "$work/include/"
cat > "$work/include/module.modulemap" <<'MAP'
module DenreiRtc {
    header "denrei_rtc.h"
    header "denrei_app.h"
    header "denrei_device.h"
    export *
}
MAP

args=()
for t in "${targets[@]}"; do
  args+=(-library "$(archive "$t")" -headers "$work/include")
done
mkdir -p "$(dirname "$out")"
xcodebuild -create-xcframework "${args[@]}" -output "$out"
printf '%s\n' "$inputs" > "$stamp"

for t in "${targets[@]}"; do
  printf '%s: %s bytes\n' "$t" "$(stat -f %z "$(archive "$t")")"
done
echo "wrote $out"
