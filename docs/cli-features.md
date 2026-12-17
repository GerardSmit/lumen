# Selecting a Lumen CLI build

The default `lumen-cli` includes all six frontends, both native backends and the
host extensions. To build just the C# interpreter, run

```sh
cargo build --locked -p lumen-cli --no-default-features --features cil
target/debug/lumen-cli --version
target/debug/lumen-cli path/to/Program.dll
```

Pass a compiled managed assembly. The CLI will look for the matching .NET
framework. Use `--framework DIR` to select a directory explicitly. See
[C# support](languages/csharp.md) and the [upstream .NET test instructions](../crates/lumen-cil/tests/il/RUNTIME.md).

## C# combinations

Each selection below works with `--no-default-features --features`. The CIL
frontend has no JavaScript, Node, HTML, browser or font dependency. These builds
also leave out the JS precompiler in the host build graph.

The interpreter uses the shared file path helpers and SHA-1 for assembly
public key tokens. The native tier adds SHA-256 for image and compiler
cache keys. These profiles exclude URL parsing, HTML caches, text layout,
compression, the dynamic digest registry and password derivation. The OS
fault hook is selected for CIL. Test process timeouts are a development
dependency.

| Selection | Capabilities |
| --- | --- |
| `cil` | Hosted CIL interpreter, managed function pointers, structure layout and marshaling |
| `cil,jit` | Also enables native tiering and native VM image support |
| `cil,interop` | Adds native calls and reverse-call thunks independently of VM tiering |
| `cil,frozen-literals` | Keeps small non-collectible string literals in a lazily allocated, runtime-owned pool outside cycle collection |
| `cil,llvm` | Adds the LLVM compiler, LLVM bitcode, object export, linked module loading and JIT |
| `cil,llvm-loop-simd` | Adds target-aware packing of parallel single-precision loops in standalone exports |
| `cil,llvm,interop` | Includes native interop for projects that call companion libraries |
| `cil,llvm-managed` | Also enables compiler support for the experimental freestanding managed ABI |

With `interop` off, unsupported unmanaged calls raise a catchable
`PlatformNotSupportedException`. Managed `calli` and ordinary field access
continue to work. Selecting both `cil` and `interop` enables `lumen-os/native-heap`
so native code can own a Marshal task allocation. Windows uses the COM task
allocator for these buffers and Unix uses the C allocator. A standalone C ABI
export has its own import and link requirements. See
[LLVM output and native calls](llvm.md).

Delegates use the `CharSet` from `UnmanagedFunctionPointer` unless a parameter
or return value has an explicit `MarshalAs`. Lumen encodes `LPWStr` as UTF-16
and both `LPStr` and `LPUTF8Str` as UTF-8, including on Windows. The receiver
owns a returned string. For an `[In, Out]` string passed by reference, the
side replacing the pointer frees the previous task allocation and hands the
new one to the caller. BSTR marshaling is unsupported.

## Frontends and host services

* Select any combination of `js`, `py`, `luau`, `gdscript`, `pascal` and
  `cil`. The first enabled frontend in this order handles inputs with no
  language marker. `--lang` overrides an extension or shebang. A recognized
  but disabled language reports an error. `--version` lists the enabled
  languages. A build with no frontends still supports help, version and
  any separately selected utility commands.
* `js` includes plain JS evaluation, ES modules and TypeScript stripping.
  Without Node the CLI recognizes module syntax in ambiguous `.js` or `.ts`
  files. An explicit package type takes precedence. CommonJS requires `node`.
  `typed` adds analysis. `intl`, `parallel` and `repl` are independent.
  `node` adds Node APIs with web and timer support. In a reduced build,
  select a `crypto-*` provider for Node's RSA, DSA, finite-field DH and
  prime operations, for example `node,crypto-rustcrypto`. `full-host` selects
  the browser, DOM, image, text, font, WebAssembly and Node host extensions.
  `precompile` enables build-time snapshots of host glue. Omitting it uses the
  same JS sources at startup. See [host feature dependencies](../crates/lumen-runtime/README.md).
* `render` enables the HTML renderer with image and text support. `fonts`
  adds the bundled fonts. `dap` exposes the debugger when Python or Luau is
  selected. `transport` enables serial device commands.
* `aot` enables Lumen bytecode images for supported frontends. Add `jit`
  for machine code images where supported. `link` includes the JS executable
  linker. `signing` adds native image signing. Use `llvm` for LLVM output.
  These drivers share the project parser via the `compile` feature.
  Image signing selects Ed25519 independently of Node's asymmetric crypto
  providers. A CIL assembly uses the LLVM export driver. The other image
  formats have their own supported language lists.
* `lumen-vm/hosted` contains the interpreter and the shared heap.
  `lumen-vm/jit` adds the native tier, `lumen-vm/llvm` builds on that tier,
  and the default `lumen-vm/runtime` selects all three. Bytecode preserves
  parameter masks and native hints in all three configurations. Native image
  installation checks the VM layout. Regenerate native images when that
  layout changes.
* The freestanding services are in the [same VM crate](portable-runtime.md#one-runtime-crate).
  A standalone compiler selects the ABI descriptions it needs. Target code
  selects only the services required by its linked program.

## Shared library selections

Most embedders can select a frontend and let Cargo select the required
services. Direct library users can disable defaults and request just the
services they use.

* `lumen-common/hosted` supplies the standard library utilities shared by
  language runtimes. `file-url` handles local paths. `url` adds URL and
  HTTP parsing, `web` adds shared browser primitives, and `html` selects
  markup, layout, graphics, and the caches used by HTML.
* `lumen-common/sha1` and `sha2` expose fixed digests. `hash` adds the
  dynamic registry, HMAC and key derivation. The `deflate`, `brotli`,
  `zstd`, `bzip2` and `lzma` codecs can be selected individually.
  `http-compression` selects the first three and the streaming content
  decoder. `compress` also includes bzip2. `font` selects the WOFF
  decoder with deflate and Brotli.
* `lumen-os` keeps file, process, clock, mapping and scheduling primitives
  in its core. Select `net` for sockets, `http` for HTTP framing, `vfs`
  for virtual filesystems, `jitmem` for executable memory, `native` for
  image loading and `embedded` for executable resources.
* The image renderer accepts `lumen_html::paint::RasterFont` providers.
  A custom `FontProvider` that also rasterizes text implements the raster
  trait separately. This lets image-only builds avoid a font backend.

## Checking one build

Cargo unifies features across selected packages. Select only the CLI for an
isolated check. The following commands build and run the CIL-only integration
tests and inspect the resolved normal and build dependencies.

```sh
cargo test --locked -p lumen-cli --no-default-features --features cil --test langs
python3 -B scripts/cli_features.py --features cil
```

On Linux add `--binary target/debug/lumen-cli` to inspect the language list
and demangled symbols with GNU `nm`. The script expects an unstripped executable
and a reduced profile without optional host services. It checks Cargo's
normal and build dependency graphs, including features on shared crates.
It checks that selected frontends receive native compiler features,
checks the freestanding ABI separately from destination runtime services,
and rejects symbols from disabled frontends and backends. The isolated CI matrix
runs a program in each single-language build, plus `cil,jit`, `cil,interop`,
`cil,llvm` and `luau,aot`. It also exercises the host without extensions,
with the compiler alone, with timers and with Node. Separate checks cover
image-only and text-only DOM profiles and signing without a system provider.

All CIL profiles run a managed program that passes and returns a `Vector3`.
The managed fixtures use the installed .NET SDK (8 or later) and share a
cache keyed by the project and source. Set `LUMEN_CIL_REQUIRE_SDK=1` to
require a successful build. Set `LUMEN_LLVM_LIB` to require a specific LLVM
shared library for export tests.
