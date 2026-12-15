#!/bin/sh
# Copies the rca binary into the app at Contents/Helpers/rca, and signs it with the app's
# identity. Run by the RCAMac target's build phase; the binary is RCA_DAEMON_BINARY.
# The binary must contain every architecture the app is built for (ARCHS): Release builds
# fail otherwise, Debug builds warn. scripts/build-universal-daemon.sh makes one for both.
set -eu

src="${RCA_DAEMON_BINARY:?}"
helpers="${TARGET_BUILD_DIR:?}/${CONTENTS_FOLDER_PATH:?}/Helpers"
dest="$helpers/rca"

if [ ! -x "$src" ]; then
    msg="no rca binary at $src. Build it with ${RCA_DAEMON_HOWTO:-(cd daemon && cargo build --release)}, or set RCA_DAEMON_BINARY."
    if [ "${RCA_DAEMON_REQUIRED:-YES}" = "YES" ]; then
        echo "error: $msg"
        exit 1
    fi
    echo "warning: $msg The app will say the daemon isn't bundled."
    rm -f "$dest"
    exit 0
fi

# Every architecture of the app, in the binary too.
have=" $(lipo -archs "$src" 2>/dev/null || echo unknown) "
missing=""
for arch in ${ARCHS:?}; do
    case "$have" in
        *" $arch "*) ;;
        *) missing="$missing $arch" ;;
    esac
done
if [ -n "$missing" ]; then
    msg="$src lacks the app's architecture(s)$missing (it has:${have% }). Build a universal one with mac/scripts/build-universal-daemon.sh."
    if [ "${RCA_DAEMON_REQUIRED:-YES}" = "YES" ]; then
        echo "error: $msg"
        exit 1
    fi
    echo "warning: $msg"
fi

# A binary built with an end-to-end test feature never ships: Release builds fail,
# others warn.
here=$(cd "$(dirname "$0")" && pwd)
if ! "$here/../../scripts/check-release-build.sh" "$src" >/dev/null; then
    msg="$src was built with an end-to-end test feature. Build it without features."
    if [ "${CONFIGURATION:-}" = "Release" ]; then
        echo "error: $msg"
        exit 1
    fi
    echo "warning: $msg"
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
