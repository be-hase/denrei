#!/bin/sh
# Copies the rca binary into the app at Contents/Helpers/rca, and signs it with the app's
# identity. Run by the RCAMac target's build phase; the binary is RCA_DAEMON_BINARY.
#
# TODO(M12, release packaging): bundle a universal (arm64 + x86_64) binary, made with
# `lipo` from two `cargo build --release --target ...` builds.
set -eu

src="${RCA_DAEMON_BINARY:?}"
helpers="${TARGET_BUILD_DIR:?}/${CONTENTS_FOLDER_PATH:?}/Helpers"
dest="$helpers/rca"

if [ ! -x "$src" ]; then
    msg="no rca binary at $src. Build it with: (cd daemon && cargo build --release), or set RCA_DAEMON_BINARY."
    if [ "${RCA_DAEMON_REQUIRED:-YES}" = "YES" ]; then
        echo "error: $msg"
        exit 1
    fi
    echo "warning: $msg The app will say the daemon isn't bundled."
    rm -f "$dest"
    exit 0
fi

mkdir -p "$helpers"
cp -f "$src" "$dest"
chmod 755 "$dest"

# Nested code is signed before the app, with the same identity and the hardened runtime.
if [ "${CODE_SIGNING_ALLOWED:-NO}" = "YES" ] && [ -n "${EXPANDED_CODE_SIGN_IDENTITY:-}" ]; then
    timestamp="--timestamp=none"
    case "${EXPANDED_CODE_SIGN_IDENTITY_NAME:-}" in
        "Developer ID"*) timestamp="--timestamp" ;;
    esac
    codesign --force --options runtime "$timestamp" \
        --identifier "${PRODUCT_BUNDLE_IDENTIFIER:?}.rca" \
        --sign "$EXPANDED_CODE_SIGN_IDENTITY" "$dest"
fi
