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

fn layout(size: usize, align: usize) -> Layout {
    Layout::from_size_align(size.max(1) + HEADER.max(align), align.max(HEADER)).expect("allocation size")
}

/// A block of unmanaged memory (`malloc`, `calloc`, aligned variants): the size and alignment live
/// in a header so `free` and `realloc` need only the pointer. Zero on failure.
pub fn malloc(size: usize, align: usize, zeroed: bool) -> usize {
    let (l, off) = (layout(size, align), HEADER.max(align));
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
        unsafe { dealloc(base, layout(size, align)) };
    }
}

/// `realloc`: contents up to the smaller size are kept. A null `p` allocates.
pub fn realloc_block(p: usize, size: usize, align: usize) -> usize {
    if p == 0 {
        return malloc(size, align, false);
    }
    let (base, old, a) = parts(p);
    let off = HEADER.max(a);
    // SAFETY: the block was allocated by `malloc` with this layout; the header is rewritten below.
    unsafe {
        let nb = realloc(base, layout(old, a), layout(size, a).size());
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
