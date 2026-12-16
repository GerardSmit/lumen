//! Return a real allocation failure for one specific packed array size. The
//! flag is thread-local and the allocator never calls the runtime.
use lumen_luau::table::{KeyError, Table};
use lumen_luau::value::Slot;
use lumen_luau::{Runtime, Value};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

const ELEMENTS: usize = 4093;
const BYTES: usize = ELEMENTS * size_of::<Slot>();
thread_local! {
    static REFUSALS: Cell<usize> = const { Cell::new(0) };
}

#[global_allocator]
static ALLOC: Fault = Fault;
struct Fault;

fn refuse(size: usize) -> bool {
    size == BYTES
        && REFUSALS
            .try_with(|left| {
                let n = left.get();
                left.set(n.saturating_sub(1));
                n > 0
            })
            .unwrap_or(false)
}

// SAFETY: all successful allocations and matching frees go through System.
// A failed realloc leaves the original allocation owned by its caller.
unsafe impl GlobalAlloc for Fault {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if refuse(layout.size()) {
            return std::ptr::null_mut();
        }
        System.alloc(layout)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        if refuse(size) {
            return std::ptr::null_mut();
        }
        System.realloc(ptr, layout, size)
    }
}

#[test]
fn failed_array_growth_keeps_existing_entries() {
    let mut t = Table::with_capacity(2, 1);
    t.set_int(1, Value::Num(7.0));
    t.set_str("hp", Value::Num(9.0));
    REFUSALS.set(1);
    assert_eq!(t.resize_array(ELEMENTS), Err(KeyError::Memory));
    assert_eq!(REFUSALS.get(), 0);
    assert_eq!(t.array_len(), 2);
    assert!(matches!(t.get_int(1), Value::Num(7.0)));
    assert!(matches!(t.get_str(b"hp"), Value::Num(9.0)));
    t.resize_array(ELEMENTS).unwrap();
    assert_eq!(t.array_len(), ELEMENTS);
    assert!(matches!(t.get_str(b"hp"), Value::Num(9.0)));
}

#[test]
fn table_creation_collects_and_retries_only_once() {
    let mut rt = Runtime::new();
    rt.set_gc_workspace_limit(16 << 10).unwrap();
    let f = rt
        .load(b"return table.create(4093, 73)[4093]", "=retry")
        .unwrap();
    for failures in [1, 2, 0] {
        REFUSALS.set(failures);
        let result = rt.run_main(f.clone(), &[]);
        assert_eq!(REFUSALS.get(), 0);
        if failures == 2 {
            assert_eq!(result.unwrap_err().message(), "not enough memory");
        } else {
            assert!(matches!(result.unwrap()[0], Value::Num(73.0)));
        }
    }
}
