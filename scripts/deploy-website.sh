#!/usr/bin/env bash
# Builds the website (website/) and deploys it to Cloudflare Pages, without
# building, signing or publishing a desktop release. scripts/release.sh uses it
# for its website step too.
#
# Usage: scripts/deploy-website.sh [--no-build] [--preview]
#   --no-build   deploy website/dist as it is (e.g. to retry a failed upload)
#   --preview    deploy to a preview branch named after the current git branch
#                ("preview" when on the production branch) instead of production
#
# Prerequisites: those in website/README.md, Node.js/npm, and once per Mac
#   npx --yes wrangler@4 login
# (or CLOUDFLARE_API_TOKEN and CLOUDFLARE_ACCOUNT_ID for CI).
#
# Environment:
#   QUARTER_PAGES_PROJECT   default: quarter
#   QUARTER_PAGES_BRANCH    default: main (must match the Pages production branch)
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

die() { echo "deploy-website: $*" >&2; exit 1; }

build=1
preview=0
for arg in "$@"; do
  case "$arg" in
    --no-build) build=0 ;;
    --preview) preview=1 ;;
    *) die "unknown argument: $arg (usage: scripts/deploy-website.sh [--no-build] [--preview])" ;;
  esac
done

pages_project="${QUARTER_PAGES_PROJECT:-quarter}"
pages_branch="${QUARTER_PAGES_BRANCH:-main}"
if (( preview )); then
  current="$(git rev-parse --abbrev-ref HEAD)"
  if [[ "$current" == "$pages_branch" || "$current" == "HEAD" ]]; then
    pages_branch="preview"
  else
    pages_branch="$current"
  fi
fi

if (( build )); then
  echo "==> building website"
  npm --prefix website run build
fi
[[ -f website/dist/index.html ]] || die "website/dist is not built (run without --no-build)"

commit_args=(--commit-hash "$(git rev-parse HEAD)")
if [[ -n "$(git status --porcelain)" ]]; then
  echo "==> note: the working tree has uncommitted changes; the deploy includes them"
  commit_args+=(--commit-dirty=true)
fi

if (( ! preview )); then
  # The page's Download links; releases before the disk image have only a zip.
  dmg_url="https://github.com/artulloss/quarter/releases/latest/download/Quarter.dmg"
  curl -fsSIL --retry 5 --retry-all-errors -o /dev/null "$dmg_url" \
    || die "the latest release has no Quarter.dmg, so the Download links would be broken. Run scripts/release.sh first, or deploy with --preview"
fi

echo "==> deploying website to Cloudflare Pages ($pages_project, branch $pages_branch)"
npx --yes wrangler@4 pages deploy website/dist \
  --project-name "$pages_project" --branch "$pages_branch" "${commit_args[@]}"
echo "==> website deployed"
