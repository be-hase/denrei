#!/bin/sh
# Trims the Sparkle framework the app embeds and signs its code with the app's identity. Run by
# the DenreiMac target's build phase, after the framework is copied in.
#
# - Its XPC services go: only a sandboxed app uses them, and this app isn't sandboxed.
# - Its helpers (Autoupdate, Updater.app) come signed ad hoc, and copying signs only the framework
#   itself, so they are signed here, then the framework around them, inside out, with the hardened
#   runtime (and a secure timestamp with Developer ID), as notarization wants. An export for
#   distribution signs them again; mac/scripts/release.sh checks the result either way.
set -eu

framework="${TARGET_BUILD_DIR:?}/${FRAMEWORKS_FOLDER_PATH:?}/Sparkle.framework"
if [ ! -d "$framework/Versions/B" ]; then
    echo "error: no Sparkle.framework (Versions/B) in the app at $framework"
    exit 1
fi

rm -rf "$framework/Versions/B/XPCServices" "$framework/XPCServices"

if [ "${CODE_SIGNING_ALLOWED:-NO}" = "YES" ] && [ -n "${EXPANDED_CODE_SIGN_IDENTITY:-}" ]; then
    timestamp="--timestamp=none"
    case "${EXPANDED_CODE_SIGN_IDENTITY_NAME:-}" in
        "Developer ID"*) timestamp="--timestamp" ;;
    esac
    for code in "$framework/Versions/B/Autoupdate" "$framework/Versions/B/Updater.app" "$framework"; do
        codesign --force --options runtime "$timestamp" --sign "$EXPANDED_CODE_SIGN_IDENTITY" "$code"
    done
fi
