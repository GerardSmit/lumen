# C# on Lumen: the base class library (P1-6, Corelib)

Companion to `csharp-plan.md`. Decides which `System.Private.CoreLib` the CIL runtime loads, inventories
what that CoreLib needs from the runtime, and records the Rust natives written so far.

## Recommendation

Load **Mono's `System.Private.CoreLib.dll`, unmodified, as IL**, starting with the `browser-wasm` image, and
implement its internal calls in Rust on `lumen-common` / `lumen-os`.

Why, in one line each:

- It was written for an embeddable runtime and an interpreter. Its runtime contract is *opaque handles plus
  internal calls*, not object layout: no `MethodTable` pointers (0 source references, against 291 in
  CoreCLR's and 395 in NativeAOT's CoreLib), no GC-handle-backed `RuntimeType`, 7 `RawData` tricks.
- It is the smallest: 4.9 MB of IL-only image (CoreCLR ships 16 to 18 MB because of ReadyToRun code).
  Trimmed for a game-style app it is about 1.1 MB (0.38 to 0.45 MB brotli for the whole framework set).
- The browser-wasm image is built for a single-threaded cooperative host: the thread pool and timers run on
  one event loop (`ThreadPool.MainThreadScheduleBackgroundJob`, `TimerQueue.MainThreadScheduleTimer`),
  which is what Lumen's coroutine runtime offers. One IL image then serves web, desktop and phones with the
  same `TARGET_*` constants, so scripts behave identically everywhere.
- Its OS surface is `libSystem.Native` (84 entry points, 45 reachable from a game-style app) plus 33 `Globalization.Native` ones that
  invariant mode never calls, and `lumen-os` already has the file, process, clock and errno services behind
  them.
- MIT, from NuGet (`Microsoft.NETCore.App.Runtime.Mono.browser-wasm`), pinned by version. The image is not
  edited, so the "vendored files stay unmodified" rule holds. It is fetched by a script (like
  `scripts/cpython-fetch.sh`), not committed (4.9 MB).

Decisions this leaves open and the answers chosen:

- *`nint` width.* The wasm image is built `TARGET_32BIT` (the 64-bit images are `TARGET_64BIT`). Run it with a
  4-byte `nint` and an emulated 32-bit linear space for unmanaged memory (`NativeMemory`, `stackalloc`
  to pointers, `fixed`). Managed references never are addresses, so this only constrains unmanaged code.
  A second, 64-bit threaded image (Mono `android-arm64` / `linux-x64` pack: 497 entry points, same IL
  otherwise, 27 differences) stays a drop-in later; the inventory already records both (`flavors` column).
- *Custom flavour.* If a `TARGET_LUMEN` build is ever wanted (for example to drop the browser thread-pool
  shims), build it from the unmodified source tree: `libraries/System.Private.CoreLib/src` plus
  `mono/System.Private.CoreLib` plus Lumen's own partial classes in a separate directory, compiled with the
  Roslyn Lumen already keeps warm. Not needed to start.

## 1. Which CoreLib

All counts are from the compiled images (a metadata scan, `scripts/cil-icall-inventory.cs`) except the
source columns, which are `rg` counts over `D:\Sources\runtimelab\src` (feature/NativeAOT-LLVM, 2026-12).
"Entry points" are methods the runtime must supply: `InternalCall`, `QCall` (CoreCLR's
`DllImport("QCall")`) and `PInvoke` (`libSystem.Native`, `libSystem.Globalization.Native`, Win32).

