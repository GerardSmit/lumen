//! Executable memory with a W^X policy: code is written into read-write pages, which are then
//! made read-execute (macOS uses `MAP_JIT` with the per-thread write-protect toggle).

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

mod region;
use region::Region;

/// A bare-metal embedder's executable-page services. Allocation must return RW/NX
/// storage; sealing must finish cache maintenance and change it to RO/X.
#[derive(Clone, Copy)]
pub struct NativeBackend {
    pub alloc: unsafe extern "C" fn(usize) -> *mut u8,
    pub seal: unsafe extern "C" fn(*mut u8, usize) -> bool,
    pub free: unsafe extern "C" fn(*mut u8, usize),
}

static NATIVE_BACKEND: std::sync::OnceLock<NativeBackend> = std::sync::OnceLock::new();

/// Install before creating an engine. Callback correctness, exclusive mapping
/// ownership, and lifetime are the embedder's responsibility.
pub unsafe fn install_native_backend(backend: NativeBackend) -> bool {
    NATIVE_BACKEND.set(backend).is_ok()
}

pub fn native_backend_available() -> bool {
    NATIVE_BACKEND.get().is_some()
}

/// The error of an executable-memory allocation that found no room.
pub const EXEC_EXHAUSTED: &str = "jit: cannot allocate executable memory";

static EXEC_FREED: AtomicU64 = AtomicU64::new(0);
static EXEC_TRIM: AtomicU64 = AtomicU64::new(0);

/// Bumped whenever any [`ExecMemory`] is freed: a failed compile is worth retrying once it moves.
pub fn exec_freed_generation() -> u64 {
    EXEC_FREED.load(Ordering::Relaxed)
}

/// Bumped by [`request_exec_trim`] and by every failed executable allocation. Each engine
/// compares it at a safe point and releases its own cold code when it moved.
pub fn exec_trim_generation() -> u64 {
    EXEC_TRIM.load(Ordering::Relaxed)
}

/// Ask every engine, on whatever thread, to release cold JIT code at its next safe point (code
/// can only be freed by the thread that owns it). Cheap and callable from any thread.
pub fn request_exec_trim() {
    EXEC_TRIM.fetch_add(1, Ordering::Relaxed);
}

/// Size of this thread's most recent allocation that found no room.
pub fn last_failed_len() -> usize {
    LAST_FAILED.with(Cell::get)
}

/// A byte budget on the executable memory this thread allocates from now on (`None` lifts
/// it): allocations past it fail like an exhausted arena. Memory allocated under a budget
/// keeps counting against it until freed, wherever it is freed.
pub fn set_thread_exec_limit(bytes: Option<usize>) {
    THREAD_BUDGET.with(|b| {
        *b.borrow_mut() = bytes.map(|limit| {
            Arc::new(Budget {
                limit,
                used: AtomicUsize::new(0),
            })
        });
    });
}

struct Budget {
    limit: usize,
    used: AtomicUsize,
}

std::thread_local! {
    static THREAD_BUDGET: RefCell<Option<Arc<Budget>>> = const { RefCell::new(None) };
    static LAST_FAILED: Cell<usize> = const { Cell::new(0) };
}

/// A failed allocation asks the other engines to trim, unless only a thread budget (a stand-in
/// for an arena no one else shares) ran out.
fn exhausted(len: usize, shared: bool) -> String {
    LAST_FAILED.with(|l| l.set(len));
    if shared {
        request_exec_trim();
    }
    EXEC_EXHAUSTED.into()
}

/// Where code goes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Place {
    /// On pages of its own: any thread may run it.
    Own,
    /// Among the other code of the thread that adds it, which is the only one to run it.
    Thread,
}

/// The addresses all code [placed](Place::Thread) among that of this thread is at, if there are such.
pub fn thread_addresses() -> Option<std::ops::Range<u64>> {
    Region::here().map(|r| r.addresses())
}

/// A block of executable code, freed on drop.
pub struct ExecMemory {
    /// What runs often and what rarely does, or all of it and nothing.
    parts: [(*mut u8, usize); 2],
    region: Option<std::rc::Rc<Region>>,
    budget: Option<Arc<Budget>>,
}

