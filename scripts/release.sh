#!/usr/bin/env bash
# Builds, signs, notarizes and publishes a Quarter release on GitHub,
# then updates the website on Cloudflare Pages.
# Installed copies pick it up through "Check for Updates…" (crates/updater).
#
# Usage: scripts/release.sh [--no-upload] [--no-website]
#
# Before the first release (once per Mac):
#   1. A "Developer ID Application" certificate in the login keychain
#      (Xcode › Settings › Accounts › Manage Certificates › + ). Check with:
#        security find-identity -v -p codesigning
#   2. A notarytool keychain profile (app-specific password from appleid.apple.com):
#        xcrun notarytool store-credentials quarter-notary \
#          --apple-id <you@example.com> --team-id <TEAMID> --password <app-specific-password>
#   3. gh auth login. Development happens in the private `origin` repository;
#      releases go to a separate public repository (QUARTER_PUBLIC_REPO) whose
#      `main` is a single squashed commit holding the tree of the released HEAD,
#      replaced (force-pushed) on every release. Releases must be readable
#      without a token, so that repository has to be public.
#   4. Website prerequisites in website/README.md, plus Node.js/npm and:
#        npx --yes wrangler@4 login
#      (or CLOUDFLARE_API_TOKEN and CLOUDFLARE_ACCOUNT_ID for CI).
#
# Environment:
#   QUARTER_SIGN_IDENTITY   default: the first "Developer ID Application" identity found
#   QUARTER_NOTARY_PROFILE  default: quarter-notary
#   QUARTER_PUBLIC_REPO     default: artulloss/quarter (source, releases, updates)
#   QUARTER_PAGES_PROJECT   default: quarter
#   QUARTER_PAGES_BRANCH    default: main (must match the Pages production branch)
#
# Per release: bump `version` in the root Cargo.toml, commit, push, run this.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

upload=1
website=1

die() { echo "release: $*" >&2; exit 1; }

for arg in "$@"; do
  case "$arg" in
    --no-upload) upload=0 ;;
    --no-website) website=0 ;;
    *) die "unknown argument: $arg (usage: scripts/release.sh [--no-upload] [--no-website])" ;;
  esac
done

pages_project="${QUARTER_PAGES_PROJECT:-quarter}"
pages_branch="${QUARTER_PAGES_BRANCH:-main}"

identity="${QUARTER_SIGN_IDENTITY:-$(security find-identity -v -p codesigning \
  | sed -nE 's/.*"(Developer ID Application: [^"]+)".*/\1/p' | head -1)}"
[[ -n "$identity" ]] || die "no Developer ID Application certificate found (see the header of this script)"
profile="${QUARTER_NOTARY_PROFILE:-quarter-notary}"

repo="${QUARTER_PUBLIC_REPO:-artulloss/quarter}"

version="$(cargo metadata --no-deps --format-version 1 \
  | python3 -I -c 'import json,sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"]=="quarter"))')"
tag="v$version"

if (( upload )); then
  [[ -z "$(git status --porcelain)" ]] || die "working tree is not clean"
  git fetch --quiet origin
  [[ -n "$(git branch -r --contains HEAD)" ]] || die "HEAD is not pushed to origin"
  if gh release view "$tag" --repo "$repo" >/dev/null 2>&1; then
    die "$tag already exists on $repo — bump the version in Cargo.toml"
  fi
  [[ "$(gh repo view "$repo" --json visibility -q .visibility 2>/dev/null)" == PUBLIC ]] \
    || die "$repo does not exist or is not public"
fi

case "$(uname -m)" in
  arm64) arch="aarch64" ;;   # matches std::env::consts::ARCH
  x86_64) arch="x86_64" ;;
  *) die "unsupported architecture $(uname -m)" ;;
esac

if (( website )); then
  echo "==> building website"
  npm --prefix website run build
fi

echo "==> building $tag for $arch (updates from $repo)"
QUARTER_SIGN_IDENTITY="$identity" QUARTER_SIGN_TIMESTAMP=1 QUARTER_UPDATE_REPO="$repo" \
  scripts/bundle.sh
app="dist/Quarter.app"

codesign --verify --deep --strict "$app"
# Capture first: with pipefail, `codesign | grep -q` fails when grep exits
# early and codesign dies of SIGPIPE.
details="$(codesign -dvv "$app" 2>&1)"
grep -q '^Timestamp=' <<<"$details" \
  || die "the app's signature has no secure timestamp; notarization would reject it"
requirement="$(codesign -d -r- "$app" 2>&1)"
grep -q 'subject.OU' <<<"$requirement" \
  || die "the app's signature does not pin a team; updates would be refused"

echo "==> notarizing (usually a few minutes)"
submit="dist/Quarter-notarize.zip"
rm -f "$submit"
ditto -c -k --keepParent "$app" "$submit"
xcrun notarytool submit "$submit" --keychain-profile "$profile" --wait
rm -f "$submit"
xcrun stapler staple "$app"
spctl --assess --type execute --verbose=2 "$app"

zip="dist/Quarter-$version-$arch.zip"
rm -f "$zip"
ditto -c -k --keepParent "$app" "$zip"
echo "==> $zip ($(du -h "$zip" | cut -f1))"

if (( upload )); then
  echo "==> publishing source to $repo as one squashed commit"
  # The released tree minus the private paths listed in .publicignore.
  public_index="$(mktemp)"
  GIT_INDEX_FILE="$public_index" git read-tree HEAD
  grep -vE '^[[:space:]]*(#|$)' .publicignore | while IFS= read -r path; do
    GIT_INDEX_FILE="$public_index" git rm -r -q --cached --ignore-unmatch -- "$path"
  done
  public_tree="$(GIT_INDEX_FILE="$public_index" git write-tree)"
  rm -f "$public_index"
  public_commit="$(git commit-tree "$public_tree" -m "Quarter $version")"
  git push --force "https://github.com/$repo.git" "$public_commit:refs/heads/main"
  gh release create "$tag" "$zip" --repo "$repo" --target main \
    --title "Quarter $version" --notes "Quarter $version"
  echo "==> published $tag on $repo"
  if (( website )); then
    QUARTER_PAGES_PROJECT="$pages_project" QUARTER_PAGES_BRANCH="$pages_branch" \
      scripts/deploy-website.sh --no-build \
      || die "$tag was published, but website deployment failed. Retry: scripts/deploy-website.sh --no-build"
  fi
else
  echo "==> --no-upload: GitHub release and website not published"
fi