| | CoreCLR (linux-x64, 11.0.1) | CoreCLR (win, 10.0.8) | NativeAOT (linux-x64, 10.0.8) | Mono (browser-wasm, 10.0.8) | Mono (android-arm64, 10.0.8) |
|---|---|---|---|---|---|
| Image size | 17.9 MB (R2R) | 16.0 MB (R2R) | 5.7 MB | **4.9 MB** | 5.0 MB |
| Types / methods | 2913 / 44951 | 2898 / 42371 | 3183 / 44398 | 2561 / 39481 | 2611 / 39965 |
| IL bytes | 1.70 MB | 1.59 MB | 1.60 MB | 1.40 MB | 1.45 MB |
| `InternalCall` | 200 | 208 | 193 | 367 | 369 |
| `QCall` | 328 | 389 | 0 | 0 | 0 |
| `PInvoke` | 162 (123 `libSystem.Native`, 37 Globalization) | 262 (148 `kernel32`, 35 `advapi32`, ...) | 235 (116 `libSystem.Native`, 58 `*` runtime imports, 38 Globalization, 19 `kernel32`) | 117 (84 `libSystem.Native`, 33 Globalization) | 128 |
| **Entry points** | **690** | 859 | 428 (+10 `RuntimeExport`) | **484** | 497 |
| After ILLink on a game-style app (reachable) | 384 | 442 | not measurable (needs ILC) | **224** | n/a |
| `[Intrinsic]` methods | 3127 | 2831 + 46 | 2901 | 3266 | 2808 |
| of which placeholder or bodyless | 220 | n/a | n/a | 609 (442 are Wasm ISA) | n/a |
| `RuntimeImpl` (delegate and array shapes) | 282 | 278 | 292 | 278 | 278 |

Source-level coupling to the runtime's object model (`rg` over the flavour-specific tree, with the shared
`libraries/System.Private.CoreLib/src` tree, 1745 files and 521k lines, common to all):

| | CoreCLR | NativeAOT | Mono | shared |
|---|---|---|---|---|
| Flavour files / lines | 151 / 40k | 283 / 36k | **112 / 21k** | |
| `MethodTable` references | 291 in 26 files | 395 in 44 files | **0** | 36 in 4 |
| `EEType` / `EETypePtr` | 0 | 421 in 20 | 0 | 2 |
| `RawData` / `RawArrayData` / `GetRawData` | 72 in 12 | 59 in 13 | 7 in 3 | 73 in 18 |
| `GCHandle` | 58 | 52 | 3 | 261 |
| `RuntimeType` references | 756 in 48 | 74 in 20 | 182 in 26 | 180 |
| `Unsafe.As<...>` | 89 | 117 | 22 | 1086 |

### CoreCLR CoreLib

- Tied to its object model. `object.GetType()` is `RuntimeHelpers.GetMethodTable(this)` then field loads
  through `MethodTable*` / `AuxiliaryData`; casting (`CastHelpers`: `IsInstanceOfAny`, `StelemRef`, ...),
  statics (`StaticsHelpers`), generics (`GenericsHelpers`) and exceptions (`ExceptionServices.InternalCalls`)
  are managed code that walks `MethodTable` memory. `RuntimeType` caches in a GC handle; `RuntimeTypeHandle`
  carries 48 and `RuntimeMethodHandle` 29 QCalls and internal calls; `MetadataImport` (24) hands out raw
  metadata. Loading it unmodified means emulating CoreCLR's byte-level heap and type structures: it fights a
  typed heap and the shared VM's value model.
- Shipped images are per OS (Windows: 148 `kernel32` imports). The Unix image exists in the NuGet runtime
  pack and uses `libSystem.Native`.
- 328 QCalls plus 153 internal calls plus 162 P/Invokes (690) is the biggest surface, and the reachable
  subset after trimming (384) is still 1.7 times Mono's.
- Licensing MIT. Unmodified: only by emulating the layout above.
- Pros: the reference semantics; the source we differential-test against is this one.

### NativeAOT CoreLib

- Designed for a precompiled world: allocation (`RhNewObject(MethodTable*)`), casting, type loading and
  reflection are `RuntimeImports` into the NativeAOT runtime or into compiler-generated metadata (the
  separate `System.Private.TypeLoader`, `Reflection.Execution` and `StackTraceMetadata` assemblies). Most
  coupled to `MethodTable` of the three (395 references, `EEType` 421). Reflection exists only through ILC's
  generated tables, so `Type.GetMethod`, `Activator.CreateInstance` and `Enum` names need those.
- 193 internal calls, 58 `RuntimeImport("*")` names, 10 `RuntimeExport` methods the runtime calls back into.
- Only used if Ember's NativeAOT release build is made the oracle. Not loadable unmodified on a typed heap.

### Mono CoreLib (evaluated seriously)