impl ExecMemory {
    /// Copy `code` into fresh executable memory.
    pub fn new(code: &[u8]) -> Result<ExecMemory, String> {
        ExecMemory::with_len(code.len(), |buf, _| buf[..code.len()].copy_from_slice(code))
    }

    /// Allocate `len` bytes, let `fill` write them (it also gets the final base address, for
    /// absolute relocations), then make them executable.
    pub fn with_len(len: usize, fill: impl FnOnce(&mut [u8], u64)) -> Result<ExecMemory, String> {
        ExecMemory::reserve(len.max(1), |len| {
            let ptr = unsafe { sys::alloc(len) };
            if ptr.is_null() {
                return Err(exhausted(len, true));
            }
            fill(
                unsafe { std::slice::from_raw_parts_mut(ptr, len) },
                ptr as u64,
            );
            if !unsafe { sys::make_exec(ptr, len) } {
                unsafe { sys::free_exec(ptr, len) };
                return Err(NOT_EXECUTABLE.into());
            }
            Ok(([(ptr, len), (std::ptr::null_mut(), 0)], None))
        })
    }

    /// [`with_len`](Self::with_len) among the code of this thread: the bytes that run often and those
    /// that rarely do. [`EXEC_EXHAUSTED`] if there is no such place or no room there.
    pub fn in_thread(
        lens: [usize; 2],
        fill: impl FnOnce([&mut [u8]; 2], [u64; 2]),
    ) -> Result<ExecMemory, String> {
        ExecMemory::reserve(lens[0] + lens[1], |_| {
            let region = Region::here().ok_or(EXEC_EXHAUSTED)?;
            let at = region.take(lens).ok_or(EXEC_EXHAUSTED)?;
            let parts = [(at[0], lens[0]), (at[1], lens[1])];
            // SAFETY: nothing else refers to the memory, and this thread runs no code while it is here.
            let done = unsafe {
                parts.iter().all(|&(p, n)| Region::open(p, n)) && {
                    fill(parts.map(|(p, n)| std::slice::from_raw_parts_mut(p, n)), at.map(|p| p as u64));
                    true
                } & parts.iter().all(|&(p, n)| Region::close(p, n))
            };
            if !done {
                for (part, (p, n)) in parts.into_iter().enumerate() {
                    region.give(part, p, n);
                }
                return Err(NOT_EXECUTABLE.into());
            }
            Ok((parts, Some(region)))
        })
    }

    /// Run `make` on `len`, counted against the budget of the thread.
    fn reserve(
        len: usize,
        make: impl FnOnce(usize) -> Result<Made, String>,
    ) -> Result<ExecMemory, String> {
        let budget = THREAD_BUDGET.with(|b| b.borrow().clone());
        if let Some(b) = &budget {
            if b.used.fetch_add(len, Ordering::Relaxed) + len > b.limit {
                b.used.fetch_sub(len, Ordering::Relaxed);
                return Err(exhausted(len, false));
            }
        }
        match make(len) {
            Ok((parts, region)) => Ok(ExecMemory { parts, region, budget }),
            Err(e) => {
                if let Some(b) = &budget {
                    b.used.fetch_sub(len, Ordering::Relaxed);
                }
                Err(e)
            }
        }
    }

    pub fn as_ptr(&self) -> *const u8 {
        self.parts[0].0
    }

