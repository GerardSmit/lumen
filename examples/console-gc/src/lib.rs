//! An allocation and tracing smoke test for native console builds. Link the
//! static library into the host and supply the three hooks in console_gc.h.
#![cfg_attr(not(test), no_std)]

extern crate alloc;

mod api;
#[cfg(feature = "packet")]
mod packet;
#[cfg(feature = "native-vecmath")]
mod folds;
#[cfg(feature = "native-vecmath")]
mod vecmath;
#[cfg(all(feature = "wasm-host", target_family = "wasm"))]
mod wasm;

/// Offer the native modules of this build to the programs that run after this.
#[cfg(feature = "native-vecmath")]
#[no_mangle]
pub extern "C" fn lumen_console_register_modules() {
    lumen_vm::managed::dynamic::bind::register::<vecmath::vecmath::Module>();
    lumen_vm::managed::dynamic::bind::register::<folds::folds::Module>();
}

/// The signatures of the native modules, which the compiler reads with `--llvm-native NAME=FILE`.
/// Those of `vecmath` are written to the file `LUMEN_NATIVE_SIGNATURES` names, when set, and those of `folds` to the one
/// that `LUMEN_NATIVE_FOLDS` names.
#[cfg(all(test, feature = "native-vecmath"))]
#[test]
fn native_module_signatures() {
    use lumen_bind::signature;
    use lumen_vm::managed::dynamic::bind::Compiled;
    let vecmath = signature::of::<Compiled, vecmath::vecmath::Module>();
    let folds = signature::of::<Compiled, folds::folds::Module>();
    let bodies = |name: &str, text: &str| {
        let read = signature::Module::parse_named(name, text, "pascal").unwrap();
        (read.functions.len(), read.functions.iter().filter(|f| f.body.is_some()).count())
    };
    assert_eq!((bodies("vecmath", &vecmath), bodies("folds", &folds)), ((8, 0), (4, 4)));
    for (file, text) in [("LUMEN_NATIVE_SIGNATURES", vecmath), ("LUMEN_NATIVE_FOLDS", folds)] {
        if let Ok(path) = std::env::var(file) { std::fs::write(path, text).unwrap(); }
    }
}

use lumen_vm::heap::inline::{slots, try_box};
use core::mem::{offset_of, size_of};
use lumen_vm::collect::compact::{Counted, Workspace};
use lumen_vm::heap::{Gc, GcBox, GcPayload, GcScratch, Heap, Visitor, CHUNK_BYTES};
use lumen_vm::value::{Packed, VmValue, CANON_NAN};

#[cfg(not(test))]
mod platform {
    use core::alloc::{GlobalAlloc, Layout};

    extern "C" {
        fn console_alloc(size: usize, alignment: usize) -> *mut u8;
        fn console_free(ptr: *mut u8, size: usize, alignment: usize);
        fn console_panic() -> !;
    }

    // All allocation in this test archive runs on the sole test thread.
    // Count requested bytes, including the slab once, and the most the console
    // had to give for them. Separate symbols avoid a PC-relative global+offset
    // store unsupported on 68000.
    #[cfg(feature = "allocation-metrics")]
    #[no_mangle]
    static mut lumen_test_live_bytes: u32 = 0;
    #[cfg(feature = "allocation-metrics")]
    #[no_mangle]
    static mut lumen_test_peak_bytes: u32 = 0;

    #[cfg(feature = "reload")]
    pub(super) fn live_bytes() -> usize {
        // SAFETY: this reads the same counter on the sole allocator thread.
        unsafe { lumen_test_live_bytes as usize }
    }

    #[cfg(feature = "device-metrics")]
    #[no_mangle]
    pub extern "C" fn lumen_test_peak() -> u32 {
        // SAFETY: the owner calls this after running and closing the probes.
        let (live, peak) = unsafe { (lumen_test_live_bytes, lumen_test_peak_bytes) };
        if live == 0 { peak } else { 0 }
    }

    #[cfg(feature = "class-cache")]
    mod cache {
        use lumen_common::classlists::{caps_within, ClassLists, CLASSES};

