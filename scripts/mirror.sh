#!/usr/bin/env bash
# Publish dsl-core/ to the public memrail-dsl repository.
#
# Each run adds ONE commit whose tree is exactly dsl-core/ at HEAD (no server
# history, paths or authors), authored as Memrail, and tags it v<version>.
# HEAD must equal origin/main and the tree must be clean, so the public tree
# is always a released server commit.
#
# Usage: dsl-core/scripts/mirror.sh [--dry-run]
#   MEMRAIL_DSL_REMOTE overrides the target (default git@github.com:cadenzai/memrail-dsl.git)
set -euo pipefail

dry_run=false
[ "${1:-}" = "--dry-run" ] && dry_run=true
remote="${MEMRAIL_DSL_REMOTE:-git@github.com:cadenzai/memrail-dsl.git}"

root="$(git -C "$(dirname "$0")" rev-parse --show-toplevel)"
cd "$root"
die() { echo "mirror: $*" >&2; exit 1; }

git diff --quiet --ignore-submodules && git diff --cached --quiet --ignore-submodules || die "working tree is not clean"
git fetch -q origin main
[ "$(git rev-parse HEAD)" = "$(git rev-parse origin/main)" ] || die "HEAD must equal origin/main"
version="$(sed -n '/^\[workspace.package\]/,/^\[/s/^version *= *"\(.*\)"/\1/p' dsl-core/Cargo.toml)"
[ -n "$version" ] || die "no [workspace.package] version in dsl-core/Cargo.toml"
src="$(git rev-parse --short HEAD)"

work="$(mktemp -d "${TMPDIR:-/tmp}/memrail-dsl-mirror.XXXXXX")"
trap 'rm -rf "$work"' EXIT
if ! git clone -q "$remote" "$work/repo" 2>/dev/null; then
  die "cannot clone $remote (create the repository first)"
fi
cd "$work/repo"
git checkout -q -B main 2>/dev/null || true
if git rev-parse -q --verify "refs/tags/v${version}" >/dev/null; then
  die "tag v${version} already exists in $remote"
fi
find . -mindepth 1 -maxdepth 1 ! -name .git -exec rm -rf {} +
git -C "$root" archive HEAD:dsl-core | tar -x -f -
git add -A
if git diff --cached --quiet; then
  echo "mirror: tree unchanged since the last mirror commit"
else
  GIT_AUTHOR_NAME=Memrail GIT_AUTHOR_EMAIL=oss@memrail.com \
  GIT_COMMITTER_NAME=Memrail GIT_COMMITTER_EMAIL=oss@memrail.com \
    git commit -q -m "memrail-dsl ${version}" -m "Source: Memrail server ${src}."
fi
GIT_COMMITTER_NAME=Memrail GIT_COMMITTER_EMAIL=oss@memrail.com \
  git tag -a "v${version}" -m "memrail-dsl ${version}"
git log --format='%h %an <%ae> %s' -1
echo "files: $(git ls-files | wc -l | tr -d ' ')"
if $dry_run; then
  echo "Dry run: nothing pushed (would push main and v${version} to ${remote})"
  exit 0
fi
git push -q origin main "v${version}"
echo "Pushed main and v${version} to ${remote}"
