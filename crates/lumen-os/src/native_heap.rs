//! Memory that can be transferred to or from native code. These are raw
//! platform functions. Only return a block to its original allocator.

#[cfg(unix)]
pub use libc::{calloc, free, malloc, realloc};

#[cfg(windows)]
use std::ffi::c_void;

#[cfg(windows)]
unsafe extern "C" {
    pub fn malloc(size: usize) -> *mut c_void;
    pub fn calloc(count: usize, size: usize) -> *mut c_void;
    pub fn realloc(block: *mut c_void, size: usize) -> *mut c_void;
    pub fn free(block: *mut c_void);
}

#[cfg(windows)]
#[link(name = "ole32")]
unsafe extern "system" {
    #[link_name = "CoTaskMemAlloc"]
    pub fn task_alloc(size: usize) -> *mut c_void;
    #[link_name = "CoTaskMemRealloc"]
    pub fn task_realloc(block: *mut c_void, size: usize) -> *mut c_void;
    #[link_name = "CoTaskMemFree"]
    pub fn task_free(block: *mut c_void);
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    #[link_name = "LocalAlloc"]
    pub fn local_alloc(flags: u32, size: usize) -> *mut c_void;
    #[link_name = "LocalReAlloc"]
    pub fn local_realloc(block: *mut c_void, size: usize, flags: u32) -> *mut c_void;
    #[link_name = "LocalFree"]
    pub fn local_free(block: *mut c_void) -> *mut c_void;
}