        /// A hosted test of the minimal heap must use the same small cache as its target.
        /// Desktops and browsers normally keep more blocks for large batches.
        const KEPT: usize = if cfg!(feature = "minimal") {
            32 * 1024
        } else if cfg!(any(windows, target_os = "linux", target_os = "macos", target_family = "wasm")) {
            16 * 1024 * 1024
        } else {
            128 * 1024
        };
        static CAPS: [usize; CLASSES] = caps_within(KEPT);

        pub(super) struct Lists(pub(super) ClassLists);
        // SAFETY: the runtime allocates on one thread only (see console_gc.h).
        unsafe impl Sync for Lists {}
        pub(super) static LISTS: Lists = Lists(ClassLists::new(&CAPS, KEPT));
    }

    /// What the console gave for the requested bytes, where that is more.
    #[cfg(all(feature = "allocation-metrics", feature = "class-cache"))]
    static mut GRANTED: u32 = 0;

    #[cfg(all(feature = "allocation-metrics", feature = "class-cache"))]
    fn granted(layout: Layout) -> u32 {
        use lumen_common::classlists::{class_bytes, class_of};
        class_of(layout.size(), layout.align()).map_or(layout.size(), class_bytes) as u32
    }

    #[cfg(feature = "allocation-metrics")]
    unsafe fn count_taken(layout: Layout) {
        lumen_test_live_bytes += layout.size() as u32;
        #[cfg(not(feature = "class-cache"))]
        let given = lumen_test_live_bytes;
        #[cfg(feature = "class-cache")]
        let given = {
            GRANTED += granted(layout);
            // Returning a block to a class list ends its live request, but the
            // host cannot use that space until the list gives it back.
            GRANTED + cache::LISTS.0.bytes() as u32
        };
        lumen_test_peak_bytes = lumen_test_peak_bytes.max(given);
    }

    #[cfg(feature = "allocation-metrics")]
    unsafe fn count_returned(layout: Layout) {
        lumen_test_live_bytes -= layout.size() as u32;
        #[cfg(feature = "class-cache")]
        { GRANTED -= granted(layout); }
    }

    unsafe fn host_alloc(layout: Layout) -> *mut u8 {
        #[cfg(feature = "class-cache")]
        if let Some(class) = lumen_common::classlists::class_of(layout.size(), layout.align()) {
            let kept = cache::LISTS.0.take(class);
            if !kept.is_null() { return kept; }
            let size = lumen_common::classlists::class_bytes(class);
            return from_console(|| console_alloc(size, lumen_common::classlists::STEP));
        }
        from_console(|| console_alloc(layout.size(), layout.align()))
    }

    /// What `ask` gets from the console, which is not out of memory before it got the kept blocks back.
    unsafe fn from_console(ask: impl Fn() -> *mut u8) -> *mut u8 {
        let ptr = ask();
        #[cfg(feature = "class-cache")]
        if ptr.is_null() && !cache::LISTS.0.is_empty() {
            lumen_console_give_back();
            return ask();
        }
        ptr
    }

    unsafe fn host_free(p: *mut u8, layout: Layout) {
        #[cfg(feature = "class-cache")]
        if let Some(class) = lumen_common::classlists::class_of(layout.size(), layout.align()) {
            if cache::LISTS.0.keep(class, p) { return; }
            let size = lumen_common::classlists::class_bytes(class);
            return console_free(p, size, lumen_common::classlists::STEP);
        }
        console_free(p, layout.size(), layout.align())
    }

    /// Give the free blocks that are kept for reuse back to the host.
    #[no_mangle]
    pub extern "C" fn lumen_console_give_back() {
        #[cfg(feature = "class-cache")]
        // SAFETY: a kept block came from the host with this layout, and nothing uses it.
        cache::LISTS.0.drain(|p, layout| unsafe { console_free(p, layout.size(), layout.align()) });
    }

    #[cfg(feature = "class-cache")]
    type ResizeBlock = unsafe extern "C" fn(*mut u8, usize) -> *mut u8;
    #[cfg(feature = "class-cache")]
    static mut RESIZE: Option<ResizeBlock> = None;