- Contract by name, not layout. A type or method is an `IntPtr` handle (`RuntimeTypeHandle`,
  `RuntimeMethodHandle`, `RuntimeFieldHandle`), `RuntimeType` and `RuntimeMethodInfo` are managed objects
  whose queries are internal calls on those handles (27 + 18 on types, 12 on methods, 8 on fields). Lumen
  implements the handles as indices into its own type table, which the runtime has anyway.
- Layouts the IL assumes are few and named: `string` (`_stringLength`, `_firstChar`), `Array`'s `RawData`
  (`Count`, `Data`), `Delegate` fields, `Exception` fields, `Thread`. Section 5 lists them.
- It is the only flavour with an interpreter path in production (Mono's `ee-interp`), so its corelib
  has already been made to run through an IL interpreter without a JIT and without ready-to-run code.
- Weaknesses: more internal calls (367) than CoreCLR (200) because Mono keeps per-member reflection and
  a few thread-pool pieces in the runtime; that is mostly reflection (`System.Reflection.Runtime*`,
  about 100) and diagnostics (28), both tier 2 or 3. The reachable set for a game app is 224.
  It also lags CoreCLR in a few BCL features: the 11.0.1 CoreCLR image has 22 `[Intrinsic]` methods on
  `AsyncHelpers` (runtime async), Mono 10.0.8 has three managed `Await` methods; P1-5 should read both.
- Licensing: package MIT; the `THIRD-PARTY-NOTICES` file in it lists the embedded third-party notices
  (Dragon4, Grisu3, xxHash, Unicode data, ...), which Lumen must carry along if it redistributes the image.

### Runtimelab source tree

Same MIT code as the images, 1745 + 112 files for Mono. It is the right input for a future custom flavour
(see above) and for reading semantics; it is not what we load now, because a build needs the dotnet/runtime
arcade infrastructure for no gain over the published IL.

### Loading without editing

The image is read by the metadata layer (`lumen-cil` P0) like any assembly. The runtime then holds a table
keyed `(type, method, signature)` of Rust natives (`corelib/icalls_inventory.rs` lists the keys) and a list
of managed methods to replace by Rust kernels (`REPLACEMENTS`, section 3). Nothing in the image changes.
To pin: `PackageDownload` of `Microsoft.NETCore.App.Runtime.Mono.browser-wasm` at one version in a fetch
script; the image is `runtimes/browser-wasm/native/System.Private.CoreLib.dll` in the package. Other
framework assemblies (`System.Linq`, `System.Collections`, `System.Console`, ...) come from the same
package's `runtimes/browser-wasm/lib/net10.0`, 171 assemblies, 17.1 MB, all IL.

## 2. The inventory

`crates/lumen-cil/src/corelib/icalls_inventory.rs`, generated and checked in; regenerate with

```
dotnet run scripts/cil-icall-inventory.cs -- <mono-wasm CoreLib> <mono-android CoreLib> <coreclr-linux CoreLib> crates/lumen-cil/src/corelib/icalls_inventory.rs
```

Contents (all data; `ICALLS` is sorted by `(ty, name, sig)`):

| Table | Entries | What |
|---|---|---|
| `ICALLS` | 499 | Every `InternalCall` (372) and `libSystem.*` P/Invoke (127) of the Mono wasm and android images, deduplicated: area, tier, signature, native entry, the Lumen function or service that implements it, which image has it. |
| `INTRINSICS` | 89 | Placeholder or bodyless `[Intrinsic]` methods outside the SIMD families, with the translator policy. |
| `INTRINSIC_FAMILIES` | 7 | ISA classes and `Vector*` families: counts and policy. |
| `REPLACEMENTS` | 25 | Managed methods worth replacing by a Rust kernel. |
| `HOST_ENTRIES` | 6 | Managed methods the runtime calls (startup, event loop, thread start). |

Tier 1 is what game scripts need (collections, LINQ, strings and formatting, `Math`, `Span`, console,
exceptions, delegates, `Enum`, `typeof` and basic reflection). Tier 2: common apps (files, environment
variables, working directory, member reflection and `MethodInfo.Invoke`, custom attributes, timers and
thread-pool hooks, `GCHandle`, `Marshal`, threads, time zones). Tier 3: later (Reflection.Emit, assembly
loading, EventPipe, ICU globalization, COM-like marshalling, advisory file locks, `LowLevelMonitor`).

| Area | T1 | T2 | T3 |
|---|---|---|---|
| Object and type (`Object`, `ValueType`, `Enum`, `Delegate`, `RuntimeHelpers`) | 21 | 0 | 1 |
| Reflection (`RuntimeType`, handles, member reflection, attributes) | 33 | 50 | 0 |
| Strings | 12 | 0 | 0 |
| Arrays and buffers | 16 | 0 | 0 |
| Math (`Math` + `MathF`, 24 each) | 48 | 0 | 0 |
| Threading, `Monitor`, `Interlocked` | 25 | 11 | 11 |
| GC | 11 | 9 | 0 |
| Exceptions and stack traces | 5 | 0 | 0 |
| Environment | 11 | 3 | 3 |
| Console and I/O (`Interop.Sys`) | 10 | 31 | 22 |
| Time | 3 | 2 | 0 |
| Marshal and native interop | 2 | 19 | 8 |
| Globalization | 0 | 0 | 37 |
| Assembly loading and `Reflection.Emit` | 0 | 5 | 61 |
| Diagnostics (EventPipe, ETW) | 0 | 0 | 29 |
| **Total** | **197** | **130** | **172** |

Of the 197 tier-1 entries, 48 (`Math`) and the clocks, errno and entropy ones now have Rust implementations;
the rest are runtime services (strings, arrays, type table, monitors, GC) that belong to the P1 agents.

`libSystem.Native` entries map onto `lumen-os` as the `lumen` column says: `Open`/`Close`/`Read`/`Write`/
`PRead`/`PWrite`/`LSeek`/`FStat`/`Stat`/`LStat`/`FTruncate`/`FSync`/`Unlink`/`MkDir`/`RmDir`/`Rename`/`Link`/
`SymLink`/`ReadLink`/`ChMod`/`Access`/`CopyFile`/`ReadDir`/`MkdTemp` onto `lumen_os::fs`, `GetEnv`/`GetEnviron`/
`GetCwd`/`ChDir`/entropy onto `lumen_os::proc`, clocks onto `lumen_os::sysnative`, errors onto
`lumen_os::errno` through `sysnative`. In a browser the `vfs` module is what `fs` runs on.

## 3. Rust kernels for hot managed code

CoreLib's scalar fallbacks (`IsHardwareAccelerated` is false) are correct but interpret a loop per element.
The runtime replaces these by method key, optionally and per tier (`REPLACEMENTS`): `SpanHelpers.IndexOf*`,
`LastIndexOf*`, `ContainsValueType`, `CountValueType`, `SequenceEqual`, `SequenceCompareTo`,
`CommonPrefixLength`, `Fill`, `ClearWithoutReferences`, `Reverse`, `Memmove`, `Buffer.Memmove`/`BlockCopy`,
`Marvin.ComputeHash32`, `Utf8Utility.TranscodeToUtf16`/`TranscodeToUtf8`/`GetIndexOfFirstInvalidUtf8Sequence`.
Number formatting and parsing (`Number.FormatDouble`, `TryParseFloat`) are managed Dragon4/Grisu/BigInteger
code with no internal call; `lumen_common::float` (shortest and fixed formatting) can replace them in tier 2.

## 4. Intrinsics the translator must handle

An `[Intrinsic]` method with a real IL body can simply run. These cannot, because their body is a
placeholder (self call, a bare `throw`, a constant) that the JIT is expected to replace; the scan flags them.

| Group | Methods | Treatment |
|---|---|---|
| `Unsafe.*` | 45 (36 placeholder in CoreCLR's image, 22 throw-only in Mono's) | Translator ops: `As`, `Add`, `AddByteOffset`, `Subtract`, `AreSame`, `IsAddress*`, `ByteOffset`, `NullRef`, `IsNullRef`, `AsPointer`, `AsRef`, `SizeOf`, `SkipInit`, `Copy*`/`Init*` blocks, `ReadUnaligned`/`WriteUnaligned`, `Unbox`, `BitCast`. They act on managed pointers; see below. |
| `MemoryMarshal`, `Array.RawData` | `GetArrayDataReference`, `GetReference`, `CreateSpan`, `Cast`, `AsBytes`, `TryGetArray` | `GetArrayDataReference(T[])` is the pointer (array, 0); `Span<T>` and `ReadOnlySpan<T>` are plain value types with a byref field. |
| `string` | `get_Length`, `get_Chars`, `GetRawStringData`, `FastAllocateString`, `Ctor*` | See string representation below. |
| `RuntimeHelpers` | `IsReferenceOrContainsReferences<T>`, `IsBitwiseEquatable<T>`, `SizeOf`, `ObjectHasComponentSize`, `GetRawData`, `IsKnownConstant` | Constants per instantiation (`IsKnownConstant` folds to false). |
| `typeof(T)` patterns | `typeof(T) == typeof(byte)`, `default(T) is null`, `Unsafe.SizeOf<T>()`, `sizeof(T)` | Fold at specialisation and drop the dead branch. This is required, not an optimisation: CoreLib writes `if (typeof(T) == typeof(char)) { ... Unsafe.As<T, ushort>(ref x) ... }` and the other branches are ill-typed for that `T`. |
| `Type`, `Object`, `Array` | `GetType`, `Type.GetTypeFromHandle`, `op_Equality`, `get_Length`, `get_Rank`, `GetElementSize` | Translator ops (`ldtoken` and `GetTypeFromHandle` fold to the type object). |
| `Interlocked`, `Volatile`, `Thread.MemoryBarrier`, `Monitor.Enter(object, ref bool)` | 12 + 2 + 2 + 1 | Plain read-modify-write ops on a pointer in a single-threaded image; atomic ops once threads exist. |
| `Math`, `MathF` | `FusedMultiplyAdd` and (CoreCLR image) the 22 others | Rust natives, `lumen_common::clr_math`. |
| `IsSupported` / `IsHardwareAccelerated` | X86 ISA 74 methods, Arm 18 to 28, Wasm 442, `Vector64/128/256/512`, `Vector.IsHardwareAccelerated`, `RuntimeFeature.IsDynamicCodeCompiled` | Fold to false. Everything gated behind them is dead code to drop. |
| `Vector128/256/512<T>`, `Vector<T>`, `Vector2/3/4`, `Quaternion`, `Plane`, `Matrix4x4` | 1549 + 790 `[Intrinsic]` methods with managed software fallbacks | Run the fallback. Note `Vector2/3/4`, `Quaternion` and `Matrix4x4`, the heart of game maths, are written on `Vector128<float>` in .NET 9 and later, so the fallback is slow. A 4 x f32 register type in the VM (Luau's `vector` is the model) with ops for the `Vector128<float>` and `Vector4` surface is the first performance item after correctness. |
| `AsyncHelpers`, `StubHelpers`, `StaticsHelpers` | CoreCLR image (`AsyncHelpers`: 22 there, 3 managed in Mono) | `StubHelpers` and `StaticsHelpers` are CoreCLR only; `AsyncHelpers` is P1-5. |

Byref model. `Unsafe.As<byte, T>(ref x)` and friends reinterpret memory. The translator's pointer is a fat
pointer (container, byte offset); primitive arrays and strings must therefore be raw little-endian
buffers (the `lumen-common` `buffer` store is that), so a reinterpretation is the same buffer with a
different stride. Structs with references need per-field typed storage and cannot be reinterpreted;
CoreLib only reinterprets blittable data. That is P1-2's decision; this document only records the demand.

String representation. CoreLib treats `string` as `{int _stringLength; char _firstChar}` and takes
`ref char` into it everywhere (`AsSpan`, `fixed`, `Concat`, `FastAllocateString` then fill by `ref`).
`lumen_vm::string` is a UTF-8 byte buffer with surrogates smuggled in (the JS and Python spelling), whose
UTF-16 positions need an index. A CIL `string` should be a UTF-16 buffer type of its own, mutable between
`FastAllocateString` and the first publish, converting to `Utf8Str` at the `lumen-bind` boundary;
`lumen_common::clr_text` is that conversion, with .NET's `OperationStatus` semantics.

Layouts the runtime must know by name (Mono image): `String._stringLength` and `_firstChar`;
`Array+RawData` (`Count`, `Data`); `Delegate` (target, method handle, invocation list); `Exception`
(message, stack-trace fields, `_HResult`); `Thread`; `RuntimeType` (an `IntPtr` handle field); `TypedReference`.
Runtime-synthesised members: 278 delegate methods (`.ctor`, `Invoke`, `BeginInvoke`, `EndInvoke`), array
members (`.ctor`, `Get`, `Set`, `Address`) and the generic array interfaces. Exceptions the runtime itself
creates: `NullReferenceException`, `IndexOutOfRangeException`, `InvalidCastException`,
`DivideByZeroException`, `OverflowException`, `ArrayTypeMismatchException`, `OutOfMemoryException`,
`StackOverflowException`, `TypeLoadException`, `MissingMethodException`, `InvalidProgramException`.

Static data. Roslyn puts constant array data in `<PrivateImplementationDetails>` RVA fields and reads it with
`RuntimeHelpers.InitializeArray` or `ldsflda` plus `ReadOnlySpan<T>` (`GetSpanDataFrom`); CoreLib's lookup
tables are built that way. The translator needs `ldsflda` of an RVA field to give a read-only pointer into
the assembly image.

## 5. Globalization

Start in invariant mode: `AppContext.Setup` is passed `System.Globalization.Invariant=true` (and
`System.Globalization.PredefinedCulturesOnly=true`) at startup, as the browser host does. Then:

- `CultureInfo` is always the invariant culture; `Interop.Globalization` (33 entry points, all tier 3) is
  never called. Casing and `char` classification use CoreLib's own embedded Unicode data
  (`CharUnicodeInfo`, simple case mapping in `InvariantModeCasing`), which is managed code and data in the image.
- String comparison with a culture is ordinal; `string.Normalize` and IDN are limited to what the managed
  paths support.
- Time zones are the exception that is not ICU: `TimeZoneInfo.Local` reads TZif data through file I/O or
  `Interop.Sys.GetTimeZoneData` / `GetDefaultTimeZone` (tier 2). `lumen_common::tzdata`, `tzrules` and
  `local_tz` hold the zones; what is missing is a TZif serialiser over them.

ICU later, entry point by entry point, on shared code where it exists:

| `Interop.Globalization` | Lumen |
|---|---|
| `ChangeCase`, `ChangeCaseInvariant`, `ChangeCaseTurkish`, `InitOrdinalCasingPage` | `lumen_common::case_transform` |
| `NormalizeString`, `IsNormalized` | `lumen_common::unicode_norm` |
| `ToAscii`, `ToUnicode` | `lumen_common::url::idna` |
| `GetTimeZoneDisplayName`, `IanaIdToWindowsId`, `WindowsIdToIanaId` | `lumen_common::tz*` plus a Windows-ID table |
| `GetSortHandle`, `CompareString`, `IndexOf`, `LastIndexOf`, `StartsWith`, `EndsWith`, `GetSortKey` (collation) | `crates/lumen/src/intl/collator.rs`: language-neutral core must be moved to `lumen-common` first (it is in the engine crate) |
| `GetLocale*`, `GetCalendars*`, `EnumCalendarInfo`, `GetLocaleTimeFormat`, Japanese era | `crates/lumen/src/intl/locale.rs`, same extraction |

## 6. Size on wasm

Measured with ILLink 10.0.8 (`illink -a app.dll -d <framework> --trim-mode link --feature
System.Globalization.Invariant true`, plus `UseSystemResourceKeys`, EventSource, startup hooks, COM and
`Debugger` switched off) on two sample programs: (1) `List`, `Dictionary`, `StringBuilder`, interpolation,
LINQ, `Span`, `stackalloc`, exceptions, `Stopwatch`, `Math`, `double.Parse`; (2) adds `Regex`, `async` with
`Task.Delay` and `Task.WhenAll`, `HashSet`, `Queue`, `Stack`, `Guid`, `Random`.

| | Untrimmed | Trimmed, sample 1 | Trimmed, sample 2 |
|---|---|---|---|
| Mono browser-wasm `System.Private.CoreLib` | 4.88 MB | **1.09 MB** (7358 methods) | 1.13 MB |
| Mono framework set (171 assemblies) | 17.1 MB, 7.1 MB brotli | 1.18 MB in 7 assemblies, 0.38 MB brotli | 1.38 MB in 8, 0.45 MB brotli |
| CoreCLR linux 11.0.1 `System.Private.CoreLib` | 17.9 MB | 1.82 MB | n/a |
| CoreCLR win 10.0.8 | 16.0 MB | 1.61 MB (1.82 MB in 11 assemblies, 0.58 MB brotli) | 1.71 MB |

Reachable entry points after trimming: Mono 224 (sample 1) and 231 (sample 2): 171 to 176 internal calls,
45 to 46 `libSystem.Native` P/Invokes. CoreCLR linux: 384.

The web build needs trimming but only of the framework; user assemblies stay whole. Two modes:

- Profile trim at build time against Ember's scripts and a fixed list of allowed APIs (collections, LINQ,
  text, numerics, `Math`, `Span`, `Task`), about 1 to 1.5 MB of IL (0.4 to 0.5 MB brotli). Needed because a
  phone or browser cannot fetch 17 MB of framework to run a bouncing ball.
- Untrimmed for desktop and for Roslyn-on-Lumen (P3), where the compiler references the whole BCL.

ILLink runs on the published IL, so a hot-reloaded script that touches an API outside the profile fails with
a missing-method error naming it; the profile list is the contract.

## 7. Implemented

Language-neutral, shared, with tests (`cargo test -p lumen-common --lib clr_`, `cargo test -p lumen-os --lib
sysnative`):

| Module | What | Built on |
|---|---|---|
| `lumen_common::clr_math` | The 24 `Math` and 24 `MathF` internal calls, plus `fmod` (the IL `rem` on floats), `rint`, `ModF`, `SinCos`, `FusedMultiplyAdd`; C99 special cases; deterministic across hosts. | `libm` (already a dependency) and std for exact ops |
| `lumen_common::clr_span` | `SpanHelpers` kernels: `index_of`, `last_index_of`, any-of 2, 3 and N, any-except, in-range, sequence `index_of`/`last_index_of`, `sequence_equal`, `sequence_compare` (.NET `CompareTo` semantics), `common_prefix_len`, `count`. Generic over `u8` to `i64`; bytes use `memchr`. | `lumen_common::search` (`memchr`) |
| `lumen_common::clr_hash` | `Marvin32` (`string.GetHashCode`), over bytes and over UTF-16 units; tests are CoreCLR 10's own hash codes for 18 strings under a known seed. | |
| `lumen_common::clr_text` | UTF-8 to UTF-16 and back with `OperationStatus` results (`Done`, `DestinationTooSmall`, `NeedMoreData`, `InvalidData`), maximal-subpart replacement, lone surrogates, `first_invalid_utf8`. | `lumen_common::utf::step_utf8` (the decoder Python and JS use) |
| `lumen_os::sysnative` | The `libSystem.Native` value contract: PAL error codes both ways (`ConvertErrorPlatformToPal` / `PalToPlatform`), `OpenFlags` to `fs::open` flags with the PAL's validation, the `FileStatus` record from `fs::Stat`, `PAL_DT_*` directory types, `SysConf`, and the three clocks (`GetSystemTimeAsTicks` as Unix-epoch ticks, `GetTimestamp` in nanoseconds, `GetLowResolutionTimestamp` in ms). | `lumen_os::{errno, fs, proc}`, `web_time` (wasm-safe) |

Not written because CoreLib needs no native for them: number formatting and parsing, `DateTime`/`TimeSpan`,
collections, `StringBuilder`, `Convert`/`BitConverter`/`BinaryPrimitives`, `Random` (all managed IL).

## 8. Next steps for the other P1 areas

- P1-1/2: string as UTF-16 buffer, arrays as raw buffers, fat byref pointers, ref fields, `ldsflda` of RVA data.
- P1-3: the runtime-created exceptions above; `Exception` field layout; `StackTrace.GetTrace`/`StackFrame.GetFrameInfo`.
- P1-4: `typeof(T)` folding and dead-branch removal at specialisation (required by CoreLib's generic fast paths).
- P1-5: single-thread `ThreadPool`/`TimerQueue` on the event loop through `HOST_ENTRIES`; `Monitor` as a table keyed by object.
- Wiring (foundation agent): resolve `ICALLS` keys to natives; fetch script pinning the Mono pack version;
  `AppContext.Setup` with the invariant switch before `Main`.
- Performance: `Vector128<float>`/`Vector4` register type; replacement table of section 3.
