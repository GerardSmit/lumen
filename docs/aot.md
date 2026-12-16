# Ahead-of-time compilation

Use the [LLVM backend](llvm.md) for LLVM bitcode, relocatable objects or standalone
numeric functions with a C ABI. It shares the VM translator with native images and
has its own output formats and loading commands.

Lumen implements AOT-BC (AST headers, deferred bytecode and optional source) for every
language and AOT-MC (machine code from the shared JIT's ahead-of-time path) for the
shared-VM languages and JavaScript, plus standalone packaging and link mode. AOT-BC retains
its AST fallback for refused bytecode functions. The former JavaScript native tier
(format-7 images with AST-free function/class/module metadata, native glue, initialized-heap
snapshots and the compilerless `aot` profile) is deleted; JavaScript AOT-MC is the bytecode
bundle with the shared JIT's machine code (see [Shared-VM languages](#shared-vm-languages)).

## Host tools

```text
lumen-cli target host.target
lumen-cli target-device COM3 device.target
lumen-cli inventory COM3 installed.inventory
lumen-cli compile app.mts --tier bc --target host.target -o app.lbc
lumen-cli run app.lbc
lumen-cli sign-native app.lmc --key seed.bin --output app.sig --public-key app.pub
lumen-cli pack-install app.lmc --name app --entry app.mts --output app.lumup --signature app.sig
lumen-cli upload COM3 app.lumup --target-out device.target
```

`compile` uses the same walker as `include_js!`. Entries default to ES modules;
`--script` selects a classic script. `--node-modules` bundles resolvable package
dependencies, including CommonJS wrappers. `--keep-source` retains function text.
TypeScript uses the existing type stripper. An output that aliases any bundled
source is rejected. Luau, GDScript and Python entries go through the shared-VM
path described in [Shared-VM languages](#shared-vm-languages).
The walker has a closed-world mode (used by `pack-install --entry`): it requires literal
imports and requires to resolve into the bundle, rejects excluded dependencies,
and requires an explicit module list when computed dynamic imports are present.
The same checks cover classic scripts and ES module entries.
`compile --tier mc` writes the bytecode bundle with the shared JIT's machine code.
`compile` also reads the first declared project configuration from
`package.json` (`lumen`), `pyproject.toml` (`tool.lumen`), `lumen.json`, or
`lumen.toml`; `--config` selects a file and command-line entry/tier/output
flags override project defaults. Bytecode-compatible entry, profile, module,
source-retention and package-walk settings are implemented, alongside module
trimming, signing, executable packaging and runtime variant selection.
Unsupported compression/resource-phase options fail explicitly.
Target files contain the binary description of the running engine. `--target @COM3`
queries a serial target directly; `@device` uses `LUMEN_AOT_DEVICE`. `target-device`
queries one serial device at 115200 baud (override with `--baud`) and writes its
target file; `inventory` prints policy-accepted installed apps, their source hashes,
and whether their fingerprint is stale, and saves the binary inventory. `upload`
queries the same target, rejects incompatible native blobs
before sending, then prints the device's install result. Named project targets
resolve descriptor/device and packaging defaults. AOT-BC target checks
require matching Lumen version and bytecode fingerprint, and a profile with a VM.

## Shared-VM languages

Luau, GDScript and Python run on the shared VM (`lumen_vm::bytecode`), and their AOT
images are built on it rather than on the JavaScript compiler:

```text
lumen-cli compile app.luau --tier bc      # app.lbc, also .gd and .py
lumen-cli compile app.luau --tier mc      # app.lmc, also .gd
lumen-cli app.lbc args...                 # the image names its language
lumen-cli compile app.gd --tier mc --exe  # standalone executable
```

| Language | AOT-BC | AOT-MC (host x86-64 / AArch64) |
|---|---|---|
| Luau | yes | yes |
| GDScript | yes | yes |
| Python | yes (code objects) | no |
| JavaScript | chunk bundle with prototype images | the bundle with machine code per unit (below) |

**Bytecode images.** `lumen_vm::bytecode::image` serializes a prototype tree: code words,
line table, inline-cache slot count, frame shape, debug names, constants and the
language's per-prototype data (both through the language's `ImageCodec`), and the native
hints (`request_native`, parameter guards). Decoding rebuilds each prototype through
`Proto::from_parts`, which runs the bytecode verifier; extension ops are the language's
and are not verified, so images must come from a trusted producer (or be signed:
`--signing-key` works for every language). `lumen_common::aot::vm_image` frames the tree
in the format-6 section container with its own codec version (manifest: language,
fingerprint, Lumen version, entry name; then the prototypes and an optional language
section). The fingerprint covers the core op table, the value layout and the codec
version, and images from another Lumen version are refused.

- Luau images hold a chunk's main prototype; string and class-shape constants are
  re-interned on load, and imports resolve against the loading environment as
  `luau_load` does.
- GDScript images hold the class graph of every script the compile loaded (classes,
  methods, constants, static variables, signals, inner classes, lambdas, typed arrays and
  dictionaries, packed arrays and host value constants such as `Vector2`); static
  initializers run at load in compile order.
- Python's shared loop translates code objects into prototypes when they first run, so a
  Python image keeps the module's code object tree (instructions, line table, names, frame
  shape) instead; constants other than code objects use the `marshal` encoding.