    /// # Safety
    /// Install before allocation on the sole host thread. The function must
    /// resize ordinary console allocations as specified in console_gc.h.
    #[cfg(feature = "class-cache")]
    #[no_mangle]
    pub unsafe extern "C" fn lumen_console_set_realloc(resize: Option<ResizeBlock>) {
        // SAFETY: the single-threaded host sets this before using the archive.
        unsafe { RESIZE = resize; }
    }

    struct Host;
    // SAFETY: the host implements the allocator contract in console_gc.h.
    unsafe impl GlobalAlloc for Host {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let ptr = host_alloc(layout);
            #[cfg(feature = "allocation-metrics")]
            if !ptr.is_null() { count_taken(layout); }
            ptr
        }

        unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
            #[cfg(feature = "allocation-metrics")]
            count_returned(layout);
            host_free(p, layout)
        }

        #[cfg(feature = "class-cache")]
        unsafe fn realloc(&self, p: *mut u8, old: Layout, size: usize) -> *mut u8 {
            use lumen_common::classlists::{class_of, move_block, resize, Resize};
            let align = old.align();
            let how = resize(class_of(old.size(), align), class_of(size, align));
            // SAFETY: the host is single-threaded and installs a compatible hook before use.
            let hook = unsafe { RESIZE };
            let next = match (how, hook) {
                (Resize::Keep, _) => p,
                // SAFETY: unrounded blocks of at most pointer alignment come from the host directly.
                (Resize::Backing, Some(grow)) if align <= core::mem::size_of::<usize>() => unsafe { from_console(|| grow(p, size)) },
                // SAFETY: realloc guarantees a valid new layout. Both requests go through Host
                // so that the peak includes both blocks while the copy is in progress.
                _ => return unsafe {
                    let new = Layout::from_size_align_unchecked(size, align);
                    move_block(p, old, new, |l| self.alloc(l), |p, l| self.dealloc(p, l))
                },
            };
            #[cfg(feature = "allocation-metrics")]
            if !next.is_null() {
                // SAFETY: only the allocator thread accesses these counters, and the new layout is valid.
                unsafe {
                    count_returned(old);
                    count_taken(Layout::from_size_align_unchecked(size, align));
                }
            }
            next
        }
    }

    #[global_allocator]
    static ALLOCATOR: Host = Host;

    #[panic_handler]
    fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
        #[cfg(feature = "trace")]
        {
            extern "C" {
                fn console_trace(file: *const u8, length: u32, line: u32);
            }
            if let Some(at) = _info.location() {
                unsafe { console_trace(at.file().as_ptr(), at.file().len() as u32, at.line()) };
            }
        }
        unsafe { console_panic() }
    }
}

#[derive(Default)]
struct Entity {
    scratch: GcScratch,
    next: Option<Gc<Entity>>,
    position: u32,
}

// SAFETY: every class contains a complete Entity with a scratch word at
// the declared offset. Classes 1..=7 also have aligned space for 1, 2,
// 4, ... 64 doubles. Bare actors pay no storage for the optional fields.
unsafe impl GcPayload for Entity {
    type HandleAlign = ();
    const SCRATCH_OFFSET: usize = offset_of!(Self, scratch);
    const SLOT_SIZES: &'static [usize] = &slots::<Self>();

    fn trace<V: Visitor<Self>>(&self, from: usize, _: usize, visit: &mut V) -> Option<usize> {
        if from == 0 {
            if let Some(next) = &self.next {
                visit.strong(next);
            }
        }
        None
    }

    fn clear(&mut self) {
        self.next = None;
    }
}

// SAFETY: next owns the only internal reference, reported exactly once above.
unsafe impl Counted for Entity {}

// Align the value payloads explicitly even on ABIs with 4-byte aligned
// doubles. Keep ordinary links and the GC workspace pointer-sized.
#[derive(Clone)]
#[repr(C, align(8))]
struct Root(Gc<Entity>);

#[repr(C, align(8))]
struct Number(f64);

// Exercise the shared 16-byte value and 8-byte packed root contract on the
// target itself, including 32-bit handles in big-endian payload words.
#[cfg_attr(target_pointer_width = "64", repr(u8))]
#[cfg_attr(target_pointer_width = "32", repr(C, u8))]
enum Value {
    Nil,
    Bool(bool),
    Num(f64),
    Obj(Root),
}

