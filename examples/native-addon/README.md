# Native addon (N-API) on lumen

A minimal Node **native addon** written in C against the stable [N-API](https://nodejs.org/api/n-api.html)
ABI. lumen loads `.node` addons the way Node does — `require('./addon.node')` dlopens the compiled
library and calls its `napi_register_module_v1` entry point, resolving the addon's `napi_*` symbols
against the lumen executable.

No third-party dependency is involved: lumen reaches the system dynamic linker through
`lumen_os::dynlib`, and implements the `napi_*` surface itself.

Loading an addon is native code: a runtime with a restricted `Access` policy needs the native
capability for it ([security guide](../../docs/security.md)).

```sh
./build.sh                              # needs a C compiler
../../target/release/lumen-cli main.js
```

On Windows run `build.sh` in Git Bash. It needs `clang` and `llvm-lib` from LLVM, and the C++ tools of
Visual Studio.

An addon that needs an N-API function that Lumen does not have fails to load, and the error names the
function.

Expected output:

```
addon.version   => 1.0.0
addon.hello()   => world from native code
addon.add(2, 3) => 5
typeof add      => function
addon.add(1)    => threw: add(a, b) expects two numbers
```

`addon.c` declares the N-API types and functions inline, so it needs no Node headers — it depends
only on the ABI. That is exactly what lets one compiled addon run on any conforming host.

## Supported surface

lumen implements a slice of N-API (values, properties, functions, callbacks, errors, handle
scopes, threadsafe functions). Addons that call an unimplemented `napi_*` function fail at load with a clear error naming
the missing symbol (the library is opened with `RTLD_NOW`, so unresolved symbols surface
immediately rather than mid-call).