- JavaScript keeps its bundle container (format 6: units, AST, kept text, the chunk
  store), because the shared loop runs the compiler's chunks: extension instructions name
  JS ops by pc and a chunk's function templates are the unit's AST nodes. Each chunk entry
  of a unit's bytecode section ends with its shared-loop prototype: the image fingerprint
  and the `lumen_vm::bytecode::image` encoding of the translated prototype, with JS's
  `ImageCodec` (`shared::image`: the primitive constants, including BigInts and the
  translator's `Empty`, and the translation tables of `translate::Data`). Loading attaches
  the decoded prototype to the chunk instead of translating it; an absent or foreign image
  (another build) falls back to translating. `compile --tier mc` writes the same bundle
  with machine code
  stored after each unit's bytecode section (`PrecompileBundle::set_shared_native`): the
  functions the unit's chunks translate to, compiled by `jit::aot` into a format-7 native
  container (language JavaScript) that follows the section's own length. Loading a unit
  with such an image decodes all its chunks and installs the code before anything runs.
  Output keeps the `.lmc` extension; it is a bytecode bundle, which `run` loads like `.lbc`.

**Native images.** The shared JIT translates each prototype ahead of time
(`translate::Hints::aot`, `lumen_vm::bytecode::jit::aot`). The prototype, inline-cache
cells, call-site caches, call epoch, helpers and static tables are `symbol_addr`
GOT symbols. String keys come from the frame's constants. Code cannot depend on
addresses, field shapes or call feedback observed in the process building the image.

A language can provide `Lang::AOT_SLOT_FIELD` to look up a field using the loaded
prototype's live cache. The normal helper fills a cold cache. When a nearby call
uses the result register, the VM passes a `SlotAccess::ReadCallee` hint. JavaScript
checks own data properties and, at those call sites, one prototype hop. It checks
the receiver and holder shapes, entry bounds and descriptor before reading the
current value. Stores stay on the receiver and require a writable field and
exclusive storage. Misses take the usual language path. Nested functions under an
interpreted JavaScript parent keep their installed code across lazy body decodes.

Two independent decodes must produce matching IR, symbols and image metadata.
The compiler compares the structures directly, including signatures, call
effects, alias information, guard PCs and entry layouts. It omits a prototype
whose translations differ or whose constants could point into the binary's
helpers. `target_codegen::compile_aot_owned` verifies and optimizes
the matching IR once before target lowering. The default [IR level](ir-optimizer.md)
is `size`. `aot_image::link` produces the format-7 container with language, bytecode,
loop entries, guard PCs, entry register kinds, call-site counts and GOT symbols.

Without feedback the code guards numeric operations and resumes in the interpreter
when a guard fails. Normally the JIT can recompile with wider types. Prototypes
requested as native in source (`@native` or `--!native` in Luau, typed parameters)
compile without speculation. Unsupported prototypes retain their bytecode.

Set `LUMEN_VM_JIT=aot-only` to use installed native code and bytecode fallback
without compiling at run time. `LUMEN_VM_JIT=off` disables native entry entirely.
`LUMEN_VM_JIT_LOG=1` reports skipped prototypes, installation failures, installation
counts and the first VM entry into each installed body. A direct native-to-native
call need not pass through that entry hook. The [JS benchmark](js-benchmark.md)
loads images in a separate process and checks for actual native execution.

Helpers are addressed relative to an anchor function. The loader compares a hash
of the first bytes of each helper with the producer's hash. Use the same build to
compile and load an image. If the hashes differ the bytecode runs instead.
`--exe` embeds the image into the same binary.

**WebAssembly.** The wasm backend compiles a function into a module over the engine's own
memory and function table, with helper calls as `call_indirect` through table slots the
running engine assigned. An AOT wasm module would need those helpers as named imports
(and `symbol_addr` as imported globals, which the backend rejects today), plus an embedder
that instantiates such modules against the engine's exports. That is a backend change in
`lumen-codegen::wasm`, not a front-end one; it is not implemented.

**Remaining.** Python native images (its prototypes come from code objects at run time;
the native path needs the translation done at compile time). Native images that survive a
rebuild need a stable helper table instead of anchor-relative helper addresses. Further language-specific
field layouts can opt into the relocated cache hook described above.
JavaScript images move to the shared codec once every chunk translates (the bundle still
carries the stack-VM chunks that generators, async functions and derived constructors run).

## Ownership and shared formats

`Precompiled::from_static` remains a constant constructor for embedded blobs.
`Precompiled::from_bytes(Arc<[u8]>)` wraps owned bytes; `Engine::load_precompiled_owned`
and `Runtime::run_precompiled_owned` are conveniences. Deferred AST, bytecode,
line tables and kept text retain shared byte ranges. Dropping the caller's blob
does not invalidate functions. `Precompiled` is `Clone`, and `as_bytes` borrows for
the lifetime of that handle; it is no longer `Copy` or universally static.
Static store caches keep their existing behavior. Owned stores avoid those
process-wide address-keyed caches, preventing stale entries after allocation reuse.

`lumen-common` owns the section-table codec, target wire encoding, byte-range
ownership, LZH and bounded decompression. The JS container preserves format 6 and
checks bytecode fingerprints. It rejects overlapping payloads, header/table aliases,
overflowing offsets, unsupported flags, duplicate manifests, duplicate line
sections and malformed manifest/line varints. Language-specific manifests and
AST/bytecode codecs remain in the engine. A separate format-7 native envelope now
tags JavaScript or Python and requires code, data and GOT sections while rejecting
AST/bytecode sections. The parser now validates the shared function table and
function GOT indices before a blob can be signed. The shared GOT codec validates ordered, complete slots and
resolves them before writing any pointer. The engine's `TargetSpec` reports `native_fp = 0`: shared-JIT images carry their own
fingerprint (`lumen_vm::bytecode::jit::aot`), which the bundle loader checks.

`lumen-codegen::target_codegen::compile` selects the existing x86-64 or
AArch64 backend and ABI from `TargetSpec`, so an x86-64 host can generate
AArch64 instructions. `compile_aot` applies the size pipeline without loop
unrolling and converts direct calls to GOT references
using a front-end-supplied import-id to GOT-symbol mapping. The IR's
`symbol_addr` instruction also loads relocatable pointers through the GOT;
ordinary JIT linking rejects it. AArch64 calls to the
same imported function share one GOT branch stub per compiled function;
`aot_image::link` fixes PC-relative displacements on the host, emits ordered
typed GOT relocations, folds functions with identical code and GOT references,
and page-aligns code before the writable GOT. Its
`encode_native` method writes the format-7 envelope. The
`encode_native_with_locations` method embeds validated function-relative
locations for local diagnostics. The
loader must preserve that relative virtual layout. XIP targets also align the
code section's file offset to a target page.

The native data section has a shared version-3 prefix of validated function
code ranges and a sorted table of required built-in modules/native names with
signature hashes, followed by an opaque language-specific payload. Native GOT
import indices are checked against this table. The loader resolves every
required import before allocating executable memory and reports the missing name.
An optional `SEC_NATIVE_LINES` section carries versioned source names and
function-relative locations; the container rejects paths or offsets outside
the corresponding function.
The loader retains embedded locations in owned memory, so `LoadedNative::source_at`
can resolve a faulting PC without allocation.
`lumen-bind` descriptors now expose a hash of their generated argument, result,
role and parameter contract for the host/device native table.
`lumen-os::native::load` validates that prefix, the format-7 blob and target,
calls the embedder's signature-policy callback, allocates contiguous code/GOT
pages, resolves function slots and the remaining GOT entries, and seals only
copied code RX. For XIP placement an optional mapping callback maps the signed
code bytes RX beside fresh RW/NX GOT pages, without copying or sealing code.
The shared container also computes and validates the code/GOT mapping length,
including page separation and XIP section placement; the producer, uploader,
installer and loader call this same check. Bitnest rejects an install whose
mapping exceeds its available AOT reservation before replacing a storage slot.
Embedders must install a page mapping backend with cache maintenance.
`lumen-os::native::install_host_backend` now provides copied-code mappings on
Windows and non-macOS Unix hosts, using the existing OS page primitives and
sealing only code pages. The loader and host target share the OS-reported page
size, including `GetSystemInfo` on Windows; macOS
still needs a GOT-compatible `MAP_JIT` mapping backend.
Bitnest now registers a copied-code backend backed by an independent 8 MiB AOT
reservation and seals only the code prefix. Its JIT reservation is omitted
in the NoJit profile. XIP mapping remains unavailable there. The loaded image
exposes validated entry pointers by function index. It retains the hash of the
loaded blob and maps an in-range program counter to a `(blob hash, function
index, code offset)` location; folded functions use the lowest index at a
shared address. Kernel fault-hook registration and blackbox emission remain
outstanding.
JIT executable and scratch page allocation live in `lumen-os::jitmem`, with
the old `lumen-codegen::jitmem` path re-exported for existing callers. The `jit`
feature defaults on; `compiler` and `jit` control source/VM and JIT code separately.
The target now reports its page size and built-in module-table hash. Host
linking uses the reported page size for the code/GOT boundary, and the mapping
backend rejects a mismatch. Empty/parallel and versioned host Node catalogs
have explicit table hashes.

`lumen-crypto::native_signature` signs exact native
blob bytes with Ed25519 and verifies detached signatures against an allow-list.
`lumen-common::aot::install` defines length-bounded HELLO, TARGET, INSTALL and
RESULT frames, with a CRC covering each header and payload. INSTALL carries a
single-component app name, SHA-256 source hash and validated native blob.
The receiver can inspect the bounded frame length before allocating its buffer.
`install::Receiver` accepts partial serial/USB reads, validates the header before
reserving payload memory, and exposes a complete frame for CRC checking.
`authorize_install` then checks the running target and either a trusted
Ed25519 signature or an explicitly enabled unsigned development policy before
storage or mapping.
`lumen-cli sign-native` writes a detached Ed25519 signature from a 32-byte seed
and can export its 32-byte public key for a device allow-list;
`pack-install` creates the install frame. `--entry` walks the closed-world module
graph and hashes every source and package manifest read by the bundler. Use
`--node-modules` for package dependencies, `--module` for computed import targets,
and `--script` for scripts. Additional `--source` files are included; without a
walked entry/script/module, at least one `--source` is required. The hash covers
sorted paths relative to the current directory and their contents, with lengths
and a format tag in the SHA-256 input. `--source-root DIR` selects a different
root for graph paths and the hash. Sources outside that root are rejected.
Bitnest's registered `aot-install` service now recognizes the frame magic on
the existing console listener, answers HELLO with a target frame, and rejects
or stores INSTALL frames according to the target and signature policy. It writes
alternating generation-numbered, CRC-checked slots under `/apps`; slot selection
also rechecks the signature policy. Inventory reports the highest accepted generation
for each app as current or stale against the running target; it does not launch
an app. An otherwise compatible blob is stale if its code/GOT mapping exceeds
the device's current AOT reservation or violates page placement.

`Engine::target_spec()` and `lumen::target::host()` report the linked engine.
`native_fp = 0` means the engine has no format-7 loader of its own. AArch64 features come from host detection
or the embedder's fixed system intersection; other targets currently report zero.
The target wire format uses `LUMTGT02` and 88 little-endian bytes, with
validated enum tags, architecture, ABI, pointer width, page size, built-in
module hash, profiles and execute-in-place ranges. Bytecode-only
`LUMTGT01` files remain readable; native targets must use version 2.

## Verification and measurements

Host tests cover ownership release, deferred bodies, bytecode, kept function text,
stack-trace lines, target/container rejection and a source-free CLI round trip.
`Precompiled::validate()` decodes all AST bodies and bytecode without running JS.
It reports corrupt chunks; lazy loading retains the AST compilation fallback.
Decoded chunks validate operand ranges, parameters, captures, function/name/cache
references, branches, stack merges, handler flow and the declared maximum stack.
Generator resumes and async iterator closing have their own stack effects. The chunk fingerprint changed with the added
stack-bound field; the outer format-6 container remains unchanged.

`fuzz/fuzz_targets/precompiled.rs` parses container/target bytes, strictly validates
owned payloads and registers modules without executing JS. A deterministic test
mutates every byte of a generated blob with three replacement values. The Windows
runner `tools/verify/lumen-aot-fuzz.ps1` builds valid corpus/target seeds and runs
nightly cargo-fuzz with AddressSanitizer, bounded input size, time and memory. It
also generates a valid format-7 envelope with a GOT relocation for the native parser.
On 2026-10-02, the runner completed 2,012 inputs in 121 seconds on Windows/MSVC
without a crash. After adding the native seed, a second run completed 537 inputs
in 31 seconds without a crash. These short runs do not replace a sustained campaign.
With a GOT-bearing native seed, a five-minute follow-up completed 6,319 inputs
in 301 seconds without a crash.

The Windows host validation passed 853 `lumen` library tests, 144
`lumen-common` library tests, five `lumen-aot` tests across all targets and the
CLI round-trip test. The new fuzz target passed a nightly host `cargo check`.
After the GOT codec change, the targeted AOT suite passed 159 common, 10
precompiled, two `lumen-aot`, 62 bytecode and one CLI test. Bitnest's virt GUI
QEMU check and A7Z cross-build both passed.
These checks do not establish native execution or device installation support.

Initial release host measurements on the small Bitnest corpus plus Lumen's
self-contained HTTP parser fixture (JIT eager mode):

| Program | Functions / chunks | Bytecode store bytes | LZH bytes | Exercised JIT bytes |
|---|---:|---:|---:|---:|
| arithmetic | 2 / 2 | 198 | 201 | 4,432 |
| objects | 6 / 6 | 635 | 530 | 34,172 |
| shell | 1 / 1 | 186 | 189 | 1,104 |
| HTTP parser fixture | 55 / 55 | 15,708 | 9,481 | 978,367 (34 JIT units) |

The LZH frame makes the two smaller stores larger. No compression default is
selected from this corpus. The HTTP parser's exercised JIT code is about 62
times its bytecode store, despite compiling only 34 of 55 functions during
the run; this strongly motivates `-Osize` but is not an AOT-MC size forecast.
The larger test262/real-app corpus and native
function/code-cache measurements are still required.

`tools/verify/lumen-aot.ps1 -Measure` now writes `host-functions.csv` alongside
the summary. Each row pairs a precompiled function index and exact encoded
bytecode length with an exercised JIT compilation. In the HTTP parser fixture,
function index 39 has 4,123 bytecode bytes; two whole-function versions and one
loop version total 795,888 native bytes (81% of the fixture's observed JIT code).
The largest single version is 305,088 bytes. These are runtime variants, not
one AOT-MC function, and unexercised functions have no JIT row.
The verifier checks that every recorded JIT row has a function index and
bytecode size and that their native bytes sum to the summary total.

The `lumen` example `aot_measure` loads generated AOT-BC blobs and emits CSV for source,
function/chunk/refusal counts, raw and compressed blob sizes, bytecode-store LZH
size and host decode throughput. It does not supply native code sizes, parser/VM image
deltas, device timings, RSS or a compression go/no-go decision.

As a full-profile image baseline, `llvm-size` reported 8,223,272 bytes of text,
121,840 bytes of data and 4,194,640 bytes of BSS for the verified virt kernel
on 2026-10-02. The A7Z cross-build reported 8,292,684 bytes of text, 121,736
bytes of data and 3,490,192 bytes of BSS. The parser/compiler/VM-free image
does not exist yet, so these baselines do not establish the saving from the AOT
runtime split.


# Host configuration and deferred measurements

`compile` accepts `--profile full|nojit`, repeated `--module FILE`,
`--source-root DIR` and `--compression false|auto|lzh`. AOT-BC compression
controls the source store; it does not compress native code. `sourceRoot`
(`source_root` in TOML) selects the module-key root. CLI values override project
defaults. Malformed higher-priority project files are reported during discovery.
`trim: false` and empty assets/locales lists are valid inactive settings; active
unsupported options still fail explicitly.

`--trim modules` writes `app.trim.txt` with retained inputs,
required native modules, warnings and output size. The import walker retains
declared roots and their transitive imports; observable members are retained
conservatively.

The Bitnest `tools/verify/lumen-aot.ps1` runner accepts an explicit `-Corpus`,
`-OutputDirectory`, and `-DeviceImages` list. `-Measure` records corpus/image
SHA-256 hashes and sizes, compares compressed and raw AOT-BC blobs, and requires
two identical compilations to produce identical bytes. `-Fuzz -FuzzSeconds N`
runs the precompiled payload fuzz target for a bounded campaign. These additions
have not been run during this implementation pass. They do not establish native
compression, device startup, steady-state or RSS results.

### Standalone host images

`compile ENTRY --exe -o APP` embeds the blob into the current CLI runtime stub;
`--stub FILE` selects an explicitly built runtime instead. Startup discovers the
payload before command dispatch, so arguments such as `compile` belong to the
embedded application. Windows uses `LUMENAOT` RCDATA and accepts
`--windows-subsystem console|gui`. ELF64 uses `.lumen_blob` and `.note.lumen`;
the runtime maps its executable read-only. Thin Mach-O64 uses `__LUMEN,__blob`
and requires a macOS host for ad-hoc signing. Mach-O stubs need header padding
and classic dyld fixups; chained-fixup stubs require relinking first. Signed PE
stubs must be supplied unsigned, then signed after embedding. Stub architecture
must match the target. The default stub is Full; a NoJit stub must be built explicitly.

AOT-BC compilation accepts `--signing-key env:NAME|file:PATH` and project
`signing.key`. Files contain the raw 32-byte Ed25519 seed; environment values
contain 64 hexadecimal digits. Compilation writes `OUTPUT.sig` for the
blob. For standalone output this signs the embedded payload, not the OS executable;
platform executable signing remains a separate step. Output aliases of key files
and bundled sources are rejected.

`--mode link --runtime-lib FILE` emits a temporary deterministic COFF/ELF/Mach-O
object and invokes the native linker with the static runtime.
Build `lumen-exe-runtime` for the selected target/profile first. Its C `main`
loads the linked `lumen_aot_blob_start/end` slice and passes process arguments to
the application. `--linker PROGRAM` selects a toolchain, and repeatable
`--link-arg ARG` supplies the libraries/flags reported by Rust's
`--print native-static-libs` for that build. Runtime Cargo features select Full or
NoJit and optional Node groups. Link mode takes AOT-BC only: the object contains the
blob and empty linked-code ranges.

Project `targets` entries select named output defaults with `--target NAME`.
They accept `exe`/`out`, `os` (`linux`, `windows`, `macos`), `arch`
(`x86_64`, `aarch64`), `mode`, `subsystem`, `icon`, `stub`, `runtimeLib`,
and either `descriptor` or `device`. Paths resolve against the project file;
CLI flags override named defaults. Cross architecture and runtime profile
selection require a matching runtime descriptor or queried device. Link mode
selects ELF/COFF/Mach-O from `os` or `--os`, including macOS x86-64 where the
calling convention alone cannot identify the object format. Windows ARM64
standalone output uses the Windows ARM64 calling convention and unwind records.

`runtimeCatalog` or `--runtime-catalog FILE` selects prebuilt runtime variants;
`LUMEN_RUNTIME_CATALOG` and `runtime-catalog.json` beside the CLI are discovery
options. Format 1 contains a `variants` array. Each entry declares `os`, `arch`,
`profile`, `features`, `descriptor`, and `stub` and/or `runtimeLib`; optional
`locales` records its compiled locale selection. Paths resolve against the catalog.
Selection computes the app's import/source feature union and chooses the smallest
compatible feature/locale set. The descriptor must match the compilation target.
`OUTPUT.runtime.json` records the runtime Cargo arguments and locale environment.
Core builtin groups remain in the runtime; selection currently trims existing
optional Cargo groups. The catalog must describe the actual built runtime.

`assets` and repeatable `--asset GLOB` embed deterministic, sorted file archives.
Configuration patterns resolve against the project directory, independent of
module `sourceRoot`. Symlinks are skipped and unmatched patterns are errors.
Standalone startup mounts assets read-only at `/lumen-assets`; for example
`node:fs.readFileSync('/lumen-assets/assets/logo.svg')`. Filesystem open/read/stat
use the existing VFS overlay, and writes to embedded paths fail. Embedders can use
`Runtime::install_embedded_assets` or the borrowed common
`aot::assets::from_blob(...).get(path)` archive API.

`locales` or `--locales en,nl` selects runtime locale data through the generated
build plan's `LUMEN_LOCALES` environment. English fallback is retained. An omitted
selection retains all locales. Selected runtime builds omit locale formatting
branches and stop advertising omitted languages; shared canonicalization and
regional tables remain. Prebuilt variants must be rebuilt with this environment
or selected from a matching runtime catalog to realize data reduction.

CLI trimming defaults to `modules`; `--trim false` disables it.

Link mode consumes a static runtime archive, creates an exclusive temporary
object, links with section collection and deterministic identifier options, and
removes that temporary object after success or failure. It discovers bundled
`rust-lld` beside the CLI or in the current Rust sysroot. Unix uses Clang for
CRT/SDK search paths when available, then the system `cc`; Windows falls back
to `link`. `--linker`, `LUMEN_LINKER`, or Unix `CC` overrides discovery. Target
SDK/CRT and native dependency libraries are still required; cross-OS links need
an explicit linker and SDK arguments through `--link-arg`.

On Unix `--linker` selects a compiler driver, such as `clang`; raw LLD cannot
supply CRT/SDK paths through this interface. Select it with
`--link-arg=-fuse-ld=PATH`. Windows `rust-lld` receives `-flavor link`.

Build a host link-runtime catalog with
`tools/build-lumen-runtimes.ps1 -OutputDirectory PATH -Profiles nojit,full`.
`-Features parallel,intl` adds optional groups; `-Locales en,nl` selects primary
language data. The script builds each staticlib with isolated Cargo output,
runs a matching-feature descriptor probe, and publishes `runtime-catalog.json`
only after all variants succeed. It produces host link variants; cross-target
descriptor probes require execution on the corresponding target host. Stub
variants must be supplied separately. This workflow has not yet been executed.

`tools/verify/lumen-aot.ps1 -Measure` now produces `native-variants.csv`
(untrimmed host native blob sizes and repeated-build SHA256 comparison),
`native-compression.csv` (whole-container and individual-section LZH frame
sizes, median/min/max decode latency and MiB/s), and
`native-compression-environment.json` (host/compiler identity and method).
The codec uses five batches lasting at least 100ms each, excluding file IO and
compression while including decoder allocation/free. Round trips and encoder
determinism are checked before timing. These additions have not yet run.
The generated frames are experiments, not runnable compressed native images.
Host decode rates cannot establish target-core startup, RSS, cache pressure or
steady-state performance; compression defaults remain unchanged pending those
measurements.
