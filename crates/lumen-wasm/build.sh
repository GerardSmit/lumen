#!/usr/bin/env bash
# Builds the runtime flavour of lumen-wasm and generates the JS glue.
#   ./build.sh            web target  -> example/pkg       (the browser page)
#   ./build.sh node       nodejs target -> example/pkg-node (smoke-node.mjs)
# Needs the wasm32-unknown-unknown target and a wasm-bindgen CLI matching the pinned
# `wasm-bindgen` crate version (0.2.127). Run from anywhere; the cargo wrapper in the monorepo
# root is used when present.
#   LUMEN_WASM_FEATURES=gdscript,luau,python ./build.sh node
#                                  extra features (GDScript, Luau, Python)
#   LUMEN_WASM_JIT=0 ./build.sh    omit native codegen and JIT-specific exports
#   LUMEN_WASM_PRECOMPILE=0 ./build.sh   embed startup source instead of snapshots
#   LUMEN_WASM_SIMD=0 ./build.sh   without wasm simd128 (engines older than Safari 16.4 /
#                                  Chrome 91 / Firefox 89); scalar code paths, same API
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
lumen="$(cd "$here/../.." && pwd)"
profile="${PROFILE:-fast}"
mode="${1:-web}"
features="runtime,full-host,intl,typed${LUMEN_WASM_FEATURES:+,$LUMEN_WASM_FEATURES}"
if [ "${LUMEN_WASM_JIT:-1}" != 0 ]; then
  features="$features,jit"
fi
if [ "${LUMEN_WASM_PRECOMPILE:-1}" != 0 ]; then
  features="$features,precompile"
fi
if [ "${LUMEN_WASM_SIMD:-1}" = 0 ]; then
  # RUSTFLAGS replaces .cargo/config.toml's target rustflags, so repeat the ones still wanted.
  export RUSTFLAGS="-C link-arg=--growable-table"
fi

if [ -f "$lumen/../../scripts/cargo-bounded.py" ]; then
  root="$(cd "$lumen/../.." && pwd)"
  (cd "$root" && python3 scripts/cargo-bounded.py build --profile "$profile" \
    --manifest-path external/lumen/Cargo.toml -p lumen-wasm --no-default-features --features "$features" \
    --target wasm32-unknown-unknown)
  target_dir="$root/target"
else
  (cd "$lumen" && cargo build --profile "$profile" -p lumen-wasm --no-default-features --features "$features" \
    --target wasm32-unknown-unknown)
  target_dir="${CARGO_TARGET_DIR:-$lumen/target}"
fi

wasm="$target_dir/wasm32-unknown-unknown/$profile/lumen_wasm.wasm"
if [ "$mode" = node ]; then
  wasm-bindgen --target nodejs --out-dir "$here/example/pkg-node" "$wasm"
else
  wasm-bindgen --target web --out-dir "$here/example/pkg" "$wasm"
fi
