#!/bin/sh
# Copies the denrei binary into the app at Contents/Helpers/denrei, and signs it with the app's
# identity. Run by the DenreiMac target's build phase; the binary is DENREI_DAEMON_BINARY.
# The binary must contain every architecture the app is built for (ARCHS): Release builds
# fail otherwise, Debug builds warn. scripts/build-universal-daemon.sh makes one for both.
set -eu

src="${DENREI_DAEMON_BINARY:?}"
helpers="${TARGET_BUILD_DIR:?}/${CONTENTS_FOLDER_PATH:?}/Helpers"
dest="$helpers/denrei"

if [ ! -x "$src" ]; then
    msg="no denrei binary at $src. Build it with ${DENREI_DAEMON_HOWTO:-(cd daemon && cargo build --release)}, or set DENREI_DAEMON_BINARY."
    if [ "${DENREI_DAEMON_REQUIRED:-YES}" = "YES" ]; then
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
    if [ "${DENREI_DAEMON_REQUIRED:-YES}" = "YES" ]; then
        echo "error: $msg"
        exit 1
    fi
    echo "warning: $msg"
fi

# A binary built with a test feature (end-to-end or development client) never ships:
# Release builds fail, others warn.
here=$(cd "$(dirname "$0")" && pwd)
if ! "$here/../../scripts/check-release-build.sh" "$src" >/dev/null; then
    msg="$src was built with a test feature. Build it without features."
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
        --identifier "${PRODUCT_BUNDLE_IDENTIFIER:?}.denrei" \
        --sign "$EXPANDED_CODE_SIGN_IDENTITY" "$dest"
fi
