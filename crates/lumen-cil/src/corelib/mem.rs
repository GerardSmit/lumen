//! The one place natives touch managed or unmanaged memory through an address.
//!
//! CoreLib hands natives raw pointers (`byte*`, `ref byte`, `char*`). With the CoreCLR layout
//! contract a managed pointer is an address into byte-addressable object memory, so a native reads
//! and writes it directly. If the value-type and pointer representation (P1-2) ever stops being
//! plain addresses, this module is the only code that changes.

use std::alloc::{alloc, alloc_zeroed, dealloc, realloc, Layout};

/// # Safety
/// `addr` is a writable `T` location (or any address when `T` is zero-sized).
#[inline]
pub unsafe fn write<T: Copy>(addr: usize, v: T) {
    (addr as *mut T).write_unaligned(v);
}

/// # Safety
/// `addr` is a readable `T` location.
#[inline]
pub unsafe fn read<T: Copy>(addr: usize) -> T {
    (addr as *const T).read_unaligned()
}

/// The stack value of kind `st` stored at `addr` (the typed form of [`read`], shared with object
/// fields and array elements).
///
/// # Safety
/// `addr` holds a stored value of that kind.
#[inline]
pub unsafe fn load(addr: usize, st: crate::types::Store) -> crate::value::Value {
    crate::objects::load(addr as *const u8, st)
}

/// Store `v` at `addr` as kind `st`; a reference store counts the new target and releases the old.
///
/// # Safety
/// `addr` is a writable location of that kind.
#[inline]
pub unsafe fn store(addr: usize, st: crate::types::Store, v: &crate::value::Value) {
    crate::objects::store(addr as *mut u8, st, v)
}

/// `memmove`.
///
/// # Safety
/// Both ranges are `len` valid bytes; they may overlap.
#[inline]
pub unsafe fn copy(dst: usize, src: usize, len: usize) {
    if len != 0 {
        std::ptr::copy(src as *const u8, dst as *mut u8, len);
    }
}

/// `memset`.
///
/// # Safety
/// `dst` is `len` writable bytes.
#[inline]
pub unsafe fn fill(dst: usize, byte: u8, len: usize) {
    if len != 0 {
        std::ptr::write_bytes(dst as *mut u8, byte, len);
    }
}

/// # Safety
/// `addr` is `len` readable bytes that stay unchanged while the slice is used.
#[inline]
pub unsafe fn bytes<'a>(addr: usize, len: usize) -> &'a [u8] {
    if len == 0 {
        &[]
    } else {
        std::slice::from_raw_parts(addr as *const u8, len)
    }
}

/// # Safety
/// `addr` is `len` writable bytes that nothing else accesses while the slice is used.
#[inline]
pub unsafe fn bytes_mut<'a>(addr: usize, len: usize) -> &'a mut [u8] {
    if len == 0 {
        &mut []
    } else {
        std::slice::from_raw_parts_mut(addr as *mut u8, len)
    }
}

const HEADER: usize = 16;

fn layout(size: usize, align: usize) -> Option<Layout> {
    if !align.is_power_of_two() {
        return None;
    }
    let bytes = size.max(1).checked_add(HEADER.max(align))?;
    Layout::from_size_align(bytes, align.max(HEADER)).ok()
}

// Ordinary NativeMemory blocks must belong to the system C allocator when
// the host may pass ownership to or from a native library. Keep interpreter
// builds independent of platform allocator imports.
#[cfg(all(feature = "interop", any(windows, unix)))]
pub(crate) mod external {
    use lumen_os::native_heap as heap;

    pub(crate) fn alloc(size: usize) -> usize {
        // SAFETY: the C allocator accepts any requested size.
        unsafe { heap::malloc(size.max(1)) as usize }
    }

    pub(crate) fn calloc(count: usize, size: usize) -> usize {
        // Reserve a unique live block even when the requested length is zero.
        let (count, size) = if count == 0 || size == 0 { (1, 1) } else { (count, size) };
        // SAFETY: calloc checks the product for overflow.
        unsafe { heap::calloc(count, size) as usize }
    }