    pub fn len(&self) -> usize {
        self.parts[0].1 + self.parts[1].1
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Where the bytes that run often are, and those that rarely do.
    pub fn parts(&self) -> [(*const u8, usize); 2] {
        self.parts.map(|(p, n)| (p.cast_const(), n))
    }
}

type Made = ([(*mut u8, usize); 2], Option<std::rc::Rc<Region>>);

const NOT_EXECUTABLE: &str = "jit: cannot make memory executable";

/// `len` bytes of zeroed, never-freed read-write memory straight from the OS (null where there
/// is none). Pages cost physical memory only once touched, unlike a zeroed heap block.
pub fn alloc_pages(len: usize) -> *mut u8 {
    // SAFETY: a fresh anonymous mapping; nothing else refers to it.
    unsafe { sys::alloc_data(len) }
}

pub use crate::sysinfo::host_page_size;

/// Native image mappings share the OS page primitives with JIT mappings, but
/// seal only their code prefix; the following GOT pages remain writable.
#[cfg(feature = "native")]
#[cfg(any(windows, all(unix, not(target_os = "macos"))))]
pub(crate) unsafe fn alloc_native_image(len: usize) -> *mut u8 {
    sys::alloc_data(len)
}

#[cfg(feature = "native")]
#[cfg(any(windows, all(unix, not(target_os = "macos"))))]
pub(crate) unsafe fn seal_native_code(base: *mut u8, code_len: usize) -> bool {
    sys::make_exec(base, code_len)
}

#[cfg(feature = "native")]
#[cfg(any(windows, all(unix, not(target_os = "macos"))))]
pub(crate) unsafe fn free_native_image(base: *mut u8, len: usize) {
    sys::free_exec(base, len)
}

#[cfg(feature = "native")]
#[cfg(target_os = "macos")]
pub(crate) unsafe fn alloc_native_image(len: usize) -> *mut u8 {
    sys::alloc(len)
}

#[cfg(feature = "native")]
#[cfg(target_os = "macos")]
pub(crate) unsafe fn seal_native_image(base: *mut u8, mapped_len: usize, code_len: usize) -> bool {
    sys::seal_native_image(base, mapped_len, code_len)
}

#[cfg(feature = "native")]
#[cfg(target_os = "macos")]
pub(crate) unsafe fn free_native_image(base: *mut u8, len: usize) {
    sys::free_native_image(base, len)
}

/// An owned zeroed read-write OS mapping, released on drop. Unlike executable code,
/// it never changes permissions and can hold an engine's bounded scratch storage.
pub struct DataMemory {
    ptr: *mut u8,
    len: usize,
}

impl DataMemory {
    pub fn new(len: usize) -> Option<Self> {
        let len = len.max(1);
        let ptr = alloc_pages(len);
        if ptr.is_null() {
            None
        } else {
            Some(Self { ptr, len })
        }
    }

    pub fn as_ptr(&self) -> *mut u8 {
        self.ptr
    }
}

impl Drop for DataMemory {
    fn drop(&mut self) {
        // Both OS mapping families release data/code with the same unmap operation.
        unsafe { sys::free_exec(self.ptr, self.len) }
    }
}

impl Drop for ExecMemory {
    fn drop(&mut self) {
        match &self.region {
            Some(region) => {
                for (part, (p, n)) in self.parts.into_iter().enumerate() {
                    region.give(part, p, n);
                }
            }
            None => unsafe { sys::free_exec(self.parts[0].0, self.parts[0].1) },
        }
        if let Some(b) = &self.budget {
            b.used.fetch_sub(self.len(), Ordering::Relaxed);
        }
        EXEC_FREED.fetch_add(1, Ordering::Relaxed);
    }
}

/// Let the hosted allocator release large compiler buffers directly. These
/// mappings hold ordinary data and have no execute permission.
#[cfg(target_os = "macos")]
pub fn use_data_pages() {
    // SAFETY: anonymous mappings are zeroed, page-aligned and can be
    // unmapped on any thread. Neither call allocates via the Rust heap.
    unsafe { lumen_common::fastalloc::install_page_source(sys::alloc_data, sys::free_exec) }
}

#[cfg(target_os = "macos")]
mod sys {
    extern "C" {
        fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, offset: isize) -> *mut u8;
        fn munmap(addr: *mut u8, len: usize) -> i32;
        fn pthread_jit_write_protect_np(enabled: i32);
        fn sys_icache_invalidate(start: *mut u8, len: usize);
    }
    const PROT_RWX: i32 = 0x1 | 0x2 | 0x4;
    const MAP_PRIVATE_ANON_JIT: i32 = 0x0002 | 0x1000 | 0x0800;

