# Selecting a Lumen CLI build

The default `lumen-cli` includes all five frontends, both native backends and the
host extensions.

## Frontends and host services

* Select any combination of `js`, `py`, `luau`, `gdscript` and `pascal`.
  The first enabled frontend in this order handles inputs with no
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
  JavaScript images hold no machine code; its functions compile when they run.
  These drivers share the project parser via the `compile` feature.
  Image signing selects Ed25519 independently of Node's asymmetric crypto
  providers. The image formats have their own supported language lists.
* `lumen-vm/hosted` contains the interpreter and the shared heap.
  `lumen-vm/jit` adds the native tier, `lumen-vm/llvm` builds on that tier,
  and the default `lumen-vm/runtime` selects all three. Bytecode preserves
  parameter masks and native hints in all three configurations. Native image
  installation checks the VM layout. Regenerate native images when that
  layout changes.
* The freestanding services are in the [same VM crate](portable-runtime.md#one-runtime-crate).
  A standalone compiler selects the ABI descriptions it needs. Target code
  selects only the services required by its linked program.

* `llvm-loop-simd` packs independent loop recurrences and typed array operations on SIMD targets.
  `gc-embedded` and `gc-minimal` select smaller heap layouts. `mem-stats` counts allocations and
  `system-allocator` uses the system's allocator, for memory sanitizers.
* `napi`, `bun`, `sqlite`, `http2`, `cluster`, `dgram` and `wasi` are extensions of `node`. Without `cluster`,
  `net` servers cannot listen. Leaving `napi`, `bun` and `sqlite` out removes native addons, FFI and
  SQLite from the binary; [security.md](security.md) has the limits you can set while running.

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
isolated check. The following commands build and run the Luau-only integration
tests and inspect the resolved normal and build dependencies.

```sh
cargo test --locked -p lumen-cli --no-default-features --features luau --test langs
python3 -B scripts/cli_features.py --features luau
```

On Linux add `--binary target/debug/lumen-cli` to inspect the language list
and demangled symbols with GNU `nm`. The script expects an unstripped executable
and a reduced profile without optional host services. It checks Cargo's
normal and build dependency graphs, including features on shared crates.
It checks that selected frontends receive native compiler features,
checks the freestanding ABI separately from destination runtime services,
and rejects symbols from disabled frontends and backends. The isolated CI matrix
runs a program in each single-language build, plus `js,jit`,
`js,typed,llvm-loop-simd`, `luau,llvm` and `luau,aot`. It also exercises the host without extensions,
with the compiler alone, with timers and with Node. Separate checks cover
image-only and text-only DOM profiles and signing without a system provider.

Set `LUMEN_LLVM_LIB` to require a specific LLVM
shared library for export tests.