// SAFETY: the probes check the layout. Obj holds one counted pointer.
unsafe impl VmValue for Value {
    const BOOL_TAG: u8 = 1;
}
lumen_vm::assert_value_layout!(Value, num: Value::Num(-1.5), bool: Value::Bool(true));

const NIL: u64 = 0x7ff9_0000_0000_0000;
const BOOL: u64 = 0x7ffa_0000_0000_0000;
const OBJ: u64 = 0x7ffb_0000_0000_0000;
lumen_vm::pack_spec! {
    enum Encoding for Value {
        hole: NIL,
        immediates: { Nil = 0 => NIL },
        bool: Bool = 1 => BOOL,
        number: Num = 2,
        handles: { Obj(Root) = 3 => OBJ },
    }
}
type Slot = Packed<Encoding>;

// Luau also uses a repr(u8) boolean at byte 1 on 32-bit machines.
#[repr(u8)]
enum Inline {
    Nil,
    Bool(bool),
    Num(Number),
}

// SAFETY: the layout is checked below, and there are no handle variants.
unsafe impl VmValue for Inline {
    const BOOL_TAG: u8 = 1;
    const BOOL_OFFSET: usize = 1;
}
lumen_vm::assert_value_layout!(Inline, num: Inline::Num(Number(-1.5)), bool: Inline::Bool(true));

fn check_values() -> bool {
    use core::hint::black_box;
    // Exercise both NaN conventions, including a signaling bit pattern.
    // Inspect bits only so the probe can run with FP exceptions enabled.
    for (bits, expected) in [
        ((-1.5_f64).to_bits(), (-1.5_f64).to_bits()),
        ((-0.0_f64).to_bits(), (-0.0_f64).to_bits()),
        (f64::INFINITY.to_bits(), f64::INFINITY.to_bits()),
        (0x7ff8_0000_0000_0001, CANON_NAN),
        (0xfff0_0000_0000_0001, CANON_NAN),
    ] {
        let n = f64::from_bits(black_box(bits));
        let slot = black_box(Slot::pack(Value::Num(n)));
        if !matches!(slot.into_value(), Value::Num(x) if x.to_bits() == expected) {
            return false;
        }
    }
    let b = black_box(Slot::pack(Value::Bool(true)));
    // SAFETY: the tag and bit spell the Bool(true) variant.
    let b1: Inline = unsafe { lumen_vm::value::from_words(black_box(1 | 1 << 8), 0) };
    let mut n = black_box(Inline::Num(Number(-1.5)));
    // SAFETY: n is owned, initialized and can become the tag-zero Nil.
    let moved = unsafe { lumen_vm::value::take_words(&mut n) };
    size_of::<Slot>() == 8
        && Slot::pack(Value::Nil).is_hole()
        && matches!(b.unpack(), Value::Bool(true))
        && matches!(b1, Inline::Bool(true))
        && matches!(moved, Inline::Num(Number(-1.5)))
        && core::mem::discriminant(&n) == core::mem::discriminant(&Inline::Nil)
}

// With this feature the linker must resolve the standalone Luau export.
// The collector-only test can also run without an LLVM installation.
#[cfg(all(feature = "kernel", not(test)))]
extern "C" {
    fn lumen_move(position: f64, speed: f64) -> f64;
}

fn update(position: f64, speed: f64) -> f64 {
    #[cfg(all(feature = "kernel", not(test)))]
    // SAFETY: move.luau is compiled for the host ABI with two F64 arguments
    // and one F64 result. It never receives an uncounted heap pointer.
    unsafe {
        lumen_move(position, speed)
    }
    #[cfg(any(not(feature = "kernel"), test))]
    {
        let next = position + speed;
        if next >= 256.0 {
            next - 256.0
        } else {
            next
        }
    }
}

fn give_back() {
    #[cfg(not(test))]
    platform::lumen_console_give_back();
}

/// Run a native workload with no bytecode or JIT. Return zero on success,
/// or the failing stage. The native caller must supply the host hooks.
#[no_mangle]
pub extern "C" fn lumen_gc_probe() -> u32 {
    let status = run().err().unwrap_or(0);
    give_back();
    status
}