    pub unsafe fn alloc(len: usize) -> *mut u8 {
        let mem = mmap(
            std::ptr::null_mut(),
            len,
            PROT_RWX,
            MAP_PRIVATE_ANON_JIT,
            -1,
            0,
        );
        if mem as isize == -1 {
            return std::ptr::null_mut();
        }
        pthread_jit_write_protect_np(0);
        mem
    }

    pub unsafe fn alloc_data(len: usize) -> *mut u8 {
        const PROT_RW: i32 = 0x1 | 0x2;
        const MAP_PRIVATE_ANON: i32 = 0x0002 | 0x1000;
        let mem = mmap(std::ptr::null_mut(), len, PROT_RW, MAP_PRIVATE_ANON, -1, 0);
        if mem as isize == -1 {
            return std::ptr::null_mut();
        }
        mem
    }

    pub unsafe fn make_exec(mem: *mut u8, len: usize) -> bool {
        pthread_jit_write_protect_np(1);
        sys_icache_invalidate(mem, len);
        true
    }

    pub unsafe fn reserve(len: usize, _near: usize) -> *mut u8 {
        let mem = alloc(len);
        if !mem.is_null() {
            pthread_jit_write_protect_np(1);
        }
        mem
    }

    pub unsafe fn open(_mem: *mut u8, _len: usize) -> bool {
        pthread_jit_write_protect_np(0);
        true
    }

