#!/usr/bin/env bash
# Publishes a release of Denrei for Mac that mac/scripts/release.sh built: the zip on GitHub
# Releases, its item in the appcast (site/appcast.xml), and the Homebrew cask
# (docs/spec/08-setup-and-operations.md#publishing-the-mac-app).
#
#   mac/scripts/publish.sh [--dry-run] --notes <file> <denrei-mac-<version>.zip>
#
# It refuses, before publishing anything:
#   - a checkout with changes, or whose commit isn't on main at GitHub (the release's tag points
#     at it), or whose site/appcast.xml isn't the one on main;
#   - a zip that isn't one app, "Denrei.app", with the name its version and build give and
#     a whole-number build; an app that fails release.sh's checks of a Developer ID release (its
#     code, signatures, team, Sparkle and update settings, the official appcast and an EdDSA key),
#     that Gatekeeper doesn't accept as notarized Developer ID, or whose stapled ticket doesn't
#     validate;
#   - a build number not above the newest in the appcast, or a version or build the appcast or
#     GitHub Releases already has with another zip (only the newest release can be published
#     again, with the same zip);
#   - a zip whose signature doesn't verify with the app's key, or one the apps of the previous
#     release would refuse: it must verify with their key too, or meet their designated
#     requirement, the same team and bundle ID (which is how a new key reaches them);
#   - a release v<version> that is a draft, or a tag v<version> on another commit.
# Then it creates the release v<version> with the zip (or adds the zip to it, or finds it there
# already), and only then writes the new appcast to site/appcast.xml and the cask. The appcast
# goes live when site/ is pushed to main (.github/workflows/pages.yml); the cask, when it is
# pushed to the tap.
#
# --dry-run does all of it locally and publishes nothing: it runs every check, and where a real
# run would stop it says so and goes on; it signs, and prints the commands a real run would run,
# the appcast and the cask, with copies in mac/build/publish/dry-run. It exits 1 if a real run
# would have refused.
#
# The EdDSA private key, in this order:
#   DENREI_SPARKLE_KEY_FILE     a file with the key, as `generate_keys -x` exports it
#   DENREI_SPARKLE_PRIVATE_KEY  the key itself (for CI), handed to sign_update on its input
#   DENREI_SPARKLE_KEY_COMMAND  a command that prints the key, such as a password manager's CLI
#                               reading the exported file; run with bash, its output handed to
#                               sign_update on its input and kept in no file
#   otherwise the login keychain, the item generate_keys made for the account
#   DENREI_SPARKLE_ACCOUNT      (denrei by default)
# Sparkle's tools (sign_update) come from the Sparkle package the build resolved,
# mac/build/spm/artifacts/sparkle/Sparkle/bin, or DENREI_SPARKLE_BIN.
# DENREI_TAP_DIR, a clone of the tap, gets the cask at Casks/denrei.rb; without it the cask goes to
# mac/build/publish/denrei.rb.
set -euo pipefail

mac=$(cd "$(dirname "$0")/.." && pwd)
root=$(cd "$mac/.." && pwd)
repo=be-hase/denrei
gh_repo=github.com/$repo
app_name="Denrei"
official_bundle_id=io.github.be-hase.denrei.mac
appcast="$root/site/appcast.xml"
template="$mac/homebrew/denrei.rb.template"