fn run() -> Result<(), u32> {
    const N: usize = 256;
    if !check_values() {
        return Err(8);
    }
    // SAFETY: Box keeps the heap at one address until every handle is gone.
    let heap = try_box(unsafe { Heap::<Entity>::for_embedding() }.map_err(|_| 1u32)?).ok_or(1u32)?;
    let mut gc = Workspace::fixed(N * size_of::<Gc<Entity>>()).map_err(|_| 1u32)?;
    let spawn = || {
        heap.try_alloc_box(Entity::default(), CHUNK_BYTES)
            .map_err(|_| 2u32)
    };
    let first = spawn()?;
    first.borrow_mut().position = update(20.25, 21.75) as u32;
    let mut head = first.clone();
    for i in 1..N {
        let entity = spawn()?;
        entity.borrow_mut().position = i as u32;
        entity.borrow_mut().next = Some(head);
        head = entity;
    }
    first.borrow_mut().next = Some(head);
    // Let the compiled function update every entity across four frames.
    // Check wraparound with independent integer arithmetic. Borrow guards
    // are gone before polling, and both traversal roots are counted.
    let mut actor = first.clone();
    for _ in 0..4 {
        for i in 1..=N {
            let next = {
                let mut entity = actor.borrow_mut();
                let position = update(entity.position as f64, 1.0);
                if position != ((entity.position + 1) & 255) as f64 {
                    return Err(4);
                }
                entity.position = position as u32;
                entity.next.clone().ok_or(4u32)?
            };
            actor = next;
            if i % 16 == 0 {
                if let Some(stats) = gc.step(&heap, 8).map_err(|_| 3u32)? {
                    if stats.garbage != 0 {
                        return Err(4);
                    }
                }
            }
        }
        if !Gc::ptr_eq(&actor, &first) {
            return Err(4);
        }
    }
    drop(actor);
    // Model a native frame spilling its owned reference into a raw ABI word.
    let native = Gc::into_raw(first);
    while gc.step(&heap, 16).map_err(|_| 3u32)?.is_none() {}
    // SAFETY: the native word owns exactly one strong count across the polls.
    let root = unsafe { Gc::from_raw(native) };
    let slot = core::hint::black_box(Slot::pack(Value::Obj(Root(root))));
    if gc.collect(&heap).map_err(|_| 5u32)?.marked != N {
        return Err(4);
    }
    let Value::Obj(Root(copy)) = slot.unpack() else {
        return Err(8);
    };
    if Gc::as_ptr(&copy) != native || Gc::strong_count(&copy) != 3 {
        return Err(8);
    }
    drop(copy);
    let Value::Obj(Root(root)) = slot.into_value() else {
        return Err(8);
    };
    let position = root.borrow().position;
    if heap.live_objects() != N as i64 || position != 46 || update(position as f64, 0.5) != 46.5 {
        return Err(4);
    }
    drop(root);
    let stats = gc.collect(&heap).map_err(|_| 5u32)?;
    if stats.garbage != N || heap.live_objects() != 0 {
        return Err(6);
    }

    // Exercise the non-recursive teardown path as well as cyclic garbage.
    let mut chain = None;
    for _ in 0..N {
        let entity = spawn()?;
        entity.borrow_mut().next = chain.take();
        chain = Some(entity);
    }
    drop(chain);
    heap.trim(0);
    if heap.live_objects() != 0 || heap.chunk_count() != 0 || GcBox::<Entity>::VALUE_OFFSET != 8 {
        return Err(7);
    }

    // A native reference can survive a scene unload. The last weak handle
    // must release the detached slab without a new allocation.
    let survivor = spawn()?;
    let weak = Gc::downgrade(&survivor);
    let stats = heap.stats();
    drop(heap);
    if weak.upgrade().is_none() {
        return Err(7);
    }
    drop(survivor);
    if weak.upgrade().is_some() || stats.slab_bytes() != CHUNK_BYTES as u64 {
        return Err(7);
    }
    drop(weak);
    if stats.live_objects() != 0 || stats.slab_bytes() != 0 {
        return Err(7);
    }
    Ok(())
}

#[test]
fn native_probe() {
    assert_eq!(lumen_gc_probe(), 0);
}