    #[cfg(feature = "native")]
    pub unsafe fn seal_native_image(base: *mut u8, mapped_len: usize, code_len: usize) -> bool {
        // GOT pages need ordinary RW memory: the thread's JIT write-protect
        // state would otherwise make the mutable GOT inaccessible while running.
        let tail = base.add(code_len);
        let tail_len = mapped_len - code_len;
        let data = std::slice::from_raw_parts(tail, tail_len).to_vec();
        let remapped = mmap(tail, tail_len, 3, 0x0002 | 0x1000 | 0x0010, -1, 0);
        if remapped != tail {
            pthread_jit_write_protect_np(1);
            return false;
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), tail, tail_len);
        sys_icache_invalidate(base, code_len);
        // XNU refuses mprotect on MAP_JIT pages (EACCES); W^X for them is the
        // per-thread write-protect switch, which every new thread starts with on.
        pthread_jit_write_protect_np(1);
        true
    }

    #[cfg(feature = "native")]
    pub unsafe fn free_native_image(mem: *mut u8, len: usize) {
        // Loading can fail before sealing. Restore the executing-thread policy
        // on that path as well as after a successfully sealed allocation.
        pthread_jit_write_protect_np(1);
        free_exec(mem, len);
    }

    pub unsafe fn free_exec(mem: *mut u8, len: usize) {
        munmap(mem, len);
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod sys {
    // The `libc` declarations: `off_t` is 64-bit on musl (and with LFS) even on 32-bit
    // targets, so a hand-written `mmap` prototype would pass the offset wrongly there.
    use libc::{PROT_EXEC, PROT_READ, PROT_WRITE};
    const MAP_PRIVATE_ANON: i32 = libc::MAP_PRIVATE | libc::MAP_ANON;

    unsafe fn mmap(
        addr: *mut u8,
        len: usize,
        prot: i32,
        flags: i32,
        fd: i32,
        offset: i64,
    ) -> *mut u8 {
        libc::mmap(addr.cast(), len, prot, flags, fd, offset as libc::off_t).cast()
    }

    unsafe fn mprotect(addr: *mut u8, len: usize, prot: i32) -> i32 {
        libc::mprotect(addr.cast(), len, prot)
    }

    unsafe fn munmap(addr: *mut u8, len: usize) -> i32 {
        libc::munmap(addr.cast(), len)
    }

    #[cfg(target_arch = "aarch64")]
    unsafe fn flush_icache(start: *mut u8, len: usize) {
        use core::arch::asm;
        let ctr: usize;
        asm!("mrs {ctr}, ctr_el0", ctr = out(reg) ctr, options(nostack, preserves_flags));
        let dline = 4usize << ((ctr >> 16) & 0xf);
        let iline = 4usize << (ctr & 0xf);
        let end = start as usize + len;
        let mut p = (start as usize) & !(dline - 1);
        while p < end {
            asm!("dc cvau, {p}", p = in(reg) p, options(nostack, preserves_flags));
            p += dline;
        }
        asm!("dsb ish", options(nostack, preserves_flags));
        p = (start as usize) & !(iline - 1);
        while p < end {
            asm!("ic ivau, {p}", p = in(reg) p, options(nostack, preserves_flags));
            p += iline;
        }
        asm!("dsb ish", "isb", options(nostack, preserves_flags));
    }

    /// AArch32 has no user-mode cache maintenance: the kernel's ARM-private
    /// `cacheflush` call cleans D and invalidates I. Called directly (it is all
    /// libgcc's `__clear_cache` does), so musl builds, which lack that helper, link.
    #[cfg(all(target_arch = "arm", any(target_os = "linux", target_os = "android")))]
    unsafe fn flush_icache(start: *mut u8, len: usize) {
        const ARM_NR_CACHEFLUSH: libc::c_long = 0x0f_0002;
        libc::syscall(ARM_NR_CACHEFLUSH, start, start.add(len), 0);
    }

    /// Other AArch32 systems: the libgcc/compiler-rt helper.
    #[cfg(all(
        target_arch = "arm",
        not(any(target_os = "linux", target_os = "android"))
    ))]
    unsafe fn flush_icache(start: *mut u8, len: usize) {
        extern "C" {
            fn __clear_cache(start: *mut core::ffi::c_char, end: *mut core::ffi::c_char);
        }
        __clear_cache(start.cast(), start.add(len).cast());
    }

    #[cfg(not(any(target_arch = "aarch64", target_arch = "arm")))]
    unsafe fn flush_icache(_: *mut u8, _: usize) {}

    pub unsafe fn alloc(len: usize) -> *mut u8 {
        let mem = mmap(
            std::ptr::null_mut(),
            len,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE_ANON,
            -1,
            0,
        );
        if mem as isize == -1 {
            return std::ptr::null_mut();
        }
        mem
    }

    pub unsafe fn alloc_data(len: usize) -> *mut u8 {
        alloc(len)
    }

    pub unsafe fn reserve(len: usize, near: usize) -> *mut u8 {
        const STEP: usize = 64 << 20;
        let reach = (1 << 31) - 2 * STEP - len;
        // The heap grows from behind the program, so look before it.
        for back in (1..=reach / STEP).map(|k| k * STEP) {
            let Some(hint) = (near & !(STEP - 1)).checked_sub(back).filter(|&h| h != 0) else { break };
            let flags = MAP_PRIVATE_ANON | libc::MAP_NORESERVE;
            let mem = mmap(hint as *mut u8, len, libc::PROT_NONE, flags, -1, 0);
            if mem as isize == -1 {
                break;
            }
            if near.abs_diff(mem as usize) <= reach {
                return mem;
            }
            munmap(mem, len);
        }
        std::ptr::null_mut()
    }

    pub unsafe fn open(mem: *mut u8, len: usize) -> bool {
        mprotect(mem, len, PROT_READ | PROT_WRITE) == 0
    }

    pub unsafe fn make_exec(mem: *mut u8, len: usize) -> bool {
        flush_icache(mem, len);
        mprotect(mem, len, PROT_READ | PROT_EXEC) == 0
    }

    pub unsafe fn free_exec(mem: *mut u8, len: usize) {
        munmap(mem, len);
    }
}

#[cfg(windows)]
mod sys {
    #[link(name = "kernel32")]
    extern "system" {
        fn VirtualAlloc(addr: *mut u8, len: usize, kind: u32, protect: u32) -> *mut u8;
        fn VirtualProtect(addr: *mut u8, len: usize, protect: u32, old: *mut u32) -> i32;
        fn VirtualQuery(addr: *const u8, info: *mut Info, len: usize) -> usize;
        fn VirtualFree(addr: *mut u8, len: usize, kind: u32) -> i32;
        fn FlushInstructionCache(process: *mut u8, addr: *const u8, len: usize) -> i32;
        fn GetCurrentProcess() -> *mut u8;
    }
    /// `MEMORY_BASIC_INFORMATION`.
    #[repr(C)]
    struct Info {
        base: usize,
        allocation: usize,
        allocation_protect: u32,
        partition: u16,
        len: usize,
        state: u32,
        protect: u32,
        kind: u32,
    }

