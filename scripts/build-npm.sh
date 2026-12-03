#!/bin/sh
# Build the @memrail/dsl npm package (Node CJS + web/ESM targets).
set -eu
cd "$(dirname "$0")/.."
rm -rf npm/dist
for target in nodejs web; do
  out=node; [ "$target" = web ] && out=web
  wasm-pack build crates/memrail-dsl-wasm --release --target "$target" \
    --out-dir "../../npm/dist/$out" --out-name memrail_dsl
  rm -f "npm/dist/$out/package.json" "npm/dist/$out/.gitignore" "npm/dist/$out/README.md"
done
cp LICENSE npm/LICENSE