    pub(crate) fn realloc(p: usize, size: usize) -> usize {
        // SAFETY: the native caller supplies null or a live C allocation.
        unsafe { heap::realloc(p as *mut _, size.max(1)) as usize }
    }

    pub(crate) fn free(p: usize) {
        // SAFETY: the native caller transfers a live C allocation or null.
        unsafe { heap::free(p as *mut _) }
    }
}

#[cfg(not(all(feature = "interop", any(windows, unix))))]
pub(crate) mod external {
    pub(crate) fn alloc(size: usize) -> usize {
        super::malloc(size, 16, false)
    }

    pub(crate) fn calloc(count: usize, size: usize) -> usize {
        count.checked_mul(size).map_or(0, |n| super::malloc(n, 16, true))
    }

    pub(crate) fn realloc(p: usize, size: usize) -> usize {
        super::realloc_block(p, size, 16)
    }

    pub(crate) use super::free;
}

/// The task allocator owns Marshal strings, including strings nested in a
/// native structure. Native code may release these after a call has ended.
#[cfg(all(windows, feature = "interop"))]
pub(crate) mod task {
    use lumen_os::native_heap as heap;

    pub(crate) fn alloc(size: usize) -> usize {
        // SAFETY: CoTaskMemAlloc accepts any size, including zero.
        unsafe { heap::task_alloc(size) as usize }
    }

    pub(crate) fn realloc(p: usize, size: usize) -> usize {
        // SAFETY: this is a live task allocation or null.
        unsafe { heap::task_realloc(p as *mut _, size) as usize }
    }

    pub(crate) fn free(p: usize) {
        // SAFETY: the caller transfers a task allocation or null.
        unsafe { heap::task_free(p as *mut _) }
    }
}

#[cfg(not(all(windows, feature = "interop")))]
pub(crate) mod task {
    pub(crate) use super::external::{alloc, free};

    pub(crate) fn realloc(p: usize, size: usize) -> usize {
        if p != 0 && size == 0 {
            free(p);
            return 0;
        }
        super::external::realloc(p, size)
    }
}

/// Allocations released with their runtime owner. A type's zeroed memory
/// uses the internal aligned allocator. Native arguments use task memory.
#[derive(Default)]
pub(crate) struct OwnedBlocks<const TASK: bool = false> {
    pointers: Vec<usize>,
}

pub(crate) type TaskBlocks = OwnedBlocks<true>;

impl OwnedBlocks {
    pub(crate) fn zeroed(&mut self, size: usize, align: usize) -> Option<usize> {
        self.pointers.try_reserve(1).ok()?;
        let p = malloc(size, align, true);
        if p == 0 { return None; }
        self.pointers.push(p);
        Some(p)
    }
}

impl TaskBlocks {
    pub(crate) fn copy_bytes(&mut self, data: &[u8]) -> Option<usize> {
        self.pointers.try_reserve(1).ok()?;
        let p = task::alloc(data.len());
        if p == 0 { return None; }
        self.pointers.push(p);
        // SAFETY: the fresh allocation holds the entire source slice.
        unsafe { copy(p, data.as_ptr() as usize, data.len()) };
        Some(p)
    }

    /// The native caller or DestroyStructure will release the blocks.
    pub(crate) fn transfer(mut self) {
        self.pointers.clear();
    }
}

impl<const TASK: bool> Drop for OwnedBlocks<TASK> {
    fn drop(&mut self) {
        for &p in &self.pointers {
            if TASK { task::free(p) } else { free(p) }
        }
    }
}

/// A block of unmanaged memory (`malloc`, `calloc`, aligned variants): the size and alignment live
/// in a header so `free` and `realloc` need only the pointer. Zero on failure.
pub fn malloc(size: usize, align: usize, zeroed: bool) -> usize {
    let Some(l) = layout(size, align) else { return 0 };
    let off = HEADER.max(align);
    // SAFETY: the layout has a non-zero size.
    let base = unsafe { if zeroed { alloc_zeroed(l) } else { alloc(l) } };
    if base.is_null() {
        return 0;
    }
    // SAFETY: `off >= HEADER` bytes precede the returned address inside the block.
    unsafe {
        let p = base.add(off);
        (p.sub(16) as *mut usize).write(size);
        (p.sub(8) as *mut usize).write(align);
        p as usize
    }
}

