#!/bin/sh
# Builds a universal (arm64 + x86_64) denrei for Release builds of the app, at
# mac/build/daemon/denrei (Config/Release.xcconfig bundles it from there).
#
# Needs both Rust targets: rustup target add aarch64-apple-darwin x86_64-apple-darwin
set -eu

mac="$(cd "$(dirname "$0")/.." && pwd)"
daemon="$mac/../daemon"
out="$mac/build/daemon"
target_dir="${CARGO_TARGET_DIR:-$daemon/target}"

for target in aarch64-apple-darwin x86_64-apple-darwin; do
    cargo build --release -p denrei --target "$target" --target-dir "$target_dir" \
        --manifest-path "$daemon/Cargo.toml"
done

mkdir -p "$out"
lipo -create -output "$out/denrei" \
    "$target_dir/aarch64-apple-darwin/release/denrei" \
    "$target_dir/x86_64-apple-darwin/release/denrei"
echo "$out/denrei: $(lipo -archs "$out/denrei")"