fail() { echo "error: $*" >&2; exit 1; }
plist() { /usr/libexec/PlistBuddy -c "Print :$2" "$1" 2>/dev/null; }
absolute() { [[ "$1" == /* ]] && echo "$1" || echo "$PWD/$1"; }

dry_run=no
notes=
while [[ $# -gt 0 ]]; do
  case "$1" in
    --dry-run) dry_run=yes ;;
    --notes) [[ $# -ge 2 ]] || fail "--notes needs a file"; notes=$2; shift ;;
    -*) fail "unknown option $1" ;;
    *) break ;;
  esac
  shift
done
[[ $# -eq 1 ]] || fail "usage: $0 [--dry-run] --notes <file> <denrei-mac-<version>.zip>"
zip=$1
[[ -f "$zip" ]] || fail "no zip at $zip"
[[ -n "$notes" && -f "$notes" ]] || fail "give the release notes (Markdown) with --notes <file>"
# Paths the caller gave, before the script changes directories.
zip=$(absolute "$zip")
notes=$(absolute "$notes")
key_file=${DENREI_SPARKLE_KEY_FILE:+$(absolute "$DENREI_SPARKLE_KEY_FILE")}
tap_dir=${DENREI_TAP_DIR:+$(absolute "$DENREI_TAP_DIR")}
sparkle_bin=$(absolute "${DENREI_SPARKLE_BIN:-"$mac/build/spm/artifacts/sparkle/Sparkle/bin"}")

# A check a real run stops at; a dry run says so and goes on.
refused=()
refuse() {
  [[ "$dry_run" == yes ]] || fail "$*"
  echo "REFUSED (a real run stops here): $*" >&2
  refused+=("$*")
}

sign_update="$sparkle_bin/sign_update"
[[ -x "$sign_update" ]] ||
  fail "no Sparkle sign_update at $sparkle_bin: run mac/scripts/release.sh (it resolves the Sparkle package there), or set DENREI_SPARKLE_BIN"
command -v gh >/dev/null || fail "the GitHub CLI (gh) isn't installed"
command -v jq >/dev/null || fail "jq isn't installed"
if [[ -n "$tap_dir" ]]; then
  [[ -d "$tap_dir/.git" && -d "$tap_dir/Casks" && -w "$tap_dir/Casks" ]] ||
    fail "DENREI_TAP_DIR ($tap_dir) isn't a clone of the tap with a writable Casks/"
  cask_out="$tap_dir/Casks/denrei.rb"
else
  cask_out="$mac/build/publish/denrei.rb"
fi

work=$(mktemp -d "${TMPDIR:-/tmp}/denrei-publish.XXXXXX")
trap 'rm -rf "${work:?}"' EXIT

# The zip, copied first: everything below reads this copy, so what was checked is what goes out.
name=$(basename "$zip")
mkdir "$work/zip"
cp "$zip" "$work/zip/$name"
zip="$work/zip/$name"

# The checkout: clean, on main at GitHub, where the release's tag will point, with main's appcast.
cd "$root"
status=$(git status --porcelain --untracked-files=all) || fail "git status failed"
[[ -z "$status" ]] || refuse "the checkout has changes: commit or remove them first"
commit=$(git rev-parse HEAD)
[[ "$(git remote get-url origin)" =~ ^(https://github\.com/|git@github\.com:|ssh://git@github\.com/)$repo(\.git)?$ ]] ||
  fail "origin isn't github.com/$repo"
git fetch --quiet origin main || fail "can't fetch main from origin"
git merge-base --is-ancestor "$commit" origin/main || refuse "the commit $commit isn't on main at GitHub: push it first"
git show origin/main:site/appcast.xml | cmp -s - "$appcast" ||
  refuse "site/appcast.xml isn't the one on main at GitHub: pull first"

# The zip: one app, named as its version and build say.
ditto -x -k "$zip" "$work/unzipped"
listing=$(ls -A "$work/unzipped")
[[ "$listing" == "$app_name.app" ]] || fail "the zip must hold $app_name.app alone, not: $listing"
app="$work/unzipped/$app_name.app"
info="$app/Contents/Info.plist"
version=$(plist "$info" CFBundleShortVersionString) || fail "the app has no version"
build=$(plist "$info" CFBundleVersion) || fail "the app has no build number"
bundle_id=$(plist "$info" CFBundleIdentifier) || fail "the app has no bundle ID"
public_key=$(plist "$info" SUPublicEDKey) || public_key=
[[ "$version" =~ ^[0-9]+(\.[0-9]+){0,2}$ ]] || fail "the version ($version) isn't one to three numbers"
[[ "$build" =~ ^[0-9]+$ ]] || fail "the build number ($build) isn't a whole number"
[[ "$name" == "denrei-mac-$version.zip" ]] || fail "the zip is named $name, its app says denrei-mac-$version.zip"
[[ "$bundle_id" == "$official_bundle_id" ]] || refuse "the app's bundle ID is $bundle_id, not $official_bundle_id"
[[ "$(plist "$info" SUFeedURL)" == https://denrei.hsbrysk.dev/appcast.xml ]] ||
  refuse "the app's feed isn't the official appcast, https://denrei.hsbrysk.dev/appcast.xml"

# A Developer ID release, as release.sh checks it, notarized and stapled.
"$mac/scripts/release.sh" --verify "$app" >"$work/verify.log" 2>&1 ||
  refuse "the app fails release.sh's checks: $(tail -n 3 "$work/verify.log")"
assessment=$(spctl -a -t exec -vv "$app" 2>&1) && grep -q 'source=Notarized Developer ID' <<<"$assessment" ||
  refuse "Gatekeeper doesn't accept it as notarized Developer ID: $assessment"
xcrun stapler validate "$app" >"$work/stapler.log" 2>&1 ||
  refuse "the app has no valid stapled ticket: $(tail -n 1 "$work/stapler.log")"

# GitHub: the tag, if there is one, on this commit; the release, if there is one, published and
# without another zip.
tag="v$version"
sha=$(shasum -a 256 "$zip" | awk '{print $1}')
length=$(stat -f %z "$zip")
tagged=$(git ls-remote --tags origin "refs/tags/$tag^{}" "refs/tags/$tag" | awk '{print $1}' | tail -n 1)
[[ -z "$tagged" || "$tagged" == "$commit" ]] || refuse "the tag $tag is on $tagged, not on this commit $commit"
upload=create
if release=$(gh release view "$tag" -R "$gh_repo" --json assets,isDraft 2>"$work/gh.log"); then
  upload=add
  [[ "$(jq -r .isDraft <<<"$release")" == false ]] ||
    refuse "the release $tag is a draft: publish or delete it on GitHub first"
  others=$(jq -r --arg n "$name" '.assets[] | select(.name != $n and (.name | endswith(".zip"))) | .name' <<<"$release")
  [[ -z "$others" ]] || refuse "the release $tag already has another zip: $others"
  existing=$(jq -r --arg n "$name" '.assets[] | select(.name == $n) | .digest' <<<"$release")
  if [[ -n "$existing" ]]; then
    [[ "$existing" == "sha256:$sha" ]] || refuse "the release $tag already has a $name with another SHA-256 ($existing)"
    upload=none
  fi
elif ! grep -qx 'release not found' "$work/gh.log"; then
  fail "can't look up the release $tag: $(cat "$work/gh.log")"
fi

# Signed with the key the app trusts.
key_args=(--account "${DENREI_SPARKLE_ACCOUNT:-denrei}")
key_input=
if [[ -n "$key_file" ]]; then
  key_args=(--ed-key-file "$key_file")
elif [[ -n "${DENREI_SPARKLE_PRIVATE_KEY:-}" ]]; then
  key_args=(--ed-key-file -)
  key_input=$DENREI_SPARKLE_PRIVATE_KEY
elif [[ -n "${DENREI_SPARKLE_KEY_COMMAND:-}" ]]; then
  key_args=(--ed-key-file -)
  key_input=$(bash -c "$DENREI_SPARKLE_KEY_COMMAND") || fail "DENREI_SPARKLE_KEY_COMMAND failed"
  [[ -n "$key_input" ]] || fail "DENREI_SPARKLE_KEY_COMMAND printed no key"
fi
signature=$(printf '%s\n' "$key_input" | "$sign_update" "${key_args[@]}" -p "$zip") || fail "sign_update couldn't sign the zip"
check_signature() { xcrun swift "$mac/scripts/check-ed-signature.swift" "$@" >/dev/null 2>&1; }
check_signature "$public_key" "$zip" "$signature" ||
  refuse "the zip's signature doesn't verify with the app's key: the signing key isn't the one the app trusts"

# The apps of the previous release accept it: its signature verifies with their key, or the new
# app comes from their team. A new key needs the same team, and a new team the same key.
previous=$(python3 -I "$mac/scripts/appcast.py" previous "$appcast" "$build") || fail "can't read site/appcast.xml"
if [[ -n "$previous" ]]; then
  { read -r previous_build; read -r previous_url; read -r previous_length; read -r previous_signature; } <<<"$previous"
  curl -fsSL --proto '=https' -o "$work/previous.zip" "$previous_url" || fail "can't download the previous release, $previous_url"
  [[ "$(stat -f %z "$work/previous.zip")" == "$previous_length" ]] ||
    fail "the previous release's zip isn't the length the appcast gives ($previous_url)"
  ditto -x -k "$work/previous.zip" "$work/previous"
  # Whatever its file name: up to 0.2.9 it was "denrei for Mac.app".
  previous_app="$work/previous/$(ls -A "$work/previous")"
  [[ "$previous_app" == *.app && -d "$previous_app" ]] || fail "the previous release's zip ($previous_url) doesn't hold one app alone"
  previous_key=$(plist "$previous_app/Contents/Info.plist" SUPublicEDKey) || previous_key=
  # The previous zip is the one the appcast names: its signature there verifies with its own key.
  check_signature "$previous_key" "$work/previous.zip" "$previous_signature" &&
    [[ "$(plist "$previous_app/Contents/Info.plist" CFBundleVersion)" == "$previous_build" ]] ||
    fail "the previous release's zip ($previous_url) isn't the one the appcast names"
  # As Sparkle checks: the previous key, or else the previous app's designated requirement (its
  # team and bundle ID). The new key must then sign it, which the check above made sure of.
  if ! check_signature "$previous_key" "$zip" "$signature"; then
    requirement=$(codesign -d -r- "$previous_app" 2>&1 | sed -n 's/^\(# \)\{0,1\}designated => //p')
    [[ -n "$requirement" ]] && codesign --verify --all-architectures -R "=$requirement" "$app" 2>/dev/null ||
      refuse "build $previous_build's apps would refuse it: it is neither signed with their key nor meets their designated requirement (${requirement:-none})"
    echo "note: a new update key; the apps of build $previous_build accept it as it meets their designated requirement" >&2
  fi
fi

# The new appcast.
url="https://github.com/$repo/releases/download/$tag/$name"
page="https://github.com/$repo/releases/tag/$tag"
if python3 -I "$mac/scripts/appcast.py" add "$appcast" "$work/appcast.xml" --bundle-id "$bundle_id" \
  --version "$version" --build "$build" --url "$url" --length "$length" --signature "$signature" \
  --notes "$notes" --release-page "$page"; then
  python3 -I -c 'import sys, xml.etree.ElementTree as ET; ET.parse(sys.argv[1])' "$work/appcast.xml" ||
    fail "the new appcast isn't well-formed"
else
  refuse "the appcast refuses this release"
fi

# The cask, without the template's own comment.
sed -n '/^cask /,$p' "$template" |
  sed -e "s/@VERSION@/$version/g" -e "s/@BUILD@/$build/g" -e "s/@SHA256@/$sha/g" >"$work/denrei.rb"

case "$upload" in
  create) release_command=(gh release create "$tag" "$zip" -R "$gh_repo" --target "$commit" --title "Denrei for Mac $version" --notes-file "$notes") ;;
  add) release_command=(gh release upload "$tag" "$zip" -R "$gh_repo") ;;
  none) release_command=() ;;
esac

if [[ "$dry_run" == yes ]]; then
  preview="$mac/build/publish/dry-run"
  rm -rf "$preview"
  mkdir -p "$preview"
  echo
  echo "== dry run: Denrei for Mac $version (build $build), $name"
  echo "   SHA-256 $sha, $length bytes, EdDSA signature $signature"
  if [[ ${#release_command[@]} -gt 0 ]]; then
    printf '== would run:'; printf ' %q' "${release_command[@]}"; echo
  else
    echo "== the release $tag already has this zip"
  fi
  echo "== would write site/appcast.xml:"
  if [[ -f "$work/appcast.xml" ]]; then
    cat "$work/appcast.xml"
    cp "$work/appcast.xml" "$preview/appcast.xml"
  else
    echo "   (none: refused)"
  fi
  echo "== would write $cask_out:"
  cat "$work/denrei.rb"
  cp "$work/denrei.rb" "$preview/denrei.rb"
  echo "== copies: $preview/"
  if [[ ${#refused[@]} -gt 0 ]]; then
    echo "== a real run would have refused:" >&2
    printf '   %s\n' "${refused[@]}" >&2
    exit 1
  fi
  exit 0
fi

# Publish: the release first, so the appcast never names a zip that isn't there.
if [[ ${#release_command[@]} -gt 0 ]]; then
  "${release_command[@]}"
fi
published=$(gh release view "$tag" -R "$gh_repo" --json assets,isDraft) || fail "can't read the release $tag back"
tagged=$(git ls-remote --tags origin "refs/tags/$tag^{}" "refs/tags/$tag" | awk '{print $1}' | tail -n 1)
[[ "$tagged" == "$commit" ]] || fail "the tag $tag is on '$tagged', not on this commit $commit: check the release on GitHub"
[[ "$(jq -r .isDraft <<<"$published")" == false ]] || fail "the release $tag is a draft: publish it on GitHub, then run this again"
uploaded=$(jq -r --arg n "$name" '.assets[] | select(.name == $n) | .digest' <<<"$published")
[[ "$uploaded" == "sha256:$sha" ]] || fail "the release's $name has the SHA-256 '$uploaded', not $sha"
# The cask, then the appcast: until the appcast changes the checkout is clean, so a run that
# stops here can run again with the same zip.
mkdir -p "$(dirname "$cask_out")"
cp "$work/denrei.rb" "$cask_out"
cp "$work/appcast.xml" "$appcast"
cat <<EOF
Published $tag: $url
Next:
  1. Commit and push site/appcast.xml to main; the website workflow deploys it, and the apps find
     the update at their next check.
  2. Commit and push $cask_out to the tap (be-hase/homebrew-tap).
EOF
