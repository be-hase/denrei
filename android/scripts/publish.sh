#!/usr/bin/env bash
# Publishes the Android app that android/scripts/release.sh made, on GitHub Releases
# (docs/spec/08-setup-and-operations.md#publishing-the-android-app).
#
#   android/scripts/publish.sh [--dry-run] --notes <file> <denrei-android-<version>.apk>
#
# It refuses, before publishing anything:
#   - a checkout with changes, or whose commit isn't on main at GitHub, where the tag will point;
#   - an APK that fails release.sh's checks, that was built from another commit, or whose name isn't
#     the one its version gives;
#   - a version that isn't above the last release's, or a version code not above the last release's: Android
#     wouldn't install it over that one. The last release must have the same signing key too.
# The release is android-v<version>. It is never GitHub's "latest", which is Denrei for Mac.
#
# --dry-run runs every check, says where a real run would stop, and publishes nothing. It exits 1
# if a real run would have refused.
set -euo pipefail

android=$(cd "$(dirname "$0")/.." && pwd)
root=$(cd "$android/.." && pwd)
repo=be-hase/denrei
gh_repo=github.com/$repo
# The official app and key only, whatever the caller builds for themselves.
unset DENREI_ANDROID_PACKAGE DENREI_ANDROID_CERTIFICATE

fail() { echo "error: $*" >&2; exit 1; }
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
[[ $# -eq 1 ]] || fail "usage: $0 [--dry-run] --notes <file> <denrei-android-<version>.apk>"
[[ -f "$1" ]] || fail "no APK at $1"
[[ -n "$notes" && -f "$notes" ]] || fail "give the release notes (Markdown) with --notes <file>"
apk=$(absolute "$1")
notes=$(absolute "$notes")
command -v gh >/dev/null || fail "the GitHub CLI (gh) isn't installed"
command -v jq >/dev/null || fail "jq isn't installed"
sdk=${ANDROID_HOME:-$(sed -n 's/^sdk\.dir=//p' "$android/local.properties" 2>/dev/null)}
[[ -n "$sdk" && -d "$sdk/build-tools" ]] || fail "no Android SDK with build tools: set ANDROID_HOME"
sdk=$(absolute "$sdk")
tools=$sdk/build-tools/$(ls "$sdk/build-tools" | sort -V | tail -n 1)

refused=()
refuse() {
  [[ "$dry_run" == yes ]] || fail "$*"
  echo "REFUSED (a real run stops here): $*" >&2
  refused+=("$*")
}

work=$(mktemp -d "${TMPDIR:-/tmp}/denrei-publish.XXXXXX")
trap 'rm -rf "${work:?}"' EXIT
# Copied first: what was checked is what goes out.
name=$(basename "$apk")
cp "$apk" "$work/$name"
apk=$work/$name

cd "$root"
status=$(git status --porcelain --untracked-files=all) || fail "git status failed"
[[ -z "$status" ]] || refuse "the checkout has changes: commit or remove them first"
commit=$(git rev-parse HEAD)
[[ "$(git remote get-url origin)" =~ ^(https://github\.com/|git@github\.com:|ssh://git@github\.com/)$repo(\.git)?$ ]] ||
  fail "origin isn't github.com/$repo"
git fetch --quiet origin main || fail "can't fetch main from origin"
git merge-base --is-ancestor "$commit" origin/main || refuse "the commit $commit isn't on main at GitHub: push it first"

"$android/scripts/release.sh" --verify "$apk" >"$work/verify.log" 2>&1 ||
  refuse "the app fails release.sh's checks: $(tail -n 3 "$work/verify.log")"
built=$("$tools/aapt2" dump xmltree --file AndroidManifest.xml "$apk" | grep -A1 '"denrei.commit"' | sed -n 's/.*:value([^)]*)="\([0-9a-f]*\)".*/\1/p')
[[ "$built" == "$commit" ]] || refuse "the app was built from '${built:-an unknown commit}', not from this commit $commit"
of() { "$tools/aapt2" dump badging "$1" | sed -n "1s/.* $2='\([^']*\)'.*/\1/p"; }
version=$(of "$apk" versionName)
code=$(of "$apk" versionCode)
[[ "$version" =~ ^[0-9]+(\.[0-9]+){1,2}$ && "$code" =~ ^[0-9]+$ ]] || fail "the app has the version '$version' and the code '$code'"
[[ "$name" == "denrei-android-$version.apk" ]] || fail "the APK is named $name, its app says denrei-android-$version.apk"

tag=android-v$version
sha=$(shasum -a 256 "$apk" | awk '{print $1}')
tagged=$(git ls-remote --tags origin "refs/tags/$tag") || fail "can't read the tags at GitHub"
[[ -z "$tagged" ]] || refuse "$tag is already released"
previous=$(git ls-remote --tags --refs origin 'refs/tags/android-v*') || fail "can't read the tags at GitHub"
previous=$(sed 's|.*refs/tags/||' <<<"$previous" | sort -V | tail -n 1)
if [[ -n "$previous" ]]; then
  # Versions grow too, so that the highest one is the last.
  [[ "$(printf '%s\n' "$previous" "$tag" | sort -V | tail -n 1)" == "$tag" ]] || refuse "the version $version isn't above $previous"
  mkdir "$work/previous"
  gh release download "$previous" -R "$gh_repo" --pattern 'denrei-android-*.apk' --dir "$work/previous" ||
    fail "can't download the last release, $previous"
  last=$(echo "$work"/previous/*.apk)
  "$tools/apksigner" verify --print-certs "$last" | grep 'certificate SHA-256' >"$work/last"
  "$tools/apksigner" verify --print-certs "$apk" | grep 'certificate SHA-256' | cmp -s - "$work/last" ||
    refuse "$previous is signed with another key: its apps would refuse this one"
  (( code > $(of "$last" versionCode) )) || refuse "the version code $code isn't above $previous's, $(of "$last" versionCode)"
fi

release_command=(gh release create "$tag" "$apk" -R "$gh_repo" --target "$commit" --latest=false
  --title "Denrei for Android $version" --notes-file "$notes")
if [[ "$dry_run" == yes ]]; then
  echo
  echo "== dry run: Denrei for Android $version (version code $code), $name"
  echo "   SHA-256 $sha, $(stat -f %z "$apk") bytes, last release: ${previous:-none}"
  printf '== would run:'; printf ' %q' "${release_command[@]}"; echo
  if [[ ${#refused[@]} -gt 0 ]]; then
    echo "== a real run would have refused:" >&2
    printf '   %s\n' "${refused[@]}" >&2
    exit 1
  fi
  exit 0
fi

"${release_command[@]}"
published=$(gh release view "$tag" -R "$gh_repo" --json assets,isDraft) || fail "can't read the release $tag back"
[[ "$(jq -r .isDraft <<<"$published")" == false ]] || fail "the release $tag is a draft: publish it on GitHub"
[[ "$(git ls-remote --tags origin "refs/tags/$tag" | awk '{print $1}')" == "$commit" ]] ||
  fail "the tag $tag isn't on this commit $commit: check the release on GitHub"
[[ "$(jq -r --arg n "$name" '.assets[] | select(.name == $n) | .digest' <<<"$published")" == "sha256:$sha" ]] ||
  fail "the release's $name isn't the one checked here ($sha)"
echo "Published $tag: https://github.com/$repo/releases/tag/$tag"
