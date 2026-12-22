//! Runs a compiled program in a WebAssembly embedder: the hooks of `console_gc.h` over linear
//! memory, and the interface between the module and its embedder.
//!
//! The module imports `lumen.write(channel, bytes, length)`, channel 0 for output and 1 for
//! errors, and `lumen.clock(source)` in seconds, source 0 monotonic and 1 the wall clock. It
//! exports its `memory` and [`lumen_run`].

use core::cell::UnsafeCell;
use core::ptr;
use dlmalloc::Dlmalloc;
use lumen_vm::managed::{lumen_v1_context_close, lumen_v1_context_new, lumen_v1_take_error, Context};

/// Live objects and slab chunks a program may use, as in `programs/driver.c`.
const LIVE: u32 = 262_144;
const CHUNKS: u32 = 256;
/// Stack a program may use, of the about 1 MiB embedders have for the frames of a module.
const STACK: u32 = 920 * 1024;
const JOB_BATCH: u32 = 256;
const JOB_ROUNDS: u32 = 65_536;
const OK: u32 = 0;
/// Jobs remain after a bounded run.
const SUSPENDED: u32 = 6;
const UNSUPPORTED: u32 = 3;

type Output = unsafe extern "C" fn(channel: u32, bytes: *const u8, length: u32);
type Clock = unsafe extern "C" fn(source: u32) -> f64;

#[link(wasm_import_module = "lumen")]
extern "C" {
    fn write(channel: u32, bytes: *const u8, length: u32);
    fn clock(source: u32) -> f64;
}

extern "C" {
    fn lumen_program_open(ctx: *mut Context) -> u32;
    fn lumen_program_main(ctx: *mut Context) -> u32;
    fn lumen_v1_set_output(ctx: *mut Context, output: Output);
    fn lumen_v1_set_clock(ctx: *mut Context, clock: Clock);
    fn lumen_v1_set_stack(ctx: *mut Context, bytes: u32);
    fn lumen_v1_module_status(ctx: *mut Context, out: *mut u8, capacity: u32) -> u32;
    fn lumen_v1_run_jobs(ctx: *mut Context, limit: u32, ran: *mut u32) -> u32;
}

unsafe extern "C" fn emit(channel: u32, bytes: *const u8, length: u32) { write(channel, bytes, length) }

unsafe extern "C" fn now(source: u32) -> f64 { clock(source) }

fn report(text: &str) {
    // SAFETY: the embedder reads the text before it returns.
    unsafe { write(1, text.as_ptr(), text.len() as u32) }
}

struct Memory(UnsafeCell<Dlmalloc>);
// SAFETY: the module is built without threads.
unsafe impl Sync for Memory {}
static MEMORY: Memory = Memory(UnsafeCell::new(Dlmalloc::new()));

#[no_mangle]
unsafe extern "C" fn console_alloc(size: usize, alignment: usize) -> *mut u8 {
    (*MEMORY.0.get()).malloc(size.max(1), alignment)
}

#[no_mangle]
unsafe extern "C" fn console_free(at: *mut u8, size: usize, alignment: usize) {
    (*MEMORY.0.get()).free(at, size.max(1), alignment)
}

#[no_mangle]
extern "C" fn console_panic() -> ! {
    report("lumen: runtime panic\n");
    core::arch::wasm32::unreachable()
}

#[cfg(feature = "trace")]
#[no_mangle]
unsafe extern "C" fn console_trace(file: *const u8, length: u32, _line: u32) {
    report("panic at ");
    write(1, file, length);
    report("\n");
}

/// Run the program to its end, its pending jobs included: 0 when it finished, 1 after an
/// uncaught error, 77 when the runtime refused an operation and 70 without a context.
#[no_mangle]
pub extern "C" fn lumen_run() -> u32 {
    let ctx = lumen_v1_context_new(LIVE, CHUNKS);
    if ctx.is_null() {
        report("lumen: cannot create a context\n");
        return 70;
    }
    // SAFETY: the context is live until it is closed below, and both callbacks are functions of
    // this module.
    unsafe {
        lumen_v1_set_output(ctx, emit);
        lumen_v1_set_clock(ctx, now);
        lumen_v1_set_stack(ctx, STACK);
        let mut status = lumen_program_open(ctx);
        if status == OK { status = lumen_program_main(ctx); }
        for _ in 0..JOB_ROUNDS {
            let mut ran = 0;
            if status != OK && status != SUSPENDED { break; }
            status = lumen_v1_run_jobs(ctx, JOB_BATCH, ptr::from_mut(&mut ran));
            if ran == 0 { break; }
        }
        if status != OK {
            let mut message = [0; 512];
            let length = lumen_v1_module_status(ctx, message.as_mut_ptr(), message.len() as u32);
            if length == 0 {
                report("uncaught error");
            } else {
                write(1, message.as_ptr(), length.min(message.len() as u32 - 1));
            }
            report("\n");
            lumen_v1_take_error(ctx);
        }
        lumen_v1_context_close(ctx);
        match status {
            OK => 0,
            UNSUPPORTED => 77,
            _ => 1,
        }
    }
}
