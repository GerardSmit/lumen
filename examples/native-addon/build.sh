#!/usr/bin/env bash
# Compile addon.c into addon.node — a Node native addon. The flags mirror what node-gyp emits:
# a shared library whose undefined napi_* symbols are resolved at load time against whatever host
# dlopens it (lumen, or node itself).
#
# Usage: build.sh [OUTPUT]. On Windows run it in Git Bash with LLVM and the Visual Studio C++ tools.
set -euo pipefail
cd "$(dirname "$0")"
out="${1:-addon.node}"

case "$(uname -s)" in
  Darwin) cc -dynamiclib -undefined dynamic_lookup -o "$out" addon.c ;;
  Linux)  cc -shared -fPIC -o "$out" addon.c ;;
  MINGW*|MSYS*)
    # An import library for the N-API functions of node.exe, which the Node headers package ships.
    { echo "NAME node.exe"; echo "EXPORTS"; sed -n 's/^extern napi_status \(napi_[a-z0-9_]*\)(.*/  \1/p' addon.c; } > "$out.def"
    llvm-lib -nologo -machine:x64 "-def:$out.def" "-out:$out.lib"
    clang -shared -o "$out" addon.c "$out.lib" -ldelayimp -Wl,-delayload:node.exe ;;
  *) echo "unsupported platform: $(uname -s)" >&2; exit 1 ;;
esac

echo "built $out"
