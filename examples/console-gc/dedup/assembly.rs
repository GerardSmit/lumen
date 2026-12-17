//! Standalone probe linked against the already built lumen_cil rlib.
//! Watch the exact duplicate buffer, independent of other metadata allocations.
use lumen_cil::metadata::Universe;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicPtr, Ordering};

struct Watch;
static DUPLICATE: AtomicPtr<u8> = AtomicPtr::new(std::ptr::null_mut());

#[global_allocator]
static ALLOC: Watch = Watch;

unsafe impl GlobalAlloc for Watch {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if ptr == DUPLICATE.load(Ordering::Relaxed) {
            DUPLICATE.store(std::ptr::null_mut(), Ordering::Relaxed);
        }
        unsafe { System.dealloc(ptr, layout) }
    }
}

fn main() {
    let path = std::env::args_os().nth(1).unwrap();
    let mut vm = Universe::new();
    let first = vm.load_file(path.as_ref()).unwrap();
    let mut copy = std::fs::read(path).unwrap().into_boxed_slice().into_vec();
    DUPLICATE.store(copy.as_mut_ptr(), Ordering::Relaxed);
    let second = vm.load_bytes(copy, None).unwrap();
    assert!(first == second && vm.assemblies().len() == 1);
    let released = DUPLICATE.load(Ordering::Relaxed).is_null();
    println!("{{\"one_id\":true,\"duplicate_buffer_released\":{released}}}");
}