fn parts(p: usize) -> (*mut u8, usize, usize) {
    // SAFETY: `p` came from `malloc`, which wrote the header just before it.
    unsafe {
        let b = p as *mut u8;
        let size = (b.sub(16) as *const usize).read();
        let align = (b.sub(8) as *const usize).read();
        (b.sub(HEADER.max(align)), size, align)
    }
}

/// `free`; a null pointer is ignored.
pub fn free(p: usize) {
    if p != 0 {
        let (base, size, align) = parts(p);
        // SAFETY: the block was allocated by `malloc` with this layout.
        unsafe { dealloc(base, layout(size, align).expect("a live allocation")) };
    }
}

/// `realloc`: contents up to the smaller size are kept. A null `p` allocates.
pub fn realloc_block(p: usize, size: usize, align: usize) -> usize {
    if p == 0 {
        return malloc(size, align, false);
    }
    let Some(requested) = layout(size, align) else { return 0 };
    let (base, old, a) = parts(p);
    if align > a {
        // Increasing alignment can move the payload relative to its header.
        // Leave the original allocation intact if the replacement fails.
        let q = malloc(size, align, false);
        if q != 0 {
            // SAFETY: these are disjoint allocations with the stated sizes.
            unsafe { copy(q, p, old.min(size)) };
            free(p);
        }
        return q;
    }
    let wanted = if align == a {
        requested
    } else {
        let Some(l) = layout(size, a) else { return 0 };
        l
    };
    let off = HEADER.max(a);
    // SAFETY: both layouts have the original alignment and nonzero size.
    unsafe {
        let nb = realloc(base, layout(old, a).expect("a live allocation"), wanted.size());
        if nb.is_null() {
            return 0;
        }
        let np = nb.add(off);
        (np.sub(16) as *mut usize).write(size);
        (np.sub(8) as *mut usize).write(a);
        np as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malloc_free_realloc() {
        let p = malloc(10, 16, true);
        assert_ne!(p, 0);
        assert_eq!(p % 16, 0);
        unsafe {
            assert_eq!(read::<u64>(p), 0);
            write::<u32>(p, 0xdeadbeef);
        }
        let q = realloc_block(p, 4096, 16);
        unsafe { assert_eq!(read::<u32>(q), 0xdeadbeef) };
        free(q);
        free(0);
    }

    #[test]
    fn allocation_errors_keep_the_old_block_and_alignment_changes_preserve_data() {
        assert_eq!(malloc(usize::MAX, 16, false), 0);
        assert_eq!(malloc(5, 24, true), 0);
        let p = malloc(8, 8, true);
        assert_ne!(p, 0);
        unsafe { write::<u64>(p, 0xdef0_1234_5678_9abc) };
        assert_eq!(realloc_block(p, usize::MAX, 16), 0);
        let q = realloc_block(p, 32, 128);
        assert_ne!(q, 0);
        assert_eq!(q % 128, 0);
        assert_eq!(unsafe { read::<u64>(q) }, 0xdef0_1234_5678_9abc);
        free(q);

        let mut blocks = OwnedBlocks::default();
        let data = blocks.zeroed(64, 64).unwrap();
        assert_eq!(data % 64, 0);
        for _ in 0..16 { blocks.zeroed(0, 1).unwrap(); }
        assert_eq!(unsafe { bytes(data, 64) }, &[0u8; 64]);
    }

    #[test]
    fn overlapping_copy_and_fill() {
        let mut v = [1u8, 2, 3, 4, 5, 6];
        let a = v.as_mut_ptr() as usize;
        unsafe {
            copy(a + 1, a, 4);
            assert_eq!(v, [1, 1, 2, 3, 4, 6]);
            fill(a, 9, 2);
        }
        assert_eq!(v[..3], [9, 9, 2]);
    }
}
