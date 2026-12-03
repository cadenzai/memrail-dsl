#!/usr/bin/env bash
# Release memrail-dsl (PyPI), @memrail/dsl (npm) and the memrail-dsl crate.
#
# Builds the artifacts with Dockerfile.validation's `release-artifacts` stage,
# the same build the `wheels` 6ev validation runs: amd64 manylinux2014 (glibc)
# and musllinux_1_2 wheels, the sdist and the npm tarball, each installed and
# checked on Debian and Alpine. On a Mac it adds and checks a native macOS
# wheel. It then lists exactly what would be uploaded.
#
# Nothing is published unless --publish is given AND the version is typed
# back at the prompt. Other platforms (arm64 Linux, Windows) install from the
# sdist, which needs a Rust toolchain.
#
# Usage:
#   dsl-core/scripts/release.sh [--publish] [--docker-host ssh://user@host]
#
# --docker-host builds on a remote Docker engine (e.g. an amd64 Linux box);
# BuildKit streams the artifacts back. Publishing needs: PyPI credentials for
# twine (TWINE_USERNAME=__token__ TWINE_PASSWORD=pypi-...), npm login (or an
# .npmrc token), and CARGO_REGISTRY_TOKEN.
set -euo pipefail

publish=false
while [ $# -gt 0 ]; do
  case "$1" in
    --publish) publish=true ;;
    --docker-host) export DOCKER_HOST="$2"; shift ;;
    -h|--help) sed -n '2,21p' "$0"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
  shift
done

root="$(git -C "$(dirname "$0")" rev-parse --show-toplevel)"
cd "$root"
die() { echo "release: $*" >&2; exit 1; }

# ── preconditions ────────────────────────────────────────────────────────────
# Submodules (the Python SDK) are not part of dsl-core.
git diff --quiet --ignore-submodules && git diff --cached --quiet --ignore-submodules || die "working tree is not clean"
version="$(sed -n '/^\[workspace.package\]/,/^\[/s/^version *= *"\(.*\)"/\1/p' dsl-core/Cargo.toml)"
npm_version="$(python3 -c 'import json; print(json.load(open("dsl-core/npm/package.json"))["version"])')"
[ -n "$version" ] || die "no [workspace.package] version in dsl-core/Cargo.toml"
[ "$version" = "$npm_version" ] || die "version mismatch: crate $version, npm $npm_version"
if $publish; then
  git fetch -q origin main
  [ "$(git rev-parse HEAD)" = "$(git rev-parse origin/main)" ] || die "--publish needs HEAD == origin/main"
fi

status() { curl -s -o /dev/null -w '%{http_code}' "$1"; }
published=""
[ "$(status "https://pypi.org/pypi/memrail-dsl/${version}/json")" = 200 ] && published+=" pypi"
[ "$(status "https://registry.npmjs.org/@memrail%2fdsl/${version}")" = 200 ] && published+=" npm"
[ "$(status "https://crates.io/api/v1/crates/memrail-dsl/${version}")" = 200 ] && published+=" crates.io"
[ -z "$published" ] || die "version ${version} is already on:${published}"

# ── build and check ──────────────────────────────────────────────────────────
out="$(mktemp -d "${TMPDIR:-/tmp}/memrail-dsl-${version}.XXXXXX")"
echo "Building release artifacts for ${version} (${DOCKER_HOST:-local docker})…"
docker buildx build -f Dockerfile.validation --target release-artifacts \
  --output "type=local,dest=${out}" .
for check in glibc-py39 glibc-py313 musl-py39 musl-py313 sdist npm-node18 npm-node22; do
  [ -f "${out}/checks/${check}" ] || die "missing check marker: ${check}"
done

if [ "$(uname -s)" = Darwin ]; then
  echo "Building and checking the native macOS wheel…"
  (cd dsl-core/crates/memrail-dsl-py && maturin build --release --out "${out}/python")
  for py in 3.9 3.13; do
    venv="${out}/venv-${py}"
    uv venv -q --python "$py" "$venv"
    uv pip install -q --python "${venv}/bin/python" --no-index --find-links "${out}/python" memrail-dsl
    "${venv}/bin/python" dsl-core/conformance/tools/wheel_check.py dsl-core/conformance/corpus
    rm -rf "$venv"
  done
fi

# ── summary ──────────────────────────────────────────────────────────────────
echo
echo "memrail-dsl ${version} at $(git rev-parse --short HEAD)"
(cd "$out" && for f in python/* npm/*; do
  printf '  %-72s %8s  %s\n' "$f" "$(wc -c < "$f" | tr -d ' ')" "$(python3 -c 'import hashlib,sys; print(hashlib.sha256(open(sys.argv[1],"rb").read()).hexdigest()[:16])' "$f")"
done)
echo "  crate memrail-dsl ${version} (cargo publish from dsl-core/)"
echo "Checks passed: $(ls "${out}/checks" | tr '\n' ' ')"

if ! $publish; then
  echo; echo "Dry run: nothing published. Artifacts are in ${out}"
  exit 0
fi

# ── publish ──────────────────────────────────────────────────────────────────
echo
read -r -p "Publish memrail-dsl ${version} to PyPI, npm and crates.io? Type the version to confirm: " answer
[ "$answer" = "$version" ] || die "not confirmed; nothing published"
uvx twine upload "${out}"/python/*
npm publish "${out}/npm/memrail-dsl-${version}.tgz" --access public
(cd dsl-core && cargo publish -p memrail-dsl --locked)
git tag -a "dsl-core-v${version}" -m "memrail-dsl ${version}"
echo "Published ${version}. Push the tag with: git push origin dsl-core-v${version}"