    const MEM_COMMIT: u32 = 0x1000;
    const MEM_RESERVE: u32 = 0x2000;
    const MEM_FREE: u32 = 0x10000;
    const PAGE_NOACCESS: u32 = 0x01;
    const MEM_COMMIT_RESERVE: u32 = MEM_COMMIT | MEM_RESERVE;
    const MEM_RELEASE: u32 = 0x8000;
    const PAGE_READWRITE: u32 = 0x04;
    const PAGE_EXECUTE_READ: u32 = 0x20;

    pub unsafe fn alloc(len: usize) -> *mut u8 {
        VirtualAlloc(
            std::ptr::null_mut(),
            len,
            MEM_COMMIT_RESERVE,
            PAGE_READWRITE,
        )
    }

    pub unsafe fn alloc_data(len: usize) -> *mut u8 {
        alloc(len)
    }

    pub unsafe fn reserve(len: usize, near: usize) -> *mut u8 {
        const GRANULE: usize = 1 << 16;
        const IMAGE: usize = 128 << 20;
        let reach = (1usize << 31) - IMAGE - len;
        let mut found: Option<usize> = None;
        let mut at = near.saturating_sub(reach).max(GRANULE);
        while at < near.saturating_add(reach) {
            let mut info = std::mem::zeroed::<Info>();
            if VirtualQuery(at as *const u8, &mut info, std::mem::size_of::<Info>()) == 0 {
                break;
            }
            let end = info.base + info.len;
            let start = info.base.next_multiple_of(GRANULE);
            if info.state == MEM_FREE && start + len <= end {
                // The nearest place before the program, else the nearest behind it.
                if start > near {
                    found = found.or(Some(start));
                    break;
                }
                found = Some((end - len) / GRANULE * GRANULE);
            }
            at = end;
        }
        found.map_or(std::ptr::null_mut(), |at| VirtualAlloc(at as *mut u8, len, MEM_RESERVE, PAGE_NOACCESS))
    }

    pub unsafe fn open(mem: *mut u8, len: usize) -> bool {
        let mut old = 0;
        !VirtualAlloc(mem, len, MEM_COMMIT, PAGE_READWRITE).is_null()
            && VirtualProtect(mem, len, PAGE_READWRITE, &mut old) != 0
    }

    pub unsafe fn make_exec(mem: *mut u8, len: usize) -> bool {
        let mut old = 0;
        VirtualProtect(mem, len, PAGE_EXECUTE_READ, &mut old) != 0
            && FlushInstructionCache(GetCurrentProcess(), mem, len) != 0
    }

    pub unsafe fn free_exec(mem: *mut u8, _len: usize) {
        VirtualFree(mem, 0, MEM_RELEASE);
    }
}

/// No executable memory on targets without an OS memory API (wasm32): allocation fails and
/// callers fall back (on wasm32, to the WebAssembly backend).
#[cfg(all(any(target_arch = "aarch64", target_arch = "x86_64"), target_os = "none"))]
mod sys {
    pub unsafe fn alloc(len: usize) -> *mut u8 {
        match super::NATIVE_BACKEND.get() {
            Some(backend) => unsafe { (backend.alloc)(len) },
            None => std::ptr::null_mut(),
        }
    }

    pub unsafe fn alloc_data(_: usize) -> *mut u8 {
        // Scratch data must not consume the bounded executable-page arena.
        std::ptr::null_mut()
    }

    pub unsafe fn reserve(_len: usize, _near: usize) -> *mut u8 {
        std::ptr::null_mut()
    }

    pub unsafe fn open(_mem: *mut u8, _len: usize) -> bool {
        false
    }

