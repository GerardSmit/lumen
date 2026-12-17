# Lumen on retro consoles and handhelds

Use the **standalone heap with ahead-of-time LLVM code** when the application can use native data structures and a restricted set of compiled functions. Use the hosted Luau implementation to test complete scripts, including weak tables, closures and coroutines. Both paths share the object header, reference counts, packed slots and cycle collector.

The [native probe](../examples/console-gc/README.md) runs without a bytecode interpreter. Its [C example](../examples/console-gc/scene.c) uses a typed [actor API](../examples/console-gc/console_gc.h) and an optional [fixed arena](../examples/console-gc/arena.c). The [Luau frame workload](../crates/lumen-luau/examples/console_scene.rs) runs on a desktop host and supports LLVM with interpreter fallback. The [SDK examples](../examples/console-gc/README.md#build-console-applications) package the same native workload for DS and DS Lite, GameCube, Wii, Wii U, GBA, 3DS, Vita, PSP, PlayStation, Nintendo 64 and Mega Drive / Genesis.

The [emulator suite](../examples/console-gc/TESTING.md) runs the same batches of native programs on each machine. It uses the same scene and GC calls for all frontends. A log record, memory read or compact on-screen grid reports per-case outcomes. The native benchmark and the machine-readable program are separate images.

## Choose a profile

| Cargo features on `lumen-vm` | Slab chunk | Automatic empty-chunk retention | Luau debt floor | Hosted drop nesting |
|---|---:|---|---:|---:|
| Default | 256 KiB | Up to 64 per class between aggressive trims | 4 MiB | 64 |
| `gc-embedded` | 32 KiB | 1 across the heap | 256 KiB | 16 |
| `gc-minimal` | 8 KiB | 0 | 32 KiB | 4 |

The [heap](../crates/lumen-vm/src/heap.rs) finds a chunk by masking a pointer, including when a native handle dies outside an interpreter call. All heaps in one executable therefore share the same geometry. Cargo unifies features, with the smaller profile winning. The standard hosted profile retains its delayed purge policy. The two small profiles can return empty chunks at a safe point without waiting for a clock. Explicit `trim(0)` returns every empty chunk.

Each chunk starts with 64 bytes of metadata. Slot capacity is `(CHUNK_BYTES - 64) / slot_size` rounded down. A live box or an outstanding weak handle can pin its chunk. A JS heap with all eight classes in use can require at least eight chunks. Luau uses one class. The hosted VM value occupies 16 bytes, while array slots in Luau tables use the shared [8-byte packed encoding](../crates/lumen-vm/src/value.rs).

### Native build

Put this dependency in an application with a platform allocator. Build the application separately from any hosted VM dependencies so Cargo does not enable `runtime`.

```toml
[dependencies]
lumen-vm = { path = "../lumen/crates/lumen-vm", default-features = false, features = ["gc-minimal"] }
```

Select `gc-embedded` for the standalone 32 KiB profile. Both presets enable `heap`, which supplies the collector and value packing through `core` and `alloc`. With defaults disabled and neither `heap` nor a GC preset selected, the VM needs no allocator. This configuration has no code generator, OS library, TLS, clock or atomic requirement. Counters and deferred drops belong to one thread. In 32-bit standalone builds the drop queue links dead boxes through their own scratch words, avoiding a growing vector during deep teardown. On 64-bit standalone hosts it uses a vector.

Keep a new `Heap<T>` at a stable address before its first allocation. The [native example](../examples/console-gc/src/lib.rs) uses a box. Implement `GcPayload` to trace and clear the references a payload holds. Opt in to `compact::Counted` only if all edges that maintain liveness own a strong count, and each internal count is reported exactly once as a strong or weak edge. Treat other counted handles as external roots. Use `Heap::owns` to reject foreign handles before storing a traced edge. Collect unreachable cycles before destroying a heap. A standalone chunk that still has native or weak handles detaches on teardown and returns to the allocator on the last slot release. Detached cycles can no longer be traced. JS and Python use the [general collector](../crates/lumen-vm/src/collect.rs) for side tables, conditional edges and finalizers.

### LLVM ownership contract

- A [box](../crates/lumen-vm/src/heap.rs) keeps its address. Its 8-byte header contains a 32-bit strong count at offset 0, the weak count and flag at 4, and the borrow state at 6. The payload provides a separate 32-bit scratch field. The aligned 16-byte VM value and its tag and payload offsets stay unchanged.
- Every live reference across an allocation, callback, suspension or GC poll needs an owner. For a raw ABI word, `Gc::into_raw` transfers one count and `Gc::from_raw` takes that count back exactly once. Borrowed pointers require a live owner throughout. A packed slot that owns a handle also counts as a root while outside the reported heap graph.
- A copy of an owning reference needs a retain. On replacement, retain the new owner before releasing the old one. A transfer moves the count. Keep these operations and polls ordered through optimization. A pointer in a machine register by itself has no special treatment.
- Packed values preserve the thread restrictions of their owning values. When implementing a custom `PackSpec`, `value_words` is unsafe because it may need to dereference a live word. Implement `take_value_words` to release auxiliary storage on consumption. Use `is_native_handle` to distinguish a direct pointer from an immediate held in an auxiliary box. `into_word` exposes each handle address and `read_word` or `from_handle_words` restores its pointer provenance. Only direct encodings (`DirectPack`, generated by `pack_spec!`) can borrow bits without making a slot.
- Poll only between mutations with object borrows released. A suspended VM stack keeps counted values alive. The CPU test also checks a root across multiple polls, packed ownership, both boolean offsets, signed zero, NaN and pointer round trips on big- and little-endian 32-bit CPUs.

Lumen's `--llvm-function` exports standalone native functions. The [shared scene](../examples/console-gc/scene.c) accepts an update function from any of the [language examples](../examples/console-gc/cases/suite.json). A C caller passes doubles and owns the managed graph. [Compile a game update](../examples/console-gc/GAME.md) shows how all eight example inputs can move one actor or exchange the velocities of two actors with a generated C header. Use `--llvm-params f64,f64` to specify that contract for unguarded numeric arguments in Python, JS or Luau. Existing parameter guards still apply and the option cannot change a hosted call. The [record example](../examples/console-gc/src/record.rs) instead lends the numeric data inside a rooted object. With `--llvm-record speed,x` the generated code reads and writes two doubles directly. Add `--llvm-record-count 2` for two leading pointers with that layout. Keep both actors rooted until the call returns. Generated code cannot reach the collector header or follow the managed link. Compiling general object manipulation without a VM will require lowering managed operations and safe points to target runtime calls. Cross-compiling a host-layout VM frame is unsafe.

### Development builds and hot reload

Release builds can link the compiled functions directly. A development host could keep an indirect dispatch entry for a reloadable function. Give the entry and each active or suspended call separate ownership of the captured environment. A staged replacement owns its constants and captures before publication. Swap at a safe point, then release the old entry. Keep the old code and its roots until its last call returns. The [native lifetime test](../examples/console-gc/src/api.rs) replaces a dispatch root mid-collection and checks that both versions can still see the same game state.

Before installation, compare the function signature, capture and object layouts, version and memory requirements. Reject incompatible changes unless an explicit migration is available. Keep the function identity stable and prevent callers from inlining stale code. A development-only interpreter could run portable updates without changing the shipped executable. The standalone sample supplies the ownership contract and tests. It has no update transport, patch loader or interpreter.

## Collection and memory limits

Reference counting handles ordinary deaths immediately. The [compact collector](../crates/lumen-vm/src/collect/compact.rs) handles cycles in two ways.

1. `Workspace::collect` examines the entire current graph. The workspace holds one handle per live box. Scratch words double as links in the mark queue.
2. `Workspace::step` estimates reachability in slices. One unit examines a slab position or up to 64 payload positions. Between polls the walk retains indices and scratch state. It holds no box pointers or reference-count increments. Alternating the traversal direction helps propagate liveness along reverse-ordered chains. Once all known marks have been traced, the collector can skip another speculative scan. An allocation can reuse a slot or the host can return an empty slab.

At completion, a single safe point scans the slab, takes one handle per remaining candidate and recounts the **current** edges within that set. An outside owner, including a new native store, keeps its target alive. The collector traces strong edges, clears weak entries and breaks dead cycles. Stale estimates can defer garbage until another cycle. Use a full pass at scene unload. The final verification, clearing, reference-count drops and trimming are synchronous. Step size gives a work allowance for the estimate, with no hard pause bound.

`Workspace::fixed(bytes)` reserves candidate storage in advance. A full workspace returns `WorkspaceError::Full` before any weak sweeping or clearing. A stepped pass can succeed with less space than a full pass. Budget `maximum_live_boxes * size_of::<Gc<T>>()` for a guaranteed full pass. Count handles on the actual ABI. A plain 32-bit handle occupies four bytes and Luau's aligned handle occupies eight.

`Heap::try_alloc` and `try_alloc_box` reuse available slots and reject additional slab growth beyond the supplied byte ceiling. They can reclaim empty chunks from a different class. They report allocation failure without increasing the live count. Release borrows, collect at a safe point, then retry. On standalone nightly builds enable `gc-fallible-init` and call `Heap::try_new` for recoverable setup. The console example also uses `Box::try_new` for its owner. Returning null for an infallible allocation, such as a stable `Heap::new`, can still abort. Account separately for the allocator, alignment gaps, payload buffers, stacks and code.

### Hosted language runtimes

The CLI and all six language crates forward `gc-embedded` and `gc-minimal` to `lumen-vm`. Cargo picks one geometry for the entire executable. These flags change slab size and retention. A hosted language still needs its runtime and standard library.

Luau, GDScript, Pascal and CIL implement [`ThreadHeap`](../crates/lumen-vm/src/collect/compact.rs). A game loop can own a workspace for the current thread's heap. Pass the language's payload type, for example [GDScript](../crates/lumen-gdscript/tests/gc.rs), [Pascal](../crates/lumen-pascal/tests/gc.rs) or [CIL](../crates/lumen-cil/tests/gc.rs).

```rust
use lumen_vm::collect::compact::{Workspace, WorkspaceError};

fn tick(gc: &mut Workspace<lumen_gdscript::obj::Obj>) -> Result<(), WorkspaceError> {
    if let Some(stats) = gc.step_current(128)? {
        println!("reclaimed {} objects", stats.garbage);
    }
    Ok(())
}
```

Set up the workspace once with `Workspace::fixed(bytes)` and call `collect_current()` at unload. Enter the intended heap before each call and release active object borrows. Counted handles in shared prototypes, shared method descriptors and suspended stacks are conservative roots while shared. Cycles through external roots may remain until those roots are released. Use the host collector for JavaScript and Python to preserve conditional reachability, weak callbacks, generations and finalization.

### General collector memory

On small profiles the [general collector](../crates/lumen-vm/src/collect.rs) caps the stack of objects waiting to be traced. `gc-minimal` holds 128 pointers (512 bytes on a 32-bit console) and `gc-embedded` holds 512 (2 KiB). Once full, the collector marks additional targets immediately and sets a bit in each target's existing scratch word. When the stack drains, it scans the heap or the collected generation for these targets. It repeats as needed before processing weak references. A wide weak table is scheduled for sweeping once, even if tracing took multiple slices.

The stack limit trades scanning time for memory. Separate storage for partially traced containers, guarded edges, weak holders, host queues and garbage can still grow with the graph. The standard profile, diagnostic parent tracking and the recheck after finalizers use an unrestricted stack. Use a fixed workspace and a compatible counted payload when the collector needs a predictable reservation.

The [host workload](../crates/lumen-vm/examples/gc_profile.rs) compares general collection, full collection with a reusable workspace and 128-unit steps. It builds a ring in either direction, keeps one root or one root per object, then adds unreachable self-cycles. `cold_peak_bytes` measures peak additional requested bytes on the first pass. The timing columns cover 150 passes after six warmups. Each pass checks the exact surviving and reclaimed counts.

```sh
cargo run --locked --profile fast -p lumen-vm --no-default-features --features gc-minimal --example gc_profile
```

With 6,144 separately rooted objects and 512 dead cycles on x86-64 Windows, the general collector's temporary peak fell from 65,536 to 4,096 bytes on both small profiles. In twelve paired runs the median pass time rose from 81 to 102 µs for minimal and from 75 to 98 µs for embedded. The reverse ring with one root stayed at 4,096 bytes and took about 70–76 µs. These measurements exclude the live heap and allocator overhead. They illustrate the cost of the overflow path on the host.

### Hosted Luau

`lumen-luau` forwards both profile features. Before loading a scene, set a dynamic budget with `Runtime::set_heap_limit` and reserve the candidate vector with `set_gc_workspace_limit`. Zero removes each limit. Use `step_gc(work)` between frames and `collect_gc()` to finish an exact collection. After unloading a scene, `release_gc_memory()` returns cached workspace storage and unused slabs while preserving fixed reservations. The script controls `step`, `setgoal`, `setstepmul` and `setstepsize` change the [scheduler](../crates/lumen-luau/src/runtime/gc.rs). Stopping automatic collection leaves manual steps and memory-pressure recovery available.

The budget measures growth from the time it is set. Install `lumen_common::fastalloc::ClassAlloc` for per-thread dynamic allocation accounting. Slabs mapped directly on Windows are added separately. Without the allocator the runtime sees slab growth and checks individual table construction requests. `heap_bytes()` and `gcinfo()` are scheduling estimates. Script table constructors use fallible packed storage and slab allocation and retry once after collection. Other allocations can cross the budget between polls, so applications needing a hard total cap must also enforce it in the platform allocator.

## Reproduce the checks

```sh
cargo test --locked -p lumen-vm --no-default-features --features gc-minimal
cargo test --locked --profile fast -p lumen-vm -p lumen-luau --features gc-minimal
cargo test --locked -p lumen-gdscript -p lumen-pascal -p lumen-cil --features gc-minimal --test gc
cargo run --locked --profile fast -p lumen-luau --example console_scene --features gc-minimal
cargo run --locked --profile fast -p lumen-luau --example console_scene --features gc-minimal -- --llvm
```

Repeat with `gc-embedded` and with the feature flag omitted. The host workload warms up a precompiled image, then measures 1,800 frames of 96 actors and eight short-lived cycles per frame. It checks every result, exactly 14,400 collected cycles and a stable live count. The 512 KiB trial budget starts after initialization and includes a 16 KiB workspace. The sample reports slab bytes, sampled allocation growth, the number of LLVM installs and separate timing distributions for probe steps, finishing steps and full frames. It disables automatic scheduling for the measurement. Host times cannot predict console frame times.

The [CPU tests](../examples/console-gc/README.md) exercise ten configurations and an additional experimental [Motorola 68000 build](../examples/console-gc/m68000.py). Each Rust workload makes 1,026 calls to the [LLVM function](llvm.md#standalone-functions-and-cross-compilation), updates 256 entities, frees a 256-object chain and lets a native handle outlive its heap. The C game loop transfers the only outside root between two actors over 64 frames. The version with the target allocator loads and unloads that scene twice.

| CPU configurations | Rust peak requests | C peak requests | C arena and bookkeeping in zero-initialized storage |
|---|---:|---:|---:|
| DS and DS Lite, GBA, PS1, N64 | 9,520 B | 9,552 B | 12,300 B |
| GameCube, Wii, Wii U, 3DS, Vita, PSP | 34,096 B | 34,128 B | 36,876 B |
| Motorola 68000 | 9,514 B | 9,542 B | 12,300 B |

These are separate runs with one slab, a 1,024-byte workspace and up to 4 KiB total non-slab storage. With instrumented allocation, no new temporary allocations are allowed after the first slab. The Rust workload handles refusal at seven allocation sites, including setup and reacquiring a slab after teardown. The C loop handles six. Both free every successful allocation. The fixed-arena build uses guest machine code for the allocator. The figures exclude code, stack, linker gaps outside the arena, the SDK and game assets. The 68000 build uses a separate LLVM 24 snapshot for code generation and has run in both Unicorn and Musashi.

### SDK benchmarks

The [SDK entry points](../examples/console-gc/sdk.py) run both probes and then a [timed loop](../examples/console-gc/benchmark.c) on the device. Each frame transfers one external root around a 96-actor ring and creates eight short-lived cycles. Across 180 frames this yields 17,280 compiled updates and 1,440 temporary cycles. The measured peak before polling was 136 boxes with 45 completed collections. A smaller GBA workload uses 32 actors and four cycles per frame. It peaked at 48 boxes with 60 collections. A four-actor Mega Drive workload with one cycle per frame peaked at six boxes with 90 collections.

The DS, GameCube, Wii, Wii U, 3DS, GBA, PSP, Vita, PlayStation, N64 and Mega Drive applications passed in console emulators. All eleven [SDK-linked ELF checks](../examples/console-gc/check_sdk.py) also passed on CPU models with a synthetic clock. Vita, PSP and Wii U reserve an additional 32 KiB for aligning the slab after relocation. The C arena remains one slab plus 4 KiB of usable storage. Emulator results verify execution and lifetimes. Measure pauses on hardware before allocating a frame budget.

Several issues surfaced during full N64 boots in ares. [libdragon enables floating-point exceptions](https://github.com/DragonMinded/libdragon/blob/trunk/src/n64sys.c). Packing a signaling NaN through a floating-point comparison trapped. The standalone packer now classifies the raw bits. The [SDK interrupt handler](https://github.com/DragonMinded/libdragon/blob/trunk/src/inthandler.S) also requires the global pointer to remain live during every instruction. The example reserves it throughout the LLVM module and checks the result before linking. The console operator tests exposed an additional [VR4300 restriction](https://n64dev.org/p/U10504EJ7V0UMJ1.pdf#page=243). Adding zero to the smallest binary64 subnormal traps even with the ordinary exception enables cleared. The N32 module now uses software floating point. In a paired ares run before adding the variable actor layout, the shared 96-actor scene's longest update went from 474 to 1,752 µs. Its longest finishing poll went from 314 to 315 µs. The C scene's text section grew from 17,000 to 19,168 bytes with unchanged arena usage. The variable-layout build recorded a 1,343 µs update and a 317 µs finishing poll in a later run. Timing varies between boots. Use hardware for frame budgets.

## Platform budgets to validate on hardware

| Target | Starting point | Hardware check |
|---|---|---|
| [DS, DS Lite and DSi in DS mode](https://blocksds.skylyrac.net/docs/internal/memory_map/) | 8 KiB chunks, one heap on ARM9. Test a 512 KiB dynamic allowance within 4 MiB main RAM. | Measure the link map, SDK reservations, buffers and load-time copies. Memory mirrors add no capacity. |
| [Game Boy Advance](https://gbadev.net/tonc/timers.html) | Use the minimal profile. Start with the small benchmark and compare the shared workload with B. | Check IWRAM usage against the link map and stack. The benchmark uses timer 0 and cascaded timer 1. |
| [PlayStation 1](https://doc.rust-lang.org/rustc/platform-support/mipsel-sony-psx.html) and [Nintendo 64](https://github.com/sarchar/libdragon-rs/blob/main/mips-nintendo64-none.json) | 8 KiB chunks. Use little-endian MIPS I with software floating point for PS1, big-endian MIPS III with N32 and software floating point for N64. | Check load delays on PS1. The standard [libdragon SDK](https://github.com/DragonMinded/libdragon/blob/trunk/n64.mk) uses O64. Keep the [bridge](../examples/console-gc/n64_bridge.S) between SDK and LLVM code. |
| [GameCube and Wii](https://www.wiibrew.org/wiki/Memory_map) | 32 KiB chunks. GameCube has 24 MiB directly accessible main RAM. Try a 4 MiB dynamic budget only if the game leaves room. | Read the [libogc arena bounds](https://github.com/devkitPro/libogc/blob/master/gc/ogc/system.h). Keep dereferenced objects out of GameCube ARAM. Budget Wii MEM1 and MEM2 separately. See [Gekko and Broadway Rust targets](https://github.com/commie-caden/devkit-dol/tree/main/targets). |
| [Wii U](https://github.com/devkitPro/wut) | Use the same embedded PowerPC archive with wut startup. | Align at runtime after relocation. [Cemu compatibility](../examples/console-gc/TESTING.md#test262) requires care with subnormals. |
| [3DS and New 3DS](https://www.3dbrew.org/wiki/Memory_map), [Vita](https://doc.rust-lang.org/rustc/platform-support/armv7-sony-vita-newlibeabihf.html), PSP | Start with the embedded profile. | Check application memory after startup, ABI and SDK imports. PSP uses a [bridge](../examples/console-gc/psp_bridge.S) between its EABI caller and a self-contained O32 module. Keep floating-point values inside the module. |
| [Mega Drive / Genesis](https://github.com/Stephane-D/SGDK) | Start with the four-actor scene and the minimal heap. | Check RAM placement, stack and time per update. The 96-actor test greatly exceeds a 60 Hz frame on the emulated 68000. Other 8/16-bit machines require separate backend and address-space checks. |

Use an SDK build, an emulator such as Dolphin for behavior and real hardware for timing. Measure peak usage during loading, repeated transitions and teardown. At 60 Hz a frame has 16.67 ms for the whole game. Compare the longest GC and drop pauses with the portion the game can spare. Keep textures, audio, graphics and DMA buffers under explicit host ownership.

## Design references

- [Luau allocator](https://github.com/luau-lang/luau/blob/master/VM/src/lmem.cpp) and [GC controls](https://github.com/luau-lang/luau/blob/master/VM/src/lapi.cpp) for heap geometry and script scheduling controls.
- [MicroPython](https://github.com/micropython/micropython/blob/master/py/gc.c) for fixed mark storage and overflow handling. [Lua 5.1](https://www.lua.org/source/5.1/lgc.c.html) covers incremental marking and write barriers.
- [Wren](https://github.com/wren-lang/wren/blob/main/src/vm/wren_vm.c) and [Crafting Interpreters](https://craftinginterpreters.com/garbage-collection.html) for explicit-root tracing and temporary roots. [Microvium](https://github.com/coder-mike/microvium/blob/main/doc/microvium-vs-mjs.md) discusses compact numeric representations.
- [TLSF](https://github.com/mattconte/tlsf) is a candidate for variable-size storage if fragmentation becomes a bottleneck. [TGC](https://github.com/orangeduck/tgc), [TinyGC](https://github.com/ivmai/tinygc) and [GGGGC](https://github.com/GregorR/ggggc) use different ownership or root conventions. Lumen retains counted handles to protect native temporaries and weak-table behavior.
