#!/usr/bin/env bash
# The wasm32 check for agents and CI: the browser build (every feature that builds there) with
# and without simd128. `cargo build`, not `check`: deny-by-default lints such as
# `arithmetic_overflow` only fire when code is generated. A change that breaks wasm32 fails here.
#   scripts/wasm-check.sh
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
features=runtime,shared-loop,gdscript,luau,python
echo "== wasm32 + simd128"
cargo build --target wasm32-unknown-unknown -p lumen-wasm --features "$features"
echo "== wasm32 without simd128"
# RUSTFLAGS replaces .cargo/config.toml's target rustflags, so repeat the ones still wanted.
RUSTFLAGS="-C link-arg=--growable-table" \
  cargo build --target wasm32-unknown-unknown -p lumen-wasm --features "$features"