    pub unsafe fn make_exec(memory: *mut u8, len: usize) -> bool {
        super::NATIVE_BACKEND
            .get()
            .is_some_and(|backend| unsafe { (backend.seal)(memory, len) })
    }

    pub unsafe fn free_exec(memory: *mut u8, len: usize) {
        if let Some(backend) = super::NATIVE_BACKEND.get() {
            unsafe { (backend.free)(memory, len) }
        }
    }
}

#[cfg(not(any(unix, windows, all(any(target_arch = "aarch64", target_arch = "x86_64"), target_os = "none"))))]
mod sys {
    pub unsafe fn alloc(_len: usize) -> *mut u8 {
        std::ptr::null_mut()
    }
    pub unsafe fn alloc_data(_len: usize) -> *mut u8 {
        std::ptr::null_mut()
    }
    pub unsafe fn reserve(_len: usize, _near: usize) -> *mut u8 {
        std::ptr::null_mut()
    }
    pub unsafe fn open(_mem: *mut u8, _len: usize) -> bool {
        false
    }
    pub unsafe fn make_exec(_mem: *mut u8, _len: usize) -> bool {
        false
    }
    pub unsafe fn free_exec(_mem: *mut u8, _len: usize) {}
}

#[cfg(all(test, any(windows, unix)))]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard};

    static GLOBAL_COUNTERS: Mutex<()> = Mutex::new(());

    fn serialize_counters() -> MutexGuard<'static, ()> {
        GLOBAL_COUNTERS.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn data_pages_can_move_between_classes_and_threads() {
        use lumen_common::fastalloc::ClassAlloc;
        use std::alloc::{GlobalAlloc, Layout};

        use_data_pages();
        struct Block(*mut u8, usize);
        // SAFETY: the allocating thread gives up exclusive ownership on return.
        unsafe impl Send for Block {}
        let Block(p, len) = std::thread::spawn(|| {
            use_data_pages();
            let size = 1024 * 1024 + 17;
            let layout = Layout::array::<u8>(size).unwrap();
            // SAFETY: this test is not the global allocator. Use the same
            // ClassAlloc for the allocation, both resizes and the release.
            unsafe {
                let p = ClassAlloc.alloc_zeroed(layout);
                assert!(!p.is_null());
                assert!(std::slice::from_raw_parts(p, size).iter().all(|&b| b == 0));
                p.add(8100).write(17);
                let p = ClassAlloc.realloc(p, layout, 2 * size);
                assert!(!p.is_null());
                Block(p, 2 * size)
            }
        }).join().unwrap();
        // SAFETY: the allocating thread has relinquished this live allocation.
        unsafe {
            let p = ClassAlloc.realloc(p, Layout::array::<u8>(len).unwrap(), 8192);
            assert!(!p.is_null());
            assert_eq!(p.add(8100).read(), 17);
            ClassAlloc.dealloc(p, Layout::array::<u8>(8192).unwrap());
        }
    }

    #[test]
    fn thread_limit_fails_allocation_past_the_budget_and_counts_frees() {
        let _serial = serialize_counters();
        set_thread_exec_limit(Some(300));
        let trim = exec_trim_generation();
        let a = ExecMemory::new(&[0xc3; 200]).unwrap();
        let freed = exec_freed_generation();
        assert_eq!(
            ExecMemory::new(&[0xc3; 200]).err().as_deref(),
            Some(EXEC_EXHAUSTED)
        );
        assert_eq!(last_failed_len(), 200);
        assert_eq!(
            exec_trim_generation(),
            trim,
            "a thread budget is not arena pressure"
        );
        drop(a);
        assert!(exec_freed_generation() > freed);
        let b = ExecMemory::new(&[0xc3; 200]).unwrap();
        set_thread_exec_limit(None);
        drop(b);
        assert!(ExecMemory::new(&[0xc3; 4096]).is_ok());
    }

    #[test]
    fn requesting_a_trim_moves_the_generation() {
        let _serial = serialize_counters();
        let before = exec_trim_generation();
        request_exec_trim();
        assert!(exec_trim_generation() > before);
    }
}
