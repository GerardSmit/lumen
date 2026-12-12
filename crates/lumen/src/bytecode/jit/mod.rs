//! The optimizing tier: hot loops of a bytecode [`Chunk`] compile to native code through
//! `lumen-codegen`, entered by on-stack replacement at the loop header and left — normally, on a
//! failed speculation, or on a throw — by returning an exit word to the interpreter, which
//! resumes at the exit's pc with the operand stack the native code materialized. The
//! interpreter is always the fallback: native code never needs to handle a case it did not
//! speculate on; it exits and lets `run_vm` run the op.
//!
//! # Contract (shared by [`build`], [`helpers`] and [`layout`])
//!
//! **Region.** A loop `[header, backedge]`: `header` is the target of the backward `Jump` at
//! `backedge`. The interpreter's operand stack is empty at `header` when the region is entered.
//! Every jump leaving `[header, backedge]` (and falling through past `backedge`) is a region
//! exit: native code writes back its state and returns `exit(pc, EXIT_RESUME)`.
//!
//! **Native signature.** `extern "C" fn(frame: *mut JitFrame) -> u64` — IR signature
//! `(PTR) -> I64`; [`PTR`] is the target's pointer type (I64, or I32 on wasm32 — where the
//! "native" code is a WebAssembly module sharing the engine's memory and function table). No traps, no stack-limit check: every failure is a returned exit word.
//!
//! **Exit word.** `(pc << 8) | kind`, see the `EXIT_*` constants. Before returning, native code
//! 1. writes every local it holds in SSA back to `slots` (a `Num` slot as tag 4 + f64 payload,
//!    a `Bool` slot as tag 3 + byte), and
//! 2. materializes the abstract operand stack into `frame.stack[0..depth]` and stores `depth` in
//!    `frame.exit_depth`. The interpreter then moves those values onto its own stack.
//!
//! **Values in memory.** A [`Value`] is 16 bytes, `repr(u8)`: tag byte at offset 0
//! (`TAG_*`), `Bool` byte at offset 1, `Num` f64 / pointer payload at offset 8.
//!
//! **Local kinds.** Chosen at compile time from the slot's value at OSR time ([`Kind`]):
//! `Num` and `Bool` locals live in SSA (IR variables, F64 / I32) and are guarded at region entry
//! (a mismatch returns `EXIT_ENTRY_FAIL` before anything happened); `Boxed` locals stay in
//! `slots` and are read and written through helpers (they may hold refcounted values).
//!
//! **Operand stack.** Abstract stack entry at depth `d` is either an unboxed SSA value (`Num`
//! F64, `Bool` I32) or `Boxed`: an owned `Value` living *in place* at `frame.stack[d]`. Invariant:
//! every `frame.stack[d]` that is not a live Boxed entry holds a trivially droppable value
//! (tag <= 4), so native code may overwrite it with plain stores; helpers that consume a Boxed
//! operand take it out (leaving `Undefined`). Materializing a Boxed entry is therefore free;
//! an unboxed one is stored (tag + payload) at `frame.stack[d]`.
//!
//! **Helpers** (`extern "C"`, see [`helpers`]) take the frame first and return a status:
//! `STATUS_OK`, or `STATUS_THROW` with the exception in `frame.exception` — native code then
//! materializes its state and returns `exit(pc_of_the_op, EXIT_THROW)`.
//!
//! **Handlers.** A region may push and pop `try` handlers of its own (`PushHandler` /
//! `PopHandler` strictly nested inside the loop; the set of region handlers live at each pc is
//! static). The interpreter's handler stack is never touched by native code:
//! - a throw under a region handler does not exit: native code drops the operand entries above
//!   the handler's depth, moves the exception onto the stack and continues at the catch pc (in
//!   the region, or through a resume exit at it when the pad lies outside, like a `for…of`
//!   body's `IterAbortL`);
//! - a resume exit under region handlers stores `1 + k` in `frame.exit_hset`, `k` indexing the
//!   region's handler sets (`Native::hsets`); the interpreter side then steps the ops one at a
//!   time with those handlers installed until the last one is popped (see `finish_handlers`),
//!   so the frame's handler stack is right again when its loop resumes.
//!
//! **External calls.** Import ids below [`EXT_BASE`] are helpers; `EXT_BASE + k` is the `k`-th
//! entry of the region's external addresses (`#[op(fast)]` entries called directly).

pub(crate) mod aot;
pub(super) mod build;
pub(super) mod helpers;
pub(super) mod layout;
mod mem;

use super::Chunk;
use crate::interpreter::{Env, Interp};
use crate::value::Value;

/// The frame native region code runs against. Offsets are part of the contract (`FRAME_*`).
///
/// On 64-bit hosts every 16-byte-aligned field holds a value whose first byte stays at most 4
/// on the returning path of a direct call (a tag of a taken exception, a budget of `1 << 12`,
/// an exit depth of 0 or 1, a handler-set index of 0, never-written padding), so a directly
/// called frame's header keeps the shadow stack's invariant (see [`Shadow`]) without clearing.
#[repr(C)]
pub(crate) struct JitFrame {
    /// The pending exception after a helper returned `STATUS_THROW`.
    pub exception: Value,
    /// Loop turns left before the next safepoint: native code decrements it at every backedge
    /// and calls `Helper::Safepoint` when it drops to zero or below (GC and interrupts, like the
    /// interpreter's amortized check at backward jumps). The helper resets it. (Read once at
    /// entry: native code counts in a variable.)
    pub budget: i64,
    /// The chunk's frame slots (`&mut [Value]`, `chunk.n_slots` long).
    pub slots: *mut Value,
    /// Live entries of `stack` at exit (written by native code).
    pub exit_depth: u64,
    /// `chunk.consts`.
    pub consts: *const Value,
    /// At a resume exit inside a `try` region the loop itself pushed: 1 + the index of the
    /// region's handler set in [`Native::hsets`] (0 = none). See `enter`.
    pub exit_hset: u64,
    /// The region's operand-stack area, `max_stack` Values, all `Undefined` on entry.
    pub stack: *mut Value,
    /// The running activation's engine call flags as a direct call site needs them (see
    /// `build::call`'s `entry_flags`): 1 + `Interp::strict` when they are canonical, else 0.
    /// Written by [`enter`] and by every direct call.
    pub canon: u64,
    pub interp: *mut Interp,
    /// Which entry of function code to take: 0 = pc 0, `k` = the `k`-th resume point after an
    /// `await` ([`Native::resumes`]). Written by [`enter`]; read only by code with resume
    /// points (async functions, which are never called directly).
    pub resume: u64,
    pub chunk: *const Chunk,
    pub pad2: u64,
    pub env: *const Env,
    pub pad3: u64,
    pub this_val: *const Value,
    pub pad4: u64,
    /// Out-parameters of `Helper::TaView`: the viewed bytes' address and element count.
    pub ta_data: *mut u8,
    pub pad5: u64,
    pub ta_len: usize,
    /// Keep the shadow pointer in the payload half of a trivially droppable word.
    pub pad6: u64,
    /// This interpreter's shadow stack, never a compilation thread's TLS address.
    pub shadow: *mut Shadow,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    use std::mem::offset_of as o;
    assert!(o!(JitFrame, exception) % 16 == 0);
    assert!(o!(JitFrame, budget) % 16 == 0 && SAFEPOINT_BUDGET & 0xff == 0);
    assert!(o!(JitFrame, exit_depth) % 16 == 0);
    assert!(o!(JitFrame, exit_hset) % 16 == 0);
    assert!(o!(JitFrame, canon) % 16 == 0 && o!(JitFrame, resume) % 16 == 0);
    assert!(o!(JitFrame, pad2) % 16 == 0 && o!(JitFrame, pad3) % 16 == 0);
    assert!(o!(JitFrame, pad4) % 16 == 0 && o!(JitFrame, pad5) % 16 == 0);
    assert!(o!(JitFrame, pad6) % 16 == 0 && o!(JitFrame, shadow) % 16 == 8);
    assert!(std::mem::size_of::<JitFrame>() == 176);
};

/// The lazy call record of a directly called frame (see `build::call` and [`sync_frames`]),
/// on the shadow stack right below the callee's frame. Both 16-byte-aligned words start with a
/// zero byte whatever they hold (see [`Shadow`]'s invariant), so the record needs no clearing
/// when the call returns.
#[repr(C)]
pub(crate) struct CallRec {
    /// `REC_*` bits (shifted left by 8: the low byte is always 0).
    pub flags: u32,
    /// The caller's call site (the record's `FnFrame::caller_site`).
    pub site: u32,
    /// The previous pending record (`Interp::jit_frames` before the call).
    pub link: usize,
    /// (32-bit hosts: keeps `pad` 16-byte aligned, as on 64-bit.)
    #[cfg(target_pointer_width = "32")]
    pub pad0: u32,
    /// Never written: its first byte (16-byte aligned) keeps whatever trivially droppable
    /// tag byte the shadow stack held.
    pub pad: u32,
    /// The caller's `Interp::cur_coro`.
    pub coro: u32,
    /// The callee's `Gc::as_ptr`.
    pub fn_ptr: usize,
    /// (32-bit hosts: keeps `pad2` 16-byte aligned.)
    #[cfg(target_pointer_width = "32")]
    pub pad1: u32,
    /// Never written (like `pad`).
    pub pad2: u32,
    #[cfg(target_pointer_width = "64")]
    pub pad3: u32,
    /// A callee with an activation layout: its owned activation environment for the call (the
    /// frame's `env` points here; dropped when the call returns). Unused otherwise.
    pub env: usize,
}

/// Shadow-stack bytes of a [`CallRec`].
pub(crate) const REC_BYTES: usize = 48;
const _: () = assert!(std::mem::size_of::<CallRec>() <= REC_BYTES);
pub(crate) const REC_FLAGS: i32 = std::mem::offset_of!(CallRec, flags) as i32;
pub(crate) const REC_LINK: i32 = std::mem::offset_of!(CallRec, link) as i32;
pub(crate) const REC_CORO: i32 = std::mem::offset_of!(CallRec, coro) as i32;
pub(crate) const REC_FN: i32 = std::mem::offset_of!(CallRec, fn_ptr) as i32;
pub(crate) const REC_ENV: i32 = std::mem::offset_of!(CallRec, env) as i32;
const _: () = assert!(std::mem::offset_of!(CallRec, pad2) == 32);
const _: () = assert!(REC_FLAGS == 0 && REC_CORO == 20 && std::mem::offset_of!(CallRec, site) == 4);

/// [`CallRec::flags`] bits (stored shifted left by 8).
pub(crate) const REC_STRICT: u32 = 1 << 8;
pub(crate) const REC_CONSTRUCT: u32 = 2 << 8;
/// The record was copied into `Interp::fn_frames` (the call pops it there when it returns).
pub(crate) const REC_SYNCED: u32 = 4 << 8;

// Offsets differ between 64-bit hosts and wasm32 (4-byte pointers), so they are computed.
pub(crate) const FRAME_SLOTS: i32 = std::mem::offset_of!(JitFrame, slots) as i32;
pub(crate) const FRAME_CONSTS: i32 = std::mem::offset_of!(JitFrame, consts) as i32;
pub(crate) const FRAME_STACK: i32 = std::mem::offset_of!(JitFrame, stack) as i32;
pub(crate) const FRAME_INTERP: i32 = std::mem::offset_of!(JitFrame, interp) as i32;
pub(crate) const FRAME_SHADOW: i32 = std::mem::offset_of!(JitFrame, shadow) as i32;
pub(crate) const FRAME_CHUNK: i32 = std::mem::offset_of!(JitFrame, chunk) as i32;
pub(crate) const FRAME_ENV: i32 = std::mem::offset_of!(JitFrame, env) as i32;
pub(crate) const FRAME_THIS: i32 = std::mem::offset_of!(JitFrame, this_val) as i32;
pub(crate) const FRAME_EXIT_DEPTH: i32 = std::mem::offset_of!(JitFrame, exit_depth) as i32;
pub(crate) const FRAME_EXCEPTION: i32 = std::mem::offset_of!(JitFrame, exception) as i32;
pub(crate) const FRAME_BUDGET: i32 = std::mem::offset_of!(JitFrame, budget) as i32;
pub(crate) const FRAME_EXIT_HSET: i32 = std::mem::offset_of!(JitFrame, exit_hset) as i32;
pub(crate) const FRAME_TA_DATA: i32 = std::mem::offset_of!(JitFrame, ta_data) as i32;
pub(crate) const FRAME_CANON: i32 = std::mem::offset_of!(JitFrame, canon) as i32;
pub(crate) const FRAME_RESUME: i32 = std::mem::offset_of!(JitFrame, resume) as i32;
pub(crate) const FRAME_TA_LEN: i32 = std::mem::offset_of!(JitFrame, ta_len) as i32;

/// The IR type of a pointer on this target: I64 on 64-bit hosts, I32 on wasm32. Every address
/// (the frame parameter, loaded pointers, helper pointer arguments) uses it.
#[cfg(target_pointer_width = "64")]
pub(crate) const PTR: lumen_codegen::Type = lumen_codegen::Type::I64;
#[cfg(target_pointer_width = "32")]
pub(crate) const PTR: lumen_codegen::Type = lumen_codegen::Type::I32;
/// A handle payload loaded zero-extended to I64 (on 32-bit hosts bytes 12..16 of a handle
/// `Value` are padding; see `Value`).
#[cfg(target_pointer_width = "64")]
pub(crate) const HANDLE_AS_I64: lumen_codegen::MemKind = lumen_codegen::MemKind::I64;
#[cfg(target_pointer_width = "32")]
pub(crate) const HANDLE_AS_I64: lumen_codegen::MemKind = lumen_codegen::MemKind::I64U32;
/// The memory access loading or storing a pointer.
#[cfg(target_pointer_width = "64")]
pub(crate) const PTR_MEM: lumen_codegen::MemKind = lumen_codegen::MemKind::I64;
#[cfg(target_pointer_width = "32")]
pub(crate) const PTR_MEM: lumen_codegen::MemKind = lumen_codegen::MemKind::I32;
/// The budget [`JitFrame::budget`] is (re)set to.
pub(crate) const SAFEPOINT_BUDGET: i64 = 1 << 12;

/// The budget to start a frame with and to reset it to: shorter while the CPU profiler runs, so
/// its samples are polled at loop turns often enough.
#[inline(always)]
pub(crate) fn safepoint_budget() -> i64 {
    if crate::cpuprof::enabled() {
        crate::cpuprof::JIT_BUDGET
    } else {
        SAFEPOINT_BUDGET
    }
}

const _: () = assert!(std::mem::size_of::<Value>() == VALUE_SIZE as usize);

/// `size_of::<Value>()`.
pub(crate) const VALUE_SIZE: i32 = lumen_vm::value::VALUE_LAYOUT.size as i32;
/// Offset of the `Bool` byte in a `Value`: byte 1 under 64-bit hosts' `repr(u8)`, the payload
/// byte under 32-bit hosts' `repr(C, u8)` (see `Value`).
pub(crate) const VALUE_BOOL: i32 = lumen_vm::value::VALUE_LAYOUT.bool_offset as i32;
/// Offset of the f64 / pointer payload in a `Value`.
pub(crate) const VALUE_PAYLOAD: i32 = lumen_vm::value::VALUE_LAYOUT.payload_offset as i32;
const _: () = assert!(
    VALUE_SIZE == 16
        && VALUE_PAYLOAD == 8
        && lumen_vm::value::VALUE_LAYOUT.tag_offset == 0
        && VALUE_BOOL == if cfg!(target_pointer_width = "64") { 1 } else { 8 }
);

pub(crate) const TAG_UNDEFINED: u8 = 0;
pub(crate) const TAG_EMPTY: u8 = 1;
pub(crate) const TAG_NULL: u8 = 2;
pub(crate) const TAG_BOOL: u8 = 3;
pub(crate) const TAG_NUM: u8 = 4;
pub(crate) const TAG_BIGINT: u8 = 5;
pub(crate) const TAG_STR: u8 = 6;
pub(crate) const TAG_SYM: u8 = 7;
pub(crate) const TAG_OBJ: u8 = 8;

/// Resume the interpreter at the exit pc with the materialized stack.
pub(crate) const EXIT_RESUME: u64 = 0;
/// Throw `frame.exception` at the exit pc (after pushing the materialized stack).
pub(crate) const EXIT_THROW: u64 = 1;
/// Return `frame.stack[0]` from the function (`exit_depth == 1`).
pub(crate) const EXIT_RETURN: u64 = 2;
/// An entry guard failed; nothing ran. The interpreter continues at the header.
pub(crate) const EXIT_ENTRY_FAIL: u64 = 3;

pub(crate) const fn exit(pc: usize, kind: u64) -> u64 {
    ((pc as u64) << 8) | kind
}

pub(crate) const STATUS_OK: u32 = 0;
pub(crate) const STATUS_THROW: u32 = 1;

/// How a local (or an operand-stack entry) is represented in native code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Exact signed I32 Number, excluding negative zero.
    Int32,
    /// Unboxed F64 in SSA.
    Num,
    /// Unboxed I32 0/1 in SSA.
    Bool,
    /// An owned `Value` in memory (a slot, or `frame.stack[d]`).
    Boxed,
}

impl Kind {
    pub(crate) fn is_num(self) -> bool {
        matches!(self, Self::Int32 | Self::Num)
    }

    pub(crate) fn accepts(self, v: &Value) -> bool {
        match (self, v) {
            (Self::Int32, Value::Num(n)) => Self::int32(*n).is_some(),
            _ => Self::of(v) == self,
        }
    }

    pub(crate) fn int32(n: f64) -> Option<i32> {
        let i = n as i32;
        (n == i as f64 && n.to_bits() != (-0.0f64).to_bits()).then_some(i)
    }

    fn wider(self) -> Widen {
        if self == Self::Int32 {
            Widen::Number
        } else {
            Widen::Boxed
        }
    }

    pub(crate) fn of(v: &Value) -> Kind {
        match v {
            Value::Num(_) => Kind::Num,
            Value::Bool(_) => Kind::Bool,
            _ => Kind::Boxed,
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Widen {
    #[default]
    None,
    Number,
    Boxed,
}

pub(crate) type NativeFn = unsafe extern "C" fn(*mut JitFrame) -> u64;

/// The first import id that names an external address rather than a helper.
pub(crate) const EXT_BASE: u32 = 1 << 16;
/// The import id of the function being compiled itself (a direct recursive call; native
/// targets only, see `build::call`).
pub(crate) const SELF_ID: u32 = EXT_BASE - 1;

// ---- the interpreter side: hotness, compilation cache, entry and exit ----------------------

use super::VmStep;
use crate::interpreter::Abrupt;
use std::cell::{Cell, RefCell};

/// Backward jumps a chunk takes between looks at its loops (a power of two).
const TICK_MASK: u32 = (1 << 10) - 1;
/// Entry-guard failures (a local changed kind) before a loop is recompiled for the new kinds.
const MAX_ENTRY_FAILS: u32 = 16;
/// Compilations a loop gets before it stays interpreted.
const MAX_COMPILES: u32 = 3;
/// Backedges per call below which a hot loop leaves its function to the whole-function tier.
const FEW_TRIPS: u32 = 8;
/// Calls between looks at compiling a whole function (a power of two).
const CALL_MASK: u32 = (1 << 10) - 1;
/// Calls per bytecode op a function makes before its first compile. Compiling costs tens of
/// microseconds per op (inlined callees included) while interpreting one costs tens of
/// nanoseconds: a large function, which runs only part of its ops per call, needs proportionally
/// more calls before the compile pays for itself. Functions of up to `1024 / FN_CALLS_PER_OP`
/// ops keep the plain `CALL_MASK + 1` threshold.
const FN_CALLS_PER_OP: u32 = 16;
/// Resume exits at one pc of function code before its speculation there is widened (the
/// function recompiles with the slots involved kept in memory).
const DEOPT_LIMIT: u32 = 32;
/// Eviction rounds after a failed executable allocation (each frees twice the bytes asked).
const EVICT_ROUNDS: usize = 3;
/// Retries of a compile that found no executable memory back off by this many calls (or loop
/// ticks), doubling per failure up to `1 << STARVED_MAX_SHIFT` times.
const STARVED_BACKOFF: u32 = 1 << 10;
const STARVED_MAX_SHIFT: u32 = 6;

/// Function-tier states ([`ChunkJit::fstate`]).
const FS_COLD: u8 = 0;
/// Native code exists: every entry runs it.
const FS_CODE: u8 = 1;
/// Compile at the next entry (after a widening).
const FS_PENDING: u8 = 2;
/// Never compile (unsupported, or out of compiles).
const FS_DEAD: u8 = 3;
/// A background compile of the function is in flight ([`FuncState::pending`]): entries only poll
/// it and keep interpreting.
const FS_COMPILING: u8 = 4;
/// Calls between looks at whether a background compile finished (a power of two).
const POLL_MASK: u32 = (1 << 6) - 1;

/// Whether a compile that found no executable memory still waits, given `starved` (see
/// [`FuncState::starved`]): until its retry count `at`, or the earlier `soon` once memory was
/// freed since (`freed` is the [`lumen_os::jitmem::exec_freed_generation`] it failed at).
fn starved_waits(now: u32, (soon, at, freed): (u32, u32, u64)) -> bool {
    let before = |t: u32| (now.wrapping_sub(t) as i32) < 0;
    before(at) && (before(soon) || lumen_os::jitmem::exec_freed_generation() == freed)
}

fn starved_until(now: u32, failures: u32, unit: u32) -> (u32, u32, u64) {
    let wait = unit << (failures - 1).min(STARVED_MAX_SHIFT);
    (
        now.wrapping_add(unit / 8),
        now.wrapping_add(wait),
        lumen_os::jitmem::exec_freed_generation(),
    )
}

/// Per-chunk tier state, stored in [`Chunk`].
#[derive(Default)]
pub(crate) struct ChunkJit {
    ticks: Cell<u32>,
    /// Whether any loop has native code: backward jumps then look the loop up every time.
    has_code: Cell<bool>,
    loops: RefCell<Vec<LoopState>>,
    /// Function entries (the whole-function tier's hotness counter).
    calls: Cell<u32>,
    /// `FS_*`.
    fstate: Cell<u8>,
    /// Bumped whenever native code of this chunk is discarded or its tiers are reset: a
    /// background compile built before that is dropped instead of installed.
    generation: Cell<u32>,
    func: RefCell<FuncState>,
    /// The direct-call view of the function code (see `build::call`), read by native callers:
    /// the entry address (0 = no code), the frame's shadow-stack size in bytes, and the
    /// [`Native`] (a raw `Rc` pointer, kept alive by `func`).
    dentry: Cell<usize>,
    dsize: Cell<usize>,
    dcode: Cell<usize>,
    /// What compiles learned about sites whose receiver only a compile that sees it can
    /// resolve (a loop compiled while the locals hold it), by op pc, for later compiles (the
    /// whole-function tier compiles at entry, before the locals are set). Every use is guarded
    /// at run time, so a stale entry only costs a miss. See `build::call`.
    site_fb: RefCell<Vec<(usize, Box<dyn std::any::Any>)>>,
    /// Call sites not to inline (pc, and the callee chunk's address it holds for, or 0 for
    /// any callee): kept apart from `site_fb`, whose capacity would drop them.
    no_inline: RefCell<Vec<(usize, usize)>>,
    /// The [`EngineJit::epoch`] when native code of this chunk last ran (or compiled), and the
    /// id of the engine that owns that code: what eviction orders and filters by.
    used: Cell<u64>,
    owner: Cell<u64>,
}

/// Per-engine state of JIT code eviction (see [`evict_lru`]).
pub(crate) struct EngineJit {
    id: u64,
    /// Bumped by every native entry.
    epoch: Cell<u64>,
    /// Nonzero while native call sequences hold entry addresses across Rust code that may
    /// reach a safe point: nothing is released then.
    pin: Cell<u32>,
    trim_seen: Cell<u64>,
    /// The epoch at this engine's last trim: code not run since is cold.
    trim_stamp: Cell<u64>,
}

impl Default for EngineJit {
    fn default() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        EngineJit {
            id: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            epoch: Cell::new(0),
            pin: Cell::new(0),
            trim_seen: Cell::new(lumen_os::jitmem::exec_trim_generation()),
            trim_stamp: Cell::new(0),
        }
    }
}

pub(crate) struct Pin(*const Cell<u32>);

impl Drop for Pin {
    fn drop(&mut self) {
        // SAFETY: the engine outlives every call it makes, and its fields never move apart.
        let pin = unsafe { &*self.0 };
        pin.set(pin.get() - 1);
    }
}

/// Hold off eviction while Rust code runs between a native caller's read of a callee's entry
/// address and the call.
pub(crate) fn pin(i: &Interp) -> Pin {
    i.jit_evict.pin.set(i.jit_evict.pin.get() + 1);
    Pin(&i.jit_evict.pin)
}

impl ChunkJit {
    fn invalidate(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
    }

    /// The feedback of type `T` recorded for the site at `pc`.
    pub(crate) fn fb_get<T: Clone + 'static>(&self, pc: usize) -> Option<T> {
        let v = self.site_fb.borrow();
        v.iter()
            .find(|(q, _)| *q == pc)
            .and_then(|(_, b)| b.downcast_ref::<T>().cloned())
    }

    /// Whether the call site at `pc` is not to inline the callee whose chunk is at `callee`.
    pub(crate) fn no_inline(&self, pc: usize, callee: usize) -> bool {
        self.no_inline
            .borrow()
            .iter()
            .any(|&(q, c)| q == pc && (c == 0 || c == callee))
    }

    /// Never inline at the call site at `pc`.
    pub(crate) fn set_no_inline(&self, pc: usize) {
        self.set_no_inline_for(pc, 0);
    }

    /// Do not inline the callee whose chunk is at `callee` at the call site at `pc`.
    pub(crate) fn set_no_inline_for(&self, pc: usize, callee: usize) {
        if !self.no_inline(pc, callee) {
            self.no_inline.borrow_mut().push((pc, callee));
        }
    }

    /// Record feedback `v` for the site at `pc` (replacing any).
    pub(crate) fn fb_put<T: 'static>(&self, pc: usize, v: T) {
        let mut f = self.site_fb.borrow_mut();
        f.retain(|(q, b)| *q != pc || !b.is::<T>());
        if f.len() < 256 {
            f.push((pc, Box::new(v)));
        }
    }

    fn set_direct(&self, chunk: &Chunk, n: Option<&std::rc::Rc<Native>>) {
        match n {
            Some(n) => {
                self.dsize.set(frame_bytes(chunk.n_slots, n.max_stack));
                self.dcode.set(std::rc::Rc::as_ptr(n) as usize);
                self.dentry.set(n.entry as usize);
            }
            None => self.set_direct_none(),
        }
    }

    fn set_direct_none(&self) {
        self.dentry.set(0);
        self.dsize.set(0);
        self.dcode.set(0);
    }
}

std::thread_local! {
    static CODE_CACHE: RefCell<Vec<std::rc::Weak<Chunk>>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn track_chunk(chunk: std::rc::Rc<Chunk>) -> std::rc::Rc<Chunk> {
    CODE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() % 256 == 255 {
            cache.retain(|chunk| chunk.strong_count() != 0);
        }
        cache.push(std::rc::Rc::downgrade(&chunk));
    });
    chunk
}

/// Drop the registry's dead entries: a dead `Weak` still pins its chunk's whole allocation.
pub(crate) fn prune_dead_chunks() {
    CODE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.retain(|chunk| chunk.strong_count() != 0);
        cache.shrink_to_fit();
    });
}

/// Release this driver's native code at an embedder-controlled idle boundary.
///
/// # Safety
/// All engines on this thread must be idle, with no executing or suspended native
/// frames, borrowed chunks, or retained raw entry pointers. Other drivers own
/// separate caches and are unaffected. Bytecode and language state stay live.
pub unsafe fn evict_quiescent_code() -> usize {
    CODE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let chunks: Vec<_> = cache.iter().filter_map(std::rc::Weak::upgrade).collect();
        cache.retain(|chunk| chunk.strong_count() != 0);
        // Revoke every direct-call entry before releasing any dependent code.
        for chunk in &chunks {
            chunk.jit.set_direct_none();
        }
        let mut evicted = 0;
        for chunk in chunks {
            let jit = &chunk.jit;
            let mut fs = jit.func.borrow_mut();
            evicted += usize::from(fs.code.is_some()) + fs.retired.len();
            *fs = FuncState::default();
            let mut loops = jit.loops.borrow_mut();
            evicted += loops.iter().filter(|state| state.code.is_some()).count();
            loops.clear();
            jit.has_code.set(false);
            jit.fstate.set(FS_COLD);
            jit.ticks.set(0);
            jit.calls.set(0);
        }
        evicted
    })
}

/// Release this engine's least recently run native code until `want` bytes are freed (0: all of
/// it), skipping code that is executing or suspended: a chunk with a direct-call frame on the
/// shadow stack, or with a native entry some Rust frame still holds. With `cold_since`, only
/// code not run since that epoch goes. Returns the bytes freed.
fn evict_lru(i: &Interp, want: usize, cold_since: Option<u64>) -> usize {
    let state = &i.jit_evict;
    if state.pin.get() != 0 {
        return 0;
    }
    if cold_since.is_none() {
        state
            .trim_seen
            .set(lumen_os::jitmem::exec_trim_generation());
    }
    let mut live = Vec::new();
    let mut rec = i.jit_frames as *const CallRec;
    // SAFETY: see `pending_recs`; every linked record has its frame header right after it.
    unsafe {
        while !rec.is_null() {
            live.push((*((rec as usize + REC_BYTES) as *const JitFrame)).chunk as usize);
            rec = (*rec).link as *const CallRec;
        }
    }
    let mut chunks: Vec<std::rc::Rc<Chunk>> = CODE_CACHE.with(|cache| match cache.try_borrow() {
        Ok(cache) => cache
            .iter()
            .filter_map(std::rc::Weak::upgrade)
            .filter(|c| {
                c.jit.owner.get() == state.id && cold_since.is_none_or(|t| c.jit.used.get() <= t)
            })
            .collect(),
        Err(_) => Vec::new(),
    });
    chunks.sort_by_key(|c| c.jit.used.get());
    let mut released = Vec::new();
    let mut freed = 0;
    for chunk in &chunks {
        if live.contains(&(std::rc::Rc::as_ptr(chunk) as usize)) {
            continue;
        }
        let Some(natives) = take_code(chunk) else {
            continue;
        };
        freed += natives.iter().map(|n| n.code_len).sum::<usize>();
        released.extend(natives);
        if want != 0 && freed >= want {
            break;
        }
    }
    if released.is_empty() {
        return 0;
    }
    let mut stats = i.jit_stats.get();
    stats.evictions += released.len() as u64;
    stats.evicted_bytes += freed;
    i.jit_stats.set(stats);
    drop(released);
    freed
}

/// Detach every native unit of `chunk`, and reset its tiers to cold with their compile budgets
/// refunded. `None` when it has none, is being compiled, or one is entered right now.
fn take_code(chunk: &Chunk) -> Option<Vec<std::rc::Rc<Native>>> {
    let jit = &chunk.jit;
    let (Ok(mut fs), Ok(mut loops)) = (jit.func.try_borrow_mut(), jit.loops.try_borrow_mut())
    else {
        return None;
    };
    let busy = |n: &std::rc::Rc<Native>| std::rc::Rc::strong_count(n) > 1;
    if fs.code.iter().chain(fs.retired.iter()).any(busy)
        || loops.iter().filter_map(|l| l.code.as_ref()).any(busy)
    {
        return None;
    }
    let mut out: Vec<_> = fs.code.take().into_iter().collect();
    out.append(&mut fs.retired);
    if !out.is_empty() {
        jit.invalidate();
        jit.set_direct_none();
        fs.compiles = 0;
        fs.entry_fails = 0;
        fs.deopts.clear();
        fs.starved = None;
        fs.starved_count = 0;
        jit.calls.set(0);
        if fs.pending.is_none() {
            jit.fstate.set(FS_COLD);
        }
    }
    for l in loops.iter_mut() {
        if let Some(code) = l.code.take() {
            jit.invalidate();
            out.push(code);
            l.compiles = l.compiles.saturating_sub(1);
            l.entry_fails = 0;
            l.starved = None;
            l.starved_count = 0;
        }
    }
    jit.has_code.set(false);
    (!out.is_empty()).then_some(out)
}

/// The safe-point check of [`lumen_os::jitmem::request_exec_trim`] (and of failed executable
/// allocations anywhere): when the pressure generation moved, release the code this engine has
/// not run since its previous trim.
#[inline(always)]
pub(crate) fn trim_check(i: &Interp) {
    if lumen_os::jitmem::exec_trim_generation() != i.jit_evict.trim_seen.get() {
        trim_slow(i);
    }
}

#[cold]
#[inline(never)]
fn trim_slow(i: &Interp) {
    if i.jit_evict.pin.get() != 0 {
        return;
    }
    i.jit_evict
        .trim_seen
        .set(lumen_os::jitmem::exec_trim_generation());
    evict_lru(i, 0, Some(i.jit_evict.trim_stamp.get()));
    i.jit_evict.trim_stamp.set(i.jit_evict.epoch.get());
}

/// Byte offsets of [`ChunkJit`]'s direct-call view inside a [`Chunk`].
pub(crate) const CHUNK_DENTRY: usize =
    std::mem::offset_of!(Chunk, jit) + std::mem::offset_of!(ChunkJit, dentry);
pub(crate) const CHUNK_DSIZE: usize =
    std::mem::offset_of!(Chunk, jit) + std::mem::offset_of!(ChunkJit, dsize);

/// The [`JitFrame`] header of a directly called frame on the shadow stack, rounded so the
/// slots after it are 16-byte aligned.
pub(crate) const FRAME_HDR: usize = (std::mem::size_of::<JitFrame>() + 15) & !15;

/// Shadow-stack bytes of a directly called frame: call record, header, slots, operand-stack
/// area.
pub(crate) fn frame_bytes(n_slots: usize, max_stack: usize) -> usize {
    REC_BYTES + FRAME_HDR + (n_slots + max_stack.max(1)) * VALUE_SIZE as usize
}

/// The per-interpreter shadow stack directly called function code runs its frames on (see
/// `build::call`). `top` / `end` are read and bumped by native code; a caller restores `top`
/// when its callee returns, so the stack is always exactly the live direct frames.
///
/// Invariant: every 16-byte-aligned position at or above `top` starts with a byte `<= 4` (a
/// trivially droppable `Value` tag), so a new frame's operand-stack area needs no clearing:
/// the buffer starts zeroed, slots are dropped (or left trivially droppable) when a frame
/// ends, and the caller zeroes the aligned header words it wrote.
#[repr(C)]
pub(crate) struct Shadow {
    pub top: usize,
    pub end: usize,
    _storage: ShadowStorage,
}

enum ShadowStorage {
    Pages(lumen_os::jitmem::DataMemory),
    Heap(Box<[u128]>),
}

pub(crate) const SHADOW_TOP: i32 = std::mem::offset_of!(Shadow, top) as i32;
pub(crate) const SHADOW_END: i32 = std::mem::offset_of!(Shadow, end) as i32;

/// Shadow-stack bytes per interpreter. A call that would pass the end takes the generic (slow) call
/// path, so this bounds only how deep JIT-to-JIT calls stay direct. On Windows the buffer is
/// committed from the start (private bytes, though not working set), so it is kept smaller
/// there; elsewhere untouched pages cost nothing.
#[cfg(target_os = "none")]
const SHADOW_BYTES: usize = 64 << 10;
#[cfg(all(target_pointer_width = "64", not(windows), not(target_os = "none")))]
const SHADOW_BYTES: usize = 4 << 20;
#[cfg(all(target_pointer_width = "64", windows, not(target_os = "none")))]
const SHADOW_BYTES: usize = 1 << 20;
#[cfg(all(target_pointer_width = "32", not(target_os = "none")))]
const SHADOW_BYTES: usize = 1 << 20;

/// Engine-owned storage follows its active frame across exclusive coroutine handoffs.
/// Code must not embed a TLS address: that thread can serve another engine concurrently
/// while a previously compiled chunk executes elsewhere.
pub(crate) fn shadow(i: &mut Interp) -> *mut Shadow {
    i.jit_shadow
        .get_or_insert_with(|| new_shadow(SHADOW_BYTES))
        .as_mut() as *mut Shadow
}

fn new_shadow(bytes: usize) -> Box<Shadow> {
    let storage = match lumen_os::jitmem::DataMemory::new(bytes) {
        Some(memory) => ShadowStorage::Pages(memory),
        None => ShadowStorage::Heap(vec![0u128; bytes / 16].into_boxed_slice()),
    };
    let base = match &storage {
        ShadowStorage::Pages(memory) => memory.as_ptr() as usize,
        ShadowStorage::Heap(memory) => memory.as_ptr() as usize,
    };
    Box::new(Shadow {
        top: base,
        end: base + bytes,
        _storage: storage,
    })
}

// These assert native code was compiled: only on targets with a JIT backend (as
// `jit_enabled` decides).
#[cfg(all(test, target_arch = "arm"))]
mod arm32_tests;
#[cfg(all(test, any(target_arch = "x86_64", all(target_arch = "aarch64", not(target_os = "ios")), all(target_arch = "arm", any(target_os = "linux", target_os = "android")))))]
mod background_tests;
#[cfg(all(test, any(target_arch = "x86_64", all(target_arch = "aarch64", not(target_os = "ios")), all(target_arch = "arm", any(target_os = "linux", target_os = "android")))))]
mod evict_tests;
#[cfg(all(test, any(target_arch = "x86_64", all(target_arch = "aarch64", not(target_os = "ios")), all(target_arch = "arm", any(target_os = "linux", target_os = "android")))))]
mod inline_elem_tests;
#[cfg(all(test, any(target_arch = "x86_64", all(target_arch = "aarch64", not(target_os = "ios")), all(target_arch = "arm", any(target_os = "linux", target_os = "android")))))]
mod inline_general_tests;
#[cfg(all(test, any(target_arch = "x86_64", all(target_arch = "aarch64", not(target_os = "ios")), all(target_arch = "arm", any(target_os = "linux", target_os = "android")))))]
mod int32_tests;
#[cfg(all(test, any(target_arch = "x86_64", all(target_arch = "aarch64", not(target_os = "ios")), all(target_arch = "arm", any(target_os = "linux", target_os = "android")))))]
mod intrinsic_guard_tests;
#[cfg(test)]
mod leak_tests;
#[cfg(all(test, any(target_arch = "x86_64", all(target_arch = "aarch64", not(target_os = "ios")), all(target_arch = "arm", any(target_os = "linux", target_os = "android")))))]
mod new_tests;
#[cfg(test)]
mod shadow_tests;
#[cfg(all(test, any(target_arch = "x86_64", all(target_arch = "aarch64", not(target_os = "ios")), all(target_arch = "arm", any(target_os = "linux", target_os = "android")))))]
mod str_key_tests;
#[cfg(all(test, any(target_arch = "x86_64", all(target_arch = "aarch64", not(target_os = "ios")), all(target_arch = "arm", any(target_os = "linux", target_os = "android")))))]
mod str_static_tests;
#[cfg(all(test, any(target_arch = "x86_64", all(target_arch = "aarch64", not(target_os = "ios")), all(target_arch = "arm", any(target_os = "linux", target_os = "android")))))]
mod switch_tests;
#[cfg(all(test, any(target_arch = "x86_64", all(target_arch = "aarch64", not(target_os = "ios")), all(target_arch = "arm", any(target_os = "linux", target_os = "android")))))]
mod ta_key_tests;
#[cfg(all(test, any(target_arch = "x86_64", all(target_arch = "aarch64", not(target_os = "ios")), all(target_arch = "arm", any(target_os = "linux", target_os = "android")))))]
mod ta_store_tests;
#[cfg(all(test, any(target_arch = "x86_64", all(target_arch = "aarch64", not(target_os = "ios")), all(target_arch = "arm", any(target_os = "linux", target_os = "android")))))]
mod version_tests;

/// A direct call site's callee cache (see `build::call`): the callee last seen there — its
/// payload word, `fn_frames` identity and the address of the environment it closes over (inside
/// its callable record) — for the code's chunk `chunk`. `pin` keeps that callee alive so its
/// address cannot be reused by another object while cached. Rebound by `Helper::SiteRebind`
/// to any other function object with the same code (another closure of the same function).
#[repr(C)]
pub(crate) struct SiteCell {
    pub word: usize,
    pub fn_ptr: usize,
    pub env: usize,
    pub chunk: usize,
    pub pin: Value,
}

pub(crate) const CELL_WORD: i32 = std::mem::offset_of!(SiteCell, word) as i32;
pub(crate) const CELL_FN: i32 = std::mem::offset_of!(SiteCell, fn_ptr) as i32;
pub(crate) const CELL_ENV: i32 = std::mem::offset_of!(SiteCell, env) as i32;

/// The payload word of `v` as a `Value` stores it.
pub(crate) fn value_word(v: &Value) -> usize {
    // SAFETY: a `Value` is `VALUE_SIZE` bytes with its payload at `VALUE_PAYLOAD`.
    unsafe {
        *(v as *const Value as *const u8)
            .add(VALUE_PAYLOAD as usize)
            .cast::<usize>()
    }
}

/// The address of the environment user function `v` closes over (stable while `v` lives), and
/// its `Gc::as_ptr` identity.
pub(crate) fn callee_env_addr(v: &Value) -> Option<(usize, usize)> {
    let Value::Obj(o) = v else { return None };
    let b = o.try_borrow().ok()?;
    let crate::value::Callable::User(u) = &b.call else {
        return None;
    };
    Some((
        &u.env as *const Env as usize,
        crate::value::Gc::as_ptr(o) as usize,
    ))
}

/// The code `entry` of `chunk`'s function tier (current or retired), for a direct call's exit.
fn find_native(chunk: &Chunk, entry: usize) -> Option<std::rc::Rc<Native>> {
    let fs = chunk.jit.func.borrow();
    fs.code
        .iter()
        .chain(fs.retired.iter())
        .find(|n| n.entry as usize == entry)
        .cloned()
}

/// The whole-function tier of one chunk: native code entered at pc 0 by [`on_entry`].
#[derive(Default)]
struct FuncState {
    code: Option<std::rc::Rc<Native>>,
    compiles: u32,
    entry_fails: u32,
    /// Slots kept Boxed on the next compile (their speculated kind failed).
    widen: Vec<Widen>,
    /// A local speculated `Num` from its writes alone (see `build::fn_kinds`) was widened:
    /// later compiles guess only from arithmetic.
    guess_failed: bool,
    /// Locals seen holding a non-Number, non-`undefined` value when a loop of the chunk compiled
    /// (not guessed `Num` by the function tier, see `build::fn_kinds`).
    not_num: Vec<bool>,
    /// Resume exits per pc since the last compile, `(pc, count)`.
    deopts: Vec<(u32, u32)>,
    /// Retired code (see [`retire_fn`]).
    retired: Vec<std::rc::Rc<Native>>,
    /// A compile found no executable memory: see [`starved_waits`]. Entries stay interpreted
    /// until the backoff (in calls) passes or memory is freed.
    starved: Option<(u32, u32, u64)>,
    starved_count: u32,
    /// The background compile in flight while the state is [`FS_COMPILING`].
    pending: Option<Pending>,
}

struct LoopState {
    header: u32,
    backedge: u32,
    code: Option<std::rc::Rc<Native>>,
    compiles: u32,
    entry_fails: u32,
    /// Slots kept Boxed on the next compile: they failed the entry guards (a recursive function
    /// entering its loop with locals of another kind than the compile saw mid-loop).
    widen: Vec<Widen>,
    /// Resume exits per pc of the current code (see [`loop_deopt`]).
    deopts: Vec<(u32, u32)>,
    /// `Num` slots that failed the entry guards holding `undefined` (a local the body assigns,
    /// unset on a new call's first entry): the next compile accepts either at entry.
    undef_ok: Vec<bool>,
    /// As [`FuncState::starved`], in backedge ticks.
    starved: Option<(u32, u32, u64)>,
    starved_count: u32,
    /// The background compile of this loop in flight.
    pending: Option<Pending>,
    /// Backedges of this loop since it last looked for a compile. Nested loops share the chunk's
    /// tick counter, so its boundary can land on the same backedge every time.
    trips: u32,
}

struct Native {
    code_name: String,
    code_len: usize,
    /// Keeps the code alive (executable memory on native hosts; nothing on wasm32, where the
    /// instantiated module lives in the engine's function table).
    _keep: Box<dyn std::any::Any>,
    entry: NativeFn,
    max_stack: usize,
    /// Region handler sets `(catch_pc, stack_depth)`, outermost first (see `exit_hset`).
    hsets: Vec<Vec<(usize, usize)>>,
    /// Values whose identity the code compares against (callees of direct fast calls): held so
    /// their addresses cannot be reused by another object while the code lives.
    _pins: Vec<Value>,
    /// Heap cells whose addresses the code embeds (pinned callee `Value`s and environments of
    /// direct call sites, see `build::call`).
    _boxes: Vec<Box<dyn std::any::Any>>,
    /// The representation of each slot the code was compiled for (entry guards).
    kinds: Vec<Kind>,
    /// Start pcs of call sites guarded at every call (see [`build::Built::guarded`]).
    guarded: Vec<usize>,
    /// Resume points `(pc, operand-stack depth)` of function code: the op after each `await`,
    /// entered with `frame.resume` = 1 + the index (see [`on_resume`]).
    resumes: Vec<(usize, usize)>,
    /// See [`build::Built::num_exits`].
    num_exits: Vec<usize>,
}

impl Drop for Native {
    fn drop(&mut self) {
        if self.code_len != 0 {
            crate::jit_code_event(crate::JitCodeEvent {
                name: &self.code_name,
                start: self.entry as usize,
                length: self.code_len,
                loaded: false,
            });
        }
    }
}

fn log_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LUMEN_TIER_LOG").is_some())
}

/// `LUMEN_JIT_DUMP`: print each compiled unit's optimized IR (debugging).
fn dump_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LUMEN_JIT_DUMP").is_some())
}

fn dump_ops(chunk: &Chunk) {
    if dump_enabled() {
        for (pc, op) in chunk.ops.iter().enumerate() {
            eprintln!("  {pc:4} {op:?}");
        }
    }
}

fn eager(i: &Interp) -> bool {
    if i.jit_mode == crate::JitMode::Eager {
        return true;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LUMEN_JIT_EAGER").is_some())
}

fn jit_enabled(i: &Interp) -> bool {
    if i.jit_mode == crate::JitMode::Disabled {
        return false;
    }
    if cfg!(target_os = "none") {
        return cfg!(any(target_arch = "aarch64", target_arch = "x86_64"))
            && lumen_os::jitmem::native_backend_available();
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let target = cfg!(target_arch = "x86_64")
            || cfg!(all(target_arch = "aarch64", not(target_os = "ios")))
            // The ARM32 backend (ARMv6 or ARMv7) checks hard-float itself.
            || cfg!(target_arch = "arm")
            || (cfg!(target_arch = "wasm32") && crate::WASM_JIT_HOST.get().is_some());
        // wasm32 has no process environment worth reading (`var_os` is always `None` there).
        target && std::env::var_os("LUMEN_NO_JIT").is_none()
    })
}

/// How a compile attempt ended on the engine thread.
enum Outcome {
    Done(Native),
    /// Built and handed to the background thread; settled by [`install_pending`].
    Queued(Pending),
}

/// Whether compiles go to the background thread: `Engine::set_jit_background` or
/// `LUMEN_JIT_BACKGROUND=1`, never under eager mode, and only where the thread exists.
fn background(i: &Interp) -> bool {
    if eager(i) {
        return false;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let env = *ON.get_or_init(|| std::env::var_os("LUMEN_JIT_BACKGROUND").is_some_and(|v| v != "0"));
    (i.jit_background || env) && worker::available()
}

/// Compile `[header, backedge]` against the current slot kinds.
fn compile(
    i: &Interp,
    env: &Env,
    chunk: &Chunk,
    header: usize,
    backedge: usize,
    slots: &[Value],
    widen: &[Widen],
    undef_ok: &[bool],
    this_val: &Value,
) -> Result<Outcome, String> {
    let _phase = crate::cpuprof::phase(crate::cpuprof::Phase::JitCompile);
    let _mem = crate::memstats::enter(crate::memstats::Cat::Jit);
    dump_ops(chunk);
    if stats_enabled() {
        eprintln!(
            "[jit-stats] loop [{header}, {backedge}] of {} ops",
            chunk.ops.len()
        );
    }
    let started = std::time::Instant::now();
    let t = stats_start();
    let built = match build::build(
        i, env, chunk, header, backedge, slots, widen, undef_ok, this_val,
    ) {
        Ok(built) if background(i) => {
            let pending = queue(i, chunk, built, "loop", header, backedge, started.elapsed());
            return Ok(Outcome::Queued(pending));
        }
        built => built,
    };
    let r = built.and_then(|built| {
        finish(built, header, backedge, i.jit_alignment, &mut |want| {
            evict_lru(i, want, None) != 0
        })
    });
    record_compilation(i, chunk, "loop", &r, started.elapsed());
    stats_end(t, "loop", &r);
    r.map(Outcome::Done)
}

/// Compile the whole of `chunk`, entered at pc 0 with the current `slots` (see [`on_entry`]).
fn compile_fn(
    i: &Interp,
    env: &Env,
    chunk: &Chunk,
    slots: &[Value],
    widen: &[Widen],
    not_num: &[bool],
    guess: bool,
    this_val: &Value,
) -> Result<Outcome, String> {
    let _phase = crate::cpuprof::phase(crate::cpuprof::Phase::JitCompile);
    let _mem = crate::memstats::enter(crate::memstats::Cat::Jit);
    dump_ops(chunk);
    if stats_enabled() {
        eprintln!("[jit-stats] fn of {} ops", chunk.ops.len());
    }
    let started = std::time::Instant::now();
    let t = stats_start();
    let end = chunk.ops.len().saturating_sub(1);
    let built = match build::build_fn(i, env, chunk, slots, widen, not_num, guess, this_val) {
        Ok(built) if background(i) => {
            let pending = queue(i, chunk, built, "fn", 0, end, started.elapsed());
            return Ok(Outcome::Queued(pending));
        }
        built => built,
    };
    let r = built.and_then(|built| {
        finish(built, 0, end, i.jit_alignment, &mut |want| {
            evict_lru(i, want, None) != 0
        })
    });
    record_compilation(i, chunk, "fn", &r, started.elapsed());
    stats_end(t, "fn", &r);
    r.map(Outcome::Done)
}

fn record_compilation(
    i: &Interp,
    chunk: &Chunk,
    kind: &'static str,
    result: &Result<Native, String>,
    elapsed: std::time::Duration,
) {
    #[cfg(not(feature = "bench"))]
    let _ = kind;
    let mut stats = i.jit_stats.get();
    stats.compile_nanoseconds = stats
        .compile_nanoseconds
        .saturating_add(u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX));
    if let Ok(native) = result {
        chunk.jit.owner.set(i.jit_evict.id);
        chunk.jit.used.set(i.jit_evict.epoch.get());
        stats.compiled_units += 1;
        let code_bytes = native
            ._keep
            .downcast_ref::<lumen_os::jitmem::ExecMemory>()
            .map_or(0, |memory| memory.len());
        stats.code_bytes += code_bytes;
        #[cfg(feature = "bench")]
        i.jit_compilations.borrow_mut().push(crate::JitCompilation {
            function_index: chunk.precompiled_origin.map(|origin| origin.0),
            bytecode_bytes: chunk.precompiled_origin.map(|origin| origin.1),
            kind,
            op_count: chunk.ops.len(),
            native_bytes: code_bytes,
        });
    } else {
        stats.failed_compilations += 1;
        if result
            .as_ref()
            .err()
            .is_some_and(|error| error == lumen_os::jitmem::EXEC_EXHAUSTED)
        {
            stats.allocation_failures += 1;
        }
    }
    i.jit_stats.set(stats);
}

fn record_execution(i: &Interp, chunk: &Chunk) {
    let epoch = i.jit_evict.epoch.get() + 1;
    i.jit_evict.epoch.set(epoch);
    chunk.jit.used.set(epoch);
    let mut stats = i.jit_stats.get();
    stats.executed_entries += 1;
    i.jit_stats.set(stats);
}

/// `LUMEN_JIT_STATS`: one stderr line per compile attempt with its time and the running totals.
fn stats_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LUMEN_JIT_STATS").is_some())
}

fn stats_start() -> Option<std::time::Instant> {
    stats_enabled().then(std::time::Instant::now)
}

fn stats_end(t: Option<std::time::Instant>, kind: &str, r: &Result<Native, String>) {
    let Some(t) = t else { return };
    thread_local! {
        static TOTAL: Cell<(u32, u32, u128)> = const { Cell::new((0, 0, 0)) };
    }
    let us = t.elapsed().as_micros();
    let (ok, err, sum) = TOTAL.get();
    let (ok, err) = if r.is_ok() {
        (ok + 1, err)
    } else {
        (ok, err + 1)
    };
    TOTAL.set((ok, err, sum + us));
    let what = match r {
        Ok(_) => "ok".to_string(),
        Err(e) => format!("bail: {}", e.chars().take(60).collect::<String>()),
    };
    static T0: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let at = T0
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis();
    eprintln!(
        "[jit-stats] {kind} {us} us {what} | total {} us, {ok} ok, {err} bailed (at {at} ms)",
        sum + us
    );
}

/// What a compile keeps on the engine thread while the pure half runs (here or in the
/// background): everything of [`build::Built`] but the IR.
struct Rest {
    max_stack: usize,
    kinds: Vec<Kind>,
    hsets: Vec<Vec<(usize, usize)>>,
    pins: Vec<Value>,
    externs: Vec<u64>,
    guarded: Vec<usize>,
    boxes: Vec<Box<dyn std::any::Any>>,
    self_entry: usize,
    resumes: Vec<(usize, usize)>,
    num_exits: Vec<usize>,
}

fn split(built: build::Built) -> (lumen_codegen::Function, Rest) {
    let build::Built {
        func,
        max_stack,
        kinds,
        hsets,
        pins,
        externs,
        guarded,
        boxes,
        self_entry,
        resumes,
        num_exits,
    } = built;
    let rest = Rest {
        max_stack,
        kinds,
        hsets,
        pins,
        externs,
        guarded,
        boxes,
        self_entry,
        resumes,
        num_exits,
    };
    (func, rest)
}

struct GenStats {
    ir: (usize, usize),
    optimized: (usize, usize),
    verify: std::time::Duration,
    optimize: std::time::Duration,
    codegen: std::time::Duration,
}

/// The output of the pure half of a compile (see [`generate`]).
struct Generated {
    code_name: String,
    payload: backend::Payload,
    stats: Option<GenStats>,
}

/// The pure half of a compile: verify, optimize and generate code. Touches no engine state, so
/// it may run on the background thread.
fn generate(mut func: lumen_codegen::Function, cfg: &backend::Config) -> Result<Generated, String> {
    let code_name = func.name.clone();
    let t0 = stats_start();
    let n0 = (func.insts.len(), func.blocks.len());
    // Cheap next to compilation, and a malformed function must never reach the backend.
    lumen_codegen::verify::verify(&func).map_err(|e| format!("verify: {e}"))?;
    let t1 = stats_start();
    lumen_codegen::opt::optimize(&mut func);
    if dump_enabled() {
        eprintln!("{func}");
    }
    lumen_codegen::verify::verify(&func).map_err(|e| format!("verify after optimize: {e}"))?;
    let t2 = stats_start();
    let n1 = (func.insts.len(), func.blocks.len());
    let payload = backend::generate(func, cfg)?;
    let stats = match (t0, t1, t2) {
        (Some(t0), Some(t1), Some(t2)) => Some(GenStats {
            ir: n0,
            optimized: n1,
            verify: t1 - t0,
            optimize: t2 - t1,
            codegen: t2.elapsed(),
        }),
        _ => None,
    };
    Ok(Generated {
        code_name,
        payload,
        stats,
    })
}

/// The engine-thread half of a compile: load the generated code and assemble the [`Native`].
fn link(
    generated: Generated,
    rest: Rest,
    header: usize,
    backedge: usize,
    alignment: usize,
    evict: &mut dyn FnMut(usize) -> bool,
) -> Result<Native, String> {
    let Generated {
        code_name,
        payload,
        stats,
    } = generated;
    let t = stats_start();
    let (keep, entry, code_len) = backend::load(
        payload,
        &rest.externs,
        header,
        backedge,
        alignment,
        evict,
    )?;
    if code_len != 0 {
        crate::jit_code_event(crate::JitCodeEvent {
            name: &code_name,
            start: entry as usize,
            length: code_len,
            loaded: true,
        });
    }
    if let (Some(s), Some(t)) = (stats, t) {
        eprintln!(
            "[jit-stats]   ir {} insts/{} blocks -> {} insts/{} blocks; verify {} us, opt {} us, codegen {} us, load {} us",
            s.ir.0,
            s.ir.1,
            s.optimized.0,
            s.optimized.1,
            s.verify.as_micros(),
            s.optimize.as_micros(),
            s.codegen.as_micros(),
            t.elapsed().as_micros()
        );
    }
    if rest.self_entry != 0 {
        // SAFETY: `self_entry` is the address of a `Cell<usize>` owned by `rest.boxes`.
        unsafe { (*(rest.self_entry as *const Cell<usize>)).set(entry as usize) };
    }
    Ok(Native {
        code_name,
        code_len,
        _keep: keep,
        entry,
        max_stack: rest.max_stack,
        hsets: rest.hsets,
        _pins: rest.pins,
        _boxes: rest.boxes,
        kinds: rest.kinds,
        guarded: rest.guarded,
        resumes: rest.resumes,
        num_exits: rest.num_exits,
    })
}

fn finish(
    built: build::Built,
    header: usize,
    backedge: usize,
    alignment: usize,
    evict: &mut dyn FnMut(usize) -> bool,
) -> Result<Native, String> {
    let (func, rest) = split(built);
    let generated = generate(func, &backend::config(alignment))?;
    link(generated, rest, header, backedge, alignment, evict)
}

/// A compile whose pure half is in flight on the background thread. The chunk owns it, so a
/// dropped chunk drops the record and the worker's result with it.
struct Pending {
    slot: std::sync::Arc<Slot>,
    rest: Rest,
    /// [`ChunkJit::generation`] when the IR was built: the result is dropped if it moved.
    generation: u32,
    /// The [`EngineJit::id`] that built it.
    engine: u64,
    alignment: usize,
    kind: &'static str,
    header: usize,
    backedge: usize,
    /// Engine-thread time spent building the IR.
    built_in: std::time::Duration,
}

impl Pending {
    fn is_done(&self) -> bool {
        self.slot.done.load(std::sync::atomic::Ordering::Acquire)
    }
}

/// A worker's result, published through `done` after `result` is set.
#[derive(Default)]
struct Slot {
    done: std::sync::atomic::AtomicBool,
    result: std::sync::Mutex<Option<Result<Generated, String>>>,
}

struct Job {
    func: lumen_codegen::Function,
    cfg: backend::Config,
    slot: std::sync::Arc<Slot>,
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", not(target_os = "ios")),
    all(target_arch = "arm", any(target_os = "linux", target_os = "android"))
))]
const _: fn() = || {
    fn send<T: Send>() {}
    send::<Job>();
};

impl Job {
    fn run(self) {
        let _mem = crate::memstats::enter(crate::memstats::Cat::Jit);
        let Job { func, cfg, slot } = self;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| generate(func, &cfg)))
            .unwrap_or_else(|_| Err("background compile panicked".into()));
        *slot
            .result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(result);
        slot.done.store(true, std::sync::atomic::Ordering::Release);
    }
}

/// Hand the IR of `built` to the background thread and keep the rest in a [`Pending`].
fn queue(
    i: &Interp,
    chunk: &Chunk,
    built: build::Built,
    kind: &'static str,
    header: usize,
    backedge: usize,
    built_in: std::time::Duration,
) -> Pending {
    let (func, rest) = split(built);
    let slot = std::sync::Arc::new(Slot::default());
    let job = Job {
        func,
        cfg: backend::config(i.jit_alignment),
        slot: slot.clone(),
    };
    if let Err(job) = worker::send(job) {
        job.run();
    }
    if stats_enabled() {
        eprintln!(
            "[jit-stats] {kind} queued, {} us on the engine thread",
            built_in.as_micros()
        );
    }
    Pending {
        slot,
        rest,
        generation: chunk.jit.generation.get(),
        engine: i.jit_evict.id,
        alignment: i.jit_alignment,
        kind,
        header,
        backedge,
        built_in,
    }
}

/// Install a finished background compile on the engine thread, with the effects of a
/// synchronous one. `None` when the chunk's native code was discarded or reset since the IR was
/// built (nothing is installed or recorded).
fn install_pending(
    i: &Interp,
    chunk: &Chunk,
    pending: Pending,
) -> Option<Result<Native, String>> {
    if pending.generation != chunk.jit.generation.get() || pending.engine != i.jit_evict.id {
        return None;
    }
    let _phase = crate::cpuprof::phase(crate::cpuprof::Phase::JitCompile);
    let started = std::time::Instant::now();
    let t = stats_start();
    let Pending {
        slot,
        rest,
        alignment,
        kind,
        header,
        backedge,
        built_in,
        ..
    } = pending;
    let generated = slot
        .result
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
        .unwrap_or_else(|| Err("background compile lost its result".into()));
    let r = generated.and_then(|generated| {
        link(generated, rest, header, backedge, alignment, &mut |want| {
            evict_lru(i, want, None) != 0
        })
    });
    record_compilation(i, chunk, kind, &r, built_in + started.elapsed());
    stats_end(t, kind, &r);
    Some(r)
}

#[cfg(all(
    any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", not(target_os = "ios")),
        all(target_arch = "arm", any(target_os = "linux", target_os = "android"))
    ),
    not(target_os = "none")
))]
mod worker {
    use super::Job;
    use std::sync::{mpsc, Mutex, OnceLock, PoisonError};

    fn sender() -> Option<&'static Mutex<mpsc::Sender<Job>>> {
        static TX: OnceLock<Option<Mutex<mpsc::Sender<Job>>>> = OnceLock::new();
        TX.get_or_init(|| {
            let (tx, rx) = mpsc::channel::<Job>();
            std::thread::Builder::new()
                .name("lumen-jit".into())
                .stack_size(16 << 20)
                .spawn(move || {
                    for job in rx {
                        job.run();
                    }
                })
                .ok()
                .map(|_| Mutex::new(tx))
        })
        .as_ref()
    }

    pub(super) fn available() -> bool {
        sender().is_some()
    }

    /// Queue `job`; handed back when the thread is gone.
    pub(super) fn send(job: Job) -> Result<(), Job> {
        match sender() {
            Some(tx) => tx
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .send(job)
                .map_err(|e| e.0),
            None => Err(job),
        }
    }
}

#[cfg(not(all(
    any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", not(target_os = "ios")),
        all(target_arch = "arm", any(target_os = "linux", target_os = "android"))
    ),
    not(target_os = "none")
)))]
mod worker {
    use super::Job;

    pub(super) fn available() -> bool {
        false
    }

    pub(super) fn send(job: Job) -> Result<(), Job> {
        Err(job)
    }
}

/// The address of import `id`: a helper, or one of the region's external addresses.
#[cfg_attr(
    not(any(
        target_arch = "x86_64",
        target_arch = "wasm32",
        all(target_arch = "aarch64", not(target_os = "ios")),
        all(target_arch = "arm", any(target_os = "linux", target_os = "android"))
    )),
    allow(dead_code)
)]
fn import_address(externs: &[u64], id: u32) -> Option<u64> {
    if let Some(address) = lumen_codegen::atomics::address(id) {
        return Some(address);
    }
    if id >= EXT_BASE {
        externs.get((id - EXT_BASE) as usize).copied()
    } else {
        helpers::address(id)
    }
}

/// x86-64, AArch64 and 32-bit ARM Linux: machine code in executable memory. iOS forbids runtime code generation,
/// so it keeps the interpreter (and later, ahead-of-time code in `.text`).
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", not(target_os = "ios")),
    all(target_arch = "arm", any(target_os = "linux", target_os = "android"))
))]
mod backend {
    use super::*;
    #[cfg(target_arch = "aarch64")]
    use lumen_codegen::aarch64 as native;
    #[cfg(target_arch = "arm")]
    use lumen_codegen::arm32 as native;
    #[cfg(target_arch = "x86_64")]
    use lumen_codegen::x64 as native;

    pub(super) struct Config {
        native: native::Config,
        alignment: usize,
    }

    pub(super) type Payload = native::Compiled;

    pub(super) fn config(alignment: usize) -> Config {
        let native = native::Config::host(None);
        #[cfg(target_arch = "aarch64")]
        let native = native::Config {
            features: crate::target::cpu_features(),
            ..native
        };
        #[cfg(target_arch = "x86_64")]
        let native = native::Config {
            features: native::Features::from_bits(crate::target::cpu_features()),
            ..native
        };
        Config { native, alignment }
    }

    pub(super) fn generate(func: lumen_codegen::Function, cfg: &Config) -> Result<Payload, String> {
        #[cfg(target_arch = "aarch64")]
        let loop_alignment = if cfg.alignment == 64 { 64 } else { 4 };
        #[cfg(any(target_arch = "x86_64", target_arch = "arm"))]
        let loop_alignment = if cfg.alignment == 64 { 64 } else { 1 };
        native::compile_owned_aligned(func, &cfg.native, loop_alignment)
    }

    pub(super) fn load(
        compiled: Payload,
        externs: &[u64],
        header: usize,
        backedge: usize,
        alignment: usize,
        evict: &mut dyn FnMut(usize) -> bool,
    ) -> Result<(Box<dyn std::any::Any>, NativeFn, usize), String> {
        let resolve = |id, addrs: &[u64]| {
            if id == SELF_ID {
                addrs.first().copied()
            } else {
                import_address(externs, id)
            }
        };
        let compiled = [compiled];
        let mut loaded = native::load_aligned(&compiled, alignment, &resolve);
        for round in 0..EVICT_ROUNDS {
            if !matches!(&loaded, Err(e) if e == lumen_os::jitmem::EXEC_EXHAUSTED) {
                break;
            }
            if !evict(lumen_os::jitmem::last_failed_len().max(1) << round) {
                break;
            }
            loaded = native::load_aligned(&compiled, alignment, &resolve);
        }
        let (mem, addrs) = loaded?;
        if let Some(dir) = std::env::var_os("LUMEN_JIT_DUMP") {
            let path = std::path::Path::new(&dir).join(format!("loop_{header}_{backedge}.bin"));
            // SAFETY: `mem` holds `mem.len()` initialized bytes.
            let bytes = unsafe { std::slice::from_raw_parts(mem.as_ptr(), mem.len()) };
            let _ = std::fs::write(path, bytes);
        }
        if stats_enabled() {
            eprintln!(
                "[jit-stats]   code {:#x} {} bytes",
                mem.as_ptr() as usize,
                mem.len()
            );
        }
        // SAFETY: the code was generated for exactly this signature.
        let entry = unsafe { std::mem::transmute::<usize, NativeFn>(addrs[0] as usize) };
        let code_len = mem.len();
        Ok((Box::new(mem), entry, code_len))
    }
}

/// wasm32: a WebAssembly module over the engine's own memory and function table, instantiated
/// by the embedder's [`crate::set_wasm_jit_host`]; the entry is the table index it returns (on
/// wasm32 a function pointer *is* a table index, called with a type-checked `call_indirect`).
/// Helpers are called the same way: their Rust function pointers are their table indices.
#[cfg(target_arch = "wasm32")]
mod backend {
    use super::*;

    pub(super) struct Config;

    pub(super) type Payload = lumen_codegen::Function;

    pub(super) fn config(_alignment: usize) -> Config {
        Config
    }

    pub(super) fn generate(func: lumen_codegen::Function, _cfg: &Config) -> Result<Payload, String> {
        Ok(func)
    }

    pub(super) fn load(
        func: Payload,
        externs: &[u64],
        _header: usize,
        _backedge: usize,
        _alignment: usize,
        _evict: &mut dyn FnMut(usize) -> bool,
    ) -> Result<(Box<dyn std::any::Any>, NativeFn, usize), String> {
        let cfg = lumen_codegen::wasm::Config { ptr32: true };
        let bytes = lumen_codegen::wasm::compile_module(std::slice::from_ref(&func), &cfg, |id| {
            import_address(externs, id).map(|a| a as u32)
        })?;
        let host = crate::WASM_JIT_HOST.get().ok_or("no wasm JIT host")?;
        let index = host(&bytes).ok_or("the wasm JIT host did not instantiate the module")?;
        // SAFETY: the table entry is the module's `f0`, of wasm type (i32) -> i64 — exactly
        // `NativeFn` on wasm32.
        let entry = unsafe { std::mem::transmute::<usize, NativeFn>(index as usize) };
        Ok((Box::new(()), entry, 0))
    }
}

#[cfg(not(any(
    target_arch = "x86_64",
    target_arch = "wasm32",
    all(target_arch = "aarch64", not(target_os = "ios")),
    all(target_arch = "arm", any(target_os = "linux", target_os = "android"))
)))]
mod backend {
    use super::*;

    pub(super) struct Config;

    pub(super) type Payload = lumen_codegen::Function;

    pub(super) fn config(_alignment: usize) -> Config {
        Config
    }

    pub(super) fn generate(func: lumen_codegen::Function, _cfg: &Config) -> Result<Payload, String> {
        Ok(func)
    }

    pub(super) fn load(
        _func: Payload,
        _externs: &[u64],
        _header: usize,
        _backedge: usize,
        _alignment: usize,
        _evict: &mut dyn FnMut(usize) -> bool,
    ) -> Result<(Box<dyn std::any::Any>, NativeFn, usize), String> {
        Err("no JIT backend for this target".into())
    }
}

/// The interpreter's inline per-backedge check: bump the chunk's tick counter and report whether
/// [`on_backedge`] has anything to do (native code exists, or a tick boundary to look for a
/// compile). Keeps the out-of-line hook's call off the interpreter's loop path.
#[inline(always)]
pub(super) fn backedge_due(i: &Interp, chunk: &Chunk) -> bool {
    if i.jit_mode == crate::JitMode::Disabled {
        return false;
    }
    let jit = &chunk.jit;
    let t = jit.ticks.get().wrapping_add(1);
    jit.ticks.set(t);
    t & TICK_MASK == 0 || jit.has_code.get() || eager(i)
}

/// The hook at a backward `Jump` from `backedge` to `header`; `*pc == header` (the interpreter
/// is about to continue there). Returns `Ok(None)` to keep interpreting at `*pc` (which moved
/// if native code ran part of the loop), `Ok(Some(step))` when the function returned, or a throw.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
#[cold]
pub(super) fn on_backedge(
    i: &mut Interp,
    chunk: &Chunk,
    env: &Env,
    slots: &mut [Value],
    stack: &mut Vec<Value>,
    pc: &mut usize,
    this_val: &Value,
    backedge: usize,
) -> Result<Option<VmStep>, Abrupt> {
    let header = *pc;
    let jit = &chunk.jit;
    // `LUMEN_JIT_EAGER` compiles at the first backedge (stress testing: every loop runs
    // natively as soon as possible).
    let t = if eager(i) { 0 } else { jit.ticks.get() };
    if !stack.is_empty() || !jit_enabled(i) {
        // A hot loop entered with operands pending (`s += a.map(x => …)`, see
        // `bytecode::inline_callback`) can't enter here: compile the whole function at its
        // next entry instead.
        if !stack.is_empty() && jit_enabled(i) && t & TICK_MASK == 0 && jit.fstate.get() == FS_COLD
        {
            jit.fstate.set(FS_PENDING);
        }
        return Ok(None);
    }
    let native = {
        let mut loops = jit.loops.borrow_mut();
        let idx = match loops
            .iter()
            .position(|l| l.header as usize == header && l.backedge as usize == backedge)
        {
            Some(k) => k,
            None => {
                loops.push(LoopState {
                    header: header as u32,
                    backedge: backedge as u32,
                    code: None,
                    compiles: 0,
                    entry_fails: 0,
                    widen: Vec::new(),
                    deopts: Vec::new(),
                    undef_ok: Vec::new(),
                    starved: None,
                    starved_count: 0,
                    pending: None,
                    trips: 0,
                });
                loops.len() - 1
            }
        };
        let l = &mut loops[idx];
        if l.code.is_none() {
            let mut installed = None;
            if l.pending.is_some() {
                if !l.pending.as_ref().is_some_and(Pending::is_done) {
                    return Ok(None);
                }
                let pending = l.pending.take().expect("checked above");
                match install_pending(i, chunk, pending) {
                    Some(r) => installed = Some(r),
                    None => l.compiles = l.compiles.saturating_sub(1),
                }
            }
            let result = match installed {
                Some(r) => r,
                None => {
                    // Not compiled: look again on a tick boundary, or after as many backedges of
                    // its own (seen once other code of the chunk runs natively).
                    l.trips = l.trips.saturating_add(1);
                    if l.compiles >= MAX_COMPILES || (t & TICK_MASK != 0 && l.trips <= TICK_MASK) {
                        return Ok(None);
                    }
                    l.trips = 0;
                    if l.starved.is_some_and(|s| starved_waits(t, s)) {
                        return Ok(None);
                    }
                    {
                        let mut fs = jit.func.borrow_mut();
                        if fs.not_num.len() < slots.len() {
                            fs.not_num.resize(slots.len(), false);
                        }
                        for (s, v) in slots.iter().enumerate() {
                            if !matches!(v, Value::Num(_) | Value::Undefined) {
                                fs.not_num[s] = true;
                            }
                        }
                    }
                    // Few iterations per call (a loop over a handful of lights in a function
                    // called per pixel): the whole-function tier serves every call with one
                    // compile, where loop code would only run from the backedge on and recompile
                    // as calls enter the loop with other locals.
                    let st = jit.fstate.get();
                    if matches!(st, FS_COLD | FS_PENDING | FS_COMPILING)
                        && !eager(i)
                        && chunk.ops.len() <= build::MAX_FN_OPS
                        && u64::from(jit.calls.get()) * u64::from(FEW_TRIPS) > u64::from(t)
                    {
                        if st != FS_COMPILING {
                            jit.fstate.set(FS_PENDING);
                        }
                        return Ok(None);
                    }
                    l.compiles += 1;
                    match compile(
                        i,
                        env,
                        chunk,
                        header,
                        backedge,
                        slots,
                        &l.widen,
                        &l.undef_ok,
                        this_val,
                    ) {
                        Ok(Outcome::Done(n)) => Ok(n),
                        Ok(Outcome::Queued(pending)) => {
                            l.pending = Some(pending);
                            return Ok(None);
                        }
                        Err(e) => Err(e),
                    }
                }
            };
            if !settle_loop(jit, l, header, backedge, t, result) {
                return Ok(None);
            }
        }
        l.code.clone().expect("compiled above")
    };
    enter(
        i,
        chunk,
        env,
        slots,
        stack,
        pc,
        this_val,
        Some((header, backedge)),
        &native,
        0,
    )
}

/// Apply the outcome of a loop compile to its state; whether the loop now has code.
fn settle_loop(
    jit: &ChunkJit,
    l: &mut LoopState,
    header: usize,
    backedge: usize,
    t: u32,
    result: Result<Native, String>,
) -> bool {
    match result {
        Ok(n) => {
            if log_enabled() {
                eprintln!("[jit] compiled loop {header}..={backedge}");
            }
            l.code = Some(std::rc::Rc::new(n));
            l.entry_fails = 0;
            l.starved = None;
            l.starved_count = 0;
            jit.has_code.set(true);
            true
        }
        Err(e) => {
            if log_enabled() {
                eprintln!("[jit] loop {header}..={backedge} not compiled: {e}");
            }
            if e == lumen_os::jitmem::EXEC_EXHAUSTED {
                l.compiles -= 1;
                l.starved_count = l.starved_count.saturating_add(1);
                l.starved = Some(starved_until(t, l.starved_count, 8 * (TICK_MASK + 1)));
            } else {
                l.compiles = MAX_COMPILES;
            }
            false
        }
    }
}

/// Apply the outcome of a function compile to its state; the code when there is some.
fn settle_fn(
    chunk: &Chunk,
    fs: &mut FuncState,
    result: Result<Native, String>,
) -> Option<std::rc::Rc<Native>> {
    let jit = &chunk.jit;
    match result {
        Ok(n) => {
            if log_enabled() {
                eprintln!(
                    "[jit] compiled function ({} ops, compile {})",
                    chunk.ops.len(),
                    fs.compiles
                );
            }
            let n = std::rc::Rc::new(n);
            jit.set_direct(chunk, Some(&n));
            fs.code = Some(n.clone());
            fs.entry_fails = 0;
            fs.starved = None;
            fs.starved_count = 0;
            fs.deopts.clear();
            jit.fstate.set(FS_CODE);
            Some(n)
        }
        Err(e) => {
            if log_enabled() {
                eprintln!("[jit] function ({} ops) not compiled: {e}", chunk.ops.len());
            }
            if e == lumen_os::jitmem::EXEC_EXHAUSTED {
                fs.compiles -= 1;
                fs.starved_count = fs.starved_count.saturating_add(1);
                fs.starved = Some(starved_until(
                    jit.calls.get(),
                    fs.starved_count,
                    STARVED_BACKOFF,
                ));
                jit.fstate.set(FS_COLD);
            } else {
                jit.fstate.set(FS_DEAD);
            }
            None
        }
    }
}

/// The interpreter's inline check at a frame's entry (pc 0, empty operand stack): count the
/// call and report whether [`on_entry`] has anything to do (function code to run, or a look at
/// compiling one: every `CALL_MASK + 1` calls, after a loop of the chunk compiled, after a
/// widening, or always under `LUMEN_JIT_EAGER`).
#[inline(always)]
pub(super) fn entry_due(i: &Interp, chunk: &Chunk) -> bool {
    if i.jit_mode == crate::JitMode::Disabled {
        return false;
    }
    let jit = &chunk.jit;
    let st = jit.fstate.get();
    if st == FS_CODE {
        return true;
    }
    let c = jit.calls.get().wrapping_add(1);
    jit.calls.set(c);
    st != FS_DEAD
        && (c & CALL_MASK == 0
            || st == FS_PENDING
            || (st == FS_COMPILING && c & POLL_MASK == 0)
            || jit.has_code.get()
            || eager(i))
}

/// The hook at a frame's entry: `*pc == 0`, `stack` empty, no handlers. Runs the chunk's
/// function code (compiling it first when due). Returns like [`on_backedge`]: `Ok(None)` to keep
/// interpreting at `*pc` (moved when the code exited part-way, with the materialized operand
/// stack), `Ok(Some(step))` when the function returned, or a throw.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn on_entry(
    i: &mut Interp,
    chunk: &Chunk,
    env: &Env,
    slots: &mut [Value],
    stack: &mut Vec<Value>,
    pc: &mut usize,
    this_val: &Value,
) -> Result<Option<VmStep>, Abrupt> {
    let jit = &chunk.jit;
    let native = match jit.fstate.get() {
        FS_CODE => match jit.func.borrow().code.clone() {
            Some(n) => n,
            None => return Ok(None),
        },
        FS_DEAD => return Ok(None),
        _ => {
            if !jit_enabled(i) || *pc != 0 || !stack.is_empty() {
                return Ok(None);
            }
            let mut fs = jit.func.borrow_mut();
            let mut installed = None;
            if fs.pending.is_some() {
                if !fs.pending.as_ref().is_some_and(Pending::is_done) {
                    return Ok(None);
                }
                let pending = fs.pending.take().expect("checked above");
                match install_pending(i, chunk, pending) {
                    Some(r) => installed = Some(r),
                    None => {
                        fs.compiles = fs.compiles.saturating_sub(1);
                        jit.fstate.set(FS_PENDING);
                    }
                }
            }
            let result = match installed {
                Some(r) => r,
                None => {
                    // A cold large function waits until it has made enough calls (a pending one
                    // was asked for by a hot loop, or retired and wants its recompile now).
                    if jit.fstate.get() == FS_COLD
                        && !eager(i)
                        && jit.calls.get() / FN_CALLS_PER_OP < chunk.ops.len() as u32
                    {
                        return Ok(None);
                    }
                    if fs.compiles >= MAX_COMPILES {
                        jit.fstate.set(FS_DEAD);
                        return Ok(None);
                    }
                    if let Some(starved) = fs.starved {
                        if starved_waits(jit.calls.get(), starved) {
                            jit.fstate.set(FS_COLD);
                            return Ok(None);
                        }
                    }
                    fs.compiles += 1;
                    match compile_fn(
                        i,
                        env,
                        chunk,
                        slots,
                        &fs.widen,
                        &fs.not_num,
                        !fs.guess_failed,
                        this_val,
                    ) {
                        Ok(Outcome::Done(n)) => Ok(n),
                        Ok(Outcome::Queued(pending)) => {
                            fs.pending = Some(pending);
                            jit.fstate.set(FS_COMPILING);
                            return Ok(None);
                        }
                        Err(e) => Err(e),
                    }
                }
            };
            match settle_fn(chunk, &mut fs, result) {
                Some(n) => n,
                None => return Ok(None),
            }
        }
    };
    enter(i, chunk, env, slots, stack, pc, this_val, None, &native, 0)
}

/// `LUMEN_JIT_RESUME`: give async function code resume points after its `await`s (see
/// [`on_resume`]). Off by default: an entry of native code costs more than the interpreter
/// spends on the short stretches between awaits of typical async code, and the settled values
/// arrive Boxed (a loop after an await runs better in the loop tier, which specializes on them).
pub(super) fn resume_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LUMEN_JIT_RESUME").is_some())
}

/// Whether the driver of an async body continuing at `pc` (just after an `await`) may enter
/// its function code there (see [`on_resume`]).
#[inline(always)]
pub(super) fn resume_due(i: &Interp, chunk: &Chunk, pc: usize) -> bool {
    jit_enabled(i)
        && chunk.jit.fstate.get() == FS_CODE
        && pc > 0
        && matches!(chunk.ops.get(pc - 1), Some(super::Op::Await))
}

/// Enter the function code of `chunk` at the resume point `*pc` after an `await`
/// (async-design.md §4.6.2), with the frame's operand stack (the settled value on top) moved
/// into the code's stack area. Returns like [`on_entry`]; `Ok(None)` also when the code has no
/// such resume point or its entry guards fail (the interpreter continues).
#[inline(never)]
pub(super) fn on_resume(
    i: &mut Interp,
    chunk: &Chunk,
    env: &Env,
    slots: &mut [Value],
    stack: &mut Vec<Value>,
    pc: &mut usize,
    this_val: &Value,
) -> Result<Option<VmStep>, Abrupt> {
    let native = match chunk.jit.func.borrow().code.clone() {
        Some(n) => n,
        None => return Ok(None),
    };
    let Some(k) = native
        .resumes
        .iter()
        .position(|&(r, d)| r == *pc && d == stack.len())
    else {
        return Ok(None);
    };
    enter(
        i,
        chunk,
        env,
        slots,
        stack,
        pc,
        this_val,
        None,
        &native,
        k as u64 + 1,
    )
}

/// The function code of `chunk` when [`helpers`]' direct native call can run it: compiled,
/// with its slots and operand stack small enough for the Rust stack.
#[inline(always)]
fn native_code(chunk: &Chunk) -> Option<std::rc::Rc<Native>> {
    if chunk.jit.fstate.get() != FS_CODE || chunk.n_slots > helpers::NATIVE_SLOTS {
        return None;
    }
    chunk.jit.func.borrow().code.clone()
}

/// The shortcut for a frame just entered (pc 0, empty stack, no handlers) of the JIT's call
/// helper and of prepared calls: run the chunk's function code without the interpreter's
/// driver. `None` when there is none, or when it exited part-way (the driver continues at
/// `*pc`).
#[inline(always)]
pub(super) fn run_entered(
    i: &mut Interp,
    chunk: &Chunk,
    env: &Env,
    slots: &mut [Value],
    stack: &mut Vec<Value>,
    pc: &mut usize,
    this_val: &Value,
) -> Option<Result<VmStep, Abrupt>> {
    if chunk.jit.fstate.get() != FS_CODE {
        return None;
    }
    match on_entry(i, chunk, env, slots, stack, pc, this_val) {
        Ok(Some(step)) => Some(Ok(step)),
        Ok(None) => None,
        Err(e) => Some(Err(e)),
    }
}

/// Operand-stack entries a native entry provides on the Rust stack before falling back to a
/// heap buffer.
const INLINE_AREA: usize = 32;

/// Run `native` against the frame: a loop region `Some((header, backedge))` entered at its
/// header, or the chunk's function code (`None`) entered at pc 0.
#[allow(clippy::too_many_arguments)]
/// [`JitFrame::canon`] of an activation the interpreter enters: 1 + `strict` when the engine
/// flags are exactly what a plain call of a function of that strictness sets up — `strict ==
/// tco_ok`, not `constructing`, no `new.target`, no field-initializer / async-generator-body
/// marker — else 0.
fn canon_flags(i: &Interp) -> u64 {
    let plain = i.strict == i.tco_ok
        && !i.constructing
        && matches!(i.new_target, Value::Undefined)
        && !i.in_field_init_code
        && !i.in_async_gen_body;
    if plain {
        1 + i.strict as u64
    } else {
        0
    }
}

fn enter(
    i: &mut Interp,
    chunk: &Chunk,
    env: &Env,
    slots: &mut [Value],
    stack: &mut Vec<Value>,
    pc: &mut usize,
    this_val: &Value,
    region: Option<(usize, usize)>,
    native: &Native,
    resume: u64,
) -> Result<Option<VmStep>, Abrupt> {
    let n = native.max_stack.max(1);
    // A resume entry takes over the frame's operand stack (its depth is the resume point's).
    let moved = if resume != 0 { stack.len() } else { 0 };
    if moved > n {
        return Ok(None);
    }
    // Only the `n` entries the code uses are initialized (and dropped, by `_own`).
    let mut small = [const { std::mem::MaybeUninit::<Value>::uninit() }; INLINE_AREA];
    let mut big: Vec<Value>;
    let area: &mut [Value] = if n <= INLINE_AREA {
        for v in &mut small[..n] {
            v.write(Value::Undefined);
        }
        // SAFETY: the first `n` entries were just initialized.
        unsafe { std::slice::from_raw_parts_mut(small.as_mut_ptr().cast::<Value>(), n) }
    } else {
        big = Vec::new();
        big.resize(n, Value::Undefined);
        &mut big[..]
    };
    struct Own(*mut Value, usize);
    impl Drop for Own {
        fn drop(&mut self) {
            // SAFETY: `small[..n]` is initialized and dropped exactly once, here.
            unsafe { std::ptr::drop_in_place(std::ptr::slice_from_raw_parts_mut(self.0, self.1)) }
        }
    }
    let _own = (n <= INLINE_AREA).then(|| Own(area.as_mut_ptr(), n));
    for (k, v) in stack.drain(..).enumerate().take(moved) {
        area[k] = v;
    }
    let mut frame = JitFrame {
        shadow: shadow(i),
        pad6: 0,
        slots: slots.as_mut_ptr(),
        consts: chunk.consts.as_ptr(),
        stack: area.as_mut_ptr(),
        interp: i as *mut Interp,
        chunk: chunk as *const Chunk,
        env: env as *const Env,
        this_val: this_val as *const Value,
        exit_depth: 0,
        exception: Value::Undefined,
        budget: safepoint_budget(),
        exit_hset: 0,
        ta_data: std::ptr::null_mut(),
        ta_len: 0,
        canon: canon_flags(i),
        resume,
        pad2: 0,
        pad3: 0,
        pad4: 0,
        pad5: 0,
    };
    // SAFETY: the frame points at live state for the whole call; native code follows the
    // contract above (it touches only `slots`, `area` and the frame, and calls helpers).
    let word = unsafe { (native.entry)(&mut frame) };
    i.jit_atomic_lease = None;
    record_execution(i, chunk);
    let kind = word & 0xff;
    let exit_pc = (word >> 8) as usize;
    let depth = (frame.exit_depth as usize).min(area.len());
    let exception = std::mem::take(&mut frame.exception);
    match kind {
        EXIT_ENTRY_FAIL if resume != 0 => {
            if log_enabled() {
                eprintln!("[jit] resume entry {resume} failed");
            }
            // The interpreter continues after the `await` (nothing to learn: the slots are
            // what the suspended body left).
            stack.extend(
                area[..moved]
                    .iter_mut()
                    .map(|v| std::mem::replace(v, Value::Undefined)),
            );
            Ok(None)
        }
        EXIT_ENTRY_FAIL => {
            match region {
                Some((header, backedge)) => {
                    let mut loops = chunk.jit.loops.borrow_mut();
                    if let Some(l) = loops
                        .iter_mut()
                        .find(|l| l.header as usize == header && l.backedge as usize == backedge)
                    {
                        l.entry_fails += 1;
                        if l.entry_fails >= MAX_ENTRY_FAILS {
                            // The locals' kinds moved on: recompile at the next tick boundary,
                            // with the slots that failed kept Boxed (entries keep alternating
                            // between kinds otherwise, each recompile guessing one of them).
                            let n = native.kinds.len();
                            if l.widen.len() < n {
                                l.widen.resize(n, Widen::None);
                                l.undef_ok.resize(n, false);
                            }
                            // A new call enters the loop with its locals unset: the first failure
                            // of any slot makes every Number local tolerate that, instead of
                            // each further recompile (of a possibly huge loop) learning a few more.
                            let first = !l.undef_ok.iter().any(|&u| u);
                            for (s, &k) in native.kinds.iter().enumerate() {
                                match slots.get(s) {
                                    Some(Value::Undefined) if k.is_num() && !l.undef_ok[s] => {
                                        l.undef_ok[s] = true
                                    }
                                    Some(v) if k != Kind::Boxed && !k.accepts(v) => {
                                        l.widen[s] = if k == Kind::Int32 && matches!(v, Value::Num(_)) {
                                            Widen::Number
                                        } else {
                                            Widen::Boxed
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            if first {
                                for (s, &k) in native.kinds.iter().enumerate() {
                                    if k.is_num() && s >= chunk.n_params {
                                        l.undef_ok[s] = true;
                                    }
                                }
                            }
                            if log_enabled() {
                                eprintln!("[jit] loop {header}..={backedge} entry guards keep failing: recompiling");
                                for (s, &k) in native.kinds.iter().enumerate() {
                                    if let Some(v) = slots.get(s).filter(|v| k != Kind::Boxed && !k.accepts(v)) {
                                        eprintln!("[jit]   slot {s}: {k:?} vs {}", v.type_of());
                                    }
                                }
                            }
                            l.code = None;
                            chunk.jit.invalidate();
                        }
                    }
                }
                None => fn_entry_failed(chunk, slots, native),
            }
            Ok(None)
        }
        EXIT_RETURN => {
            let v = if depth >= 1 {
                std::mem::replace(&mut area[0], Value::Undefined)
            } else {
                Value::Undefined
            };
            Ok(Some(VmStep::Done(v)))
        }
        _ => {
            stack.extend(
                area[..depth]
                    .iter_mut()
                    .map(|v| std::mem::replace(v, Value::Undefined)),
            );
            *pc = exit_pc;
            if kind == EXIT_THROW {
                return Err(Abrupt::Throw(exception));
            }
            match region {
                None => fn_deopt(chunk, exit_pc, native),
                // A guarded call site stopped holding (see `Helper::SlotGuard`): recompile the
                // loop without it rather than exit there on every iteration.
                Some((header, backedge))
                    if kind == EXIT_RESUME
                        && (native.guarded.contains(&exit_pc)
                            || helpers::take_ta_exit(chunk, exit_pc)
                            || (native.num_exits.contains(&exit_pc)
                                && helpers::note_num_exit(chunk, exit_pc - 1))) =>
                {
                    let mut loops = chunk.jit.loops.borrow_mut();
                    if let Some(l) = loops
                        .iter_mut()
                        .find(|l| l.header as usize == header && l.backedge as usize == backedge)
                    {
                        if log_enabled() {
                            eprintln!("[jit] loop {header}..={backedge} retired at {exit_pc}");
                        }
                        l.code = None;
                        chunk.jit.invalidate();
                    }
                }
                Some((header, backedge)) => {
                    count_exit(chunk, exit_pc, "loop");
                    // Leaving the loop is no failed speculation.
                    if kind == EXIT_RESUME && (header..=backedge).contains(&exit_pc) {
                        loop_deopt(chunk, header, backedge, exit_pc, native);
                    }
                }
            }
            match (frame.exit_hset as usize)
                .checked_sub(1)
                .and_then(|k| native.hsets.get(k))
            {
                Some(set) => finish_handlers(i, chunk, env, slots, stack, pc, this_val, set),
                None => Ok(None),
            }
        }
    }
}

/// Function code failed its entry guards (an argument of another kind): after enough failures,
/// recompile with the mismatching slots kept Boxed.
#[cold]
fn fn_entry_failed(chunk: &Chunk, slots: &[Value], native: &Native) {
    let jit = &chunk.jit;
    let mut fs = jit.func.borrow_mut();
    fs.entry_fails += 1;
    if fs.entry_fails < MAX_ENTRY_FAILS {
        return;
    }
    let n = native.kinds.len();
    if fs.widen.len() < n {
        fs.widen.resize(n, Widen::None);
    }
    for (s, &k) in native.kinds.iter().enumerate() {
        if k != Kind::Boxed && slots.get(s).is_some_and(|v| !k.accepts(v)) {
            fs.widen[s] = k.wider();
        }
    }
    retire_fn(jit, &mut fs);
}

/// With `LUMEN_JIT_STATS`, report exits that keep happening at one pc of `chunk`.
fn count_exit(chunk: &Chunk, pc: usize, what: &str) {
    if !stats_enabled() {
        return;
    }
    thread_local! {
        static EXITS: RefCell<std::collections::HashMap<(usize, usize), u64>> = RefCell::new(Default::default());
    }
    EXITS.with(|e| {
        let mut e = e.borrow_mut();
        let c = e.entry((chunk as *const Chunk as usize, pc)).or_default();
        *c += 1;
        if c.is_power_of_two() && *c >= 1024 {
            eprintln!(
                "[jit-exits] {what} of {} ops exits at {pc} ({:?}; before: {:?}) x{c}",
                chunk.ops.len(),
                chunk.ops.get(pc),
                pc.checked_sub(1).and_then(|q| chunk.ops.get(q))
            );
        }
    });
}

/// A resume exit of function code at `pc` (the interpreter finishes the call). Exits that keep
/// happening at one pc widen the slots its op (or the op before, for exits after an op) uses and
/// recompile; exits no widening can remove (ops the translator leaves to the interpreter) are
/// just counted.
fn fn_deopt(chunk: &Chunk, pc: usize, native: &Native) {
    count_exit(chunk, pc, "fn");
    // An `await` always exits (see `build`): nothing to learn from it.
    if matches!(chunk.ops.get(pc), Some(super::Op::Await)) {
        return;
    }
    let jit = &chunk.jit;
    let mut fs = jit.func.borrow_mut();
    let guarded = native.guarded.contains(&pc)
        || (native.num_exits.contains(&pc) && helpers::note_num_exit(chunk, pc - 1));
    if (guarded || helpers::take_ta_exit(chunk, pc))
        && fs.code.as_ref().is_some_and(|c| std::ptr::eq(&**c, native))
    {
        // A guarded call site stopped holding (or a typed-array site wants a view cache):
        // recompile.
        if log_enabled() {
            let why = if guarded {
                "guard failed"
            } else {
                "typed-array site hot"
            };
            eprintln!("[jit] function retired at {pc}: {why}");
        }
        retire_fn(jit, &mut fs);
        return;
    }
    if !note_deopt(&mut fs.deopts, pc) {
        return;
    }
    let (widened, guess_failed) = widen_op_slots(chunk, pc, &native.kinds, &mut fs.widen);
    fs.guess_failed |= guess_failed;
    if widened {
        if log_enabled() {
            eprintln!("[jit] function deopts at {pc}: recompiling with wider kinds");
        }
        retire_fn(jit, &mut fs);
    }
}

/// Count a resume exit at `pc`: true once it has happened [`DEOPT_LIMIT`] times.
fn note_deopt(deopts: &mut Vec<(u32, u32)>, pc: usize) -> bool {
    let count = match deopts.iter_mut().find(|d| d.0 as usize == pc) {
        Some(d) => {
            d.1 = d.1.saturating_add(1);
            d.1
        }
        None => {
            if deopts.len() >= 64 {
                return false;
            }
            deopts.push((pc as u32, 1));
            1
        }
    };
    count == DEOPT_LIMIT
}

/// Widen the speculated slots the op at `pc` (or the op before it) uses. Returns whether any
/// was widened, and whether one of them was a local guessed `Num` (not an entry slot).
fn widen_op_slots(chunk: &Chunk, pc: usize, kinds: &[Kind], widen: &mut Vec<Widen>) -> (bool, bool) {
    let n = kinds.len();
    if widen.len() < n {
        widen.resize(n, Widen::None);
    }
    let (mut widened, mut guess_failed) = (false, false);
    for q in [Some(pc), pc.checked_sub(1)].into_iter().flatten() {
        let Some(op) = chunk.ops.get(q) else { continue };
        for s in build::op_slots(op) {
            let s = s as usize;
            if kinds.get(s).is_some_and(|&k| k != Kind::Boxed) && widen[s] != Widen::Boxed {
                widen[s] = kinds[s].wider();
                widened = true;
                let at_entry = s < chunk.n_params
                    || chunk.arguments_slot == Some(s as u16)
                    || chunk.rest_slot == Some(s as u16);
                if !at_entry && kinds[s] != Kind::Int32 {
                    guess_failed = true;
                }
            }
        }
    }
    (widened, guess_failed)
}

/// A resume exit of loop code at `pc`: exits that keep happening there widen the slots its op
/// uses (as [`fn_deopt`] does for function code) and recompile the loop.
fn loop_deopt(chunk: &Chunk, header: usize, backedge: usize, pc: usize, native: &Native) {
    let mut loops = chunk.jit.loops.borrow_mut();
    let Some(l) = loops
        .iter_mut()
        .find(|l| l.header as usize == header && l.backedge as usize == backedge)
    else {
        return;
    };
    if !l.code.as_ref().is_some_and(|c| std::ptr::eq(&**c, native)) || !note_deopt(&mut l.deopts, pc)
    {
        return;
    }
    if widen_op_slots(chunk, pc, &native.kinds, &mut l.widen).0 {
        if log_enabled() {
            eprintln!("[jit] loop {header}..={backedge} deopts at {pc}: recompiling with wider kinds");
        }
        l.code = None;
        l.deopts.clear();
        chunk.jit.invalidate();
    }
}

/// Drop the function code: recompile at the next entry, or stay interpreted when out of
/// compiles.
fn retire_fn(jit: &ChunkJit, fs: &mut FuncState) {
    // Directly called frames of the code may still be running (a recursion deopting in its
    // innermost frame): keep the code alive with the chunk (at most `MAX_COMPILES` of them).
    jit.set_direct_none();
    if let Some(old) = fs.code.take() {
        fs.retired.push(old);
    }
    fs.entry_fails = 0;
    fs.deopts.clear();
    jit.invalidate();
    // An in-flight compile settles its own state when it is polled (and discarded).
    if fs.pending.is_none() {
        jit.fstate.set(if fs.compiles >= MAX_COMPILES {
            FS_DEAD
        } else {
            FS_PENDING
        });
    }
}

/// A call site whose callee's body is inlined into compiled code (see `build::inline_general`):
/// what its exits are counted against.
pub(crate) struct InlineSite {
    /// The compiled unit's chunk, and the address of the `Cell` its code's entry is linked
    /// into ([`build::Built::self_entry`]): identifies the code that inlines the site.
    pub root: *const Chunk,
    pub entry: usize,
    /// The chunk holding the call (the unit's own or an inlined callee's) and the call's pc.
    pub chunk: *const Chunk,
    pub site: usize,
    /// Exits of the body inlined here (and argument-check misses) in this code.
    pub exits: Cell<u32>,
}

/// A call site whose callee's body is inlined frameless (see `build::inline_general`): what
/// [`helpers::inline_commit`] needs to commit the call.
pub(crate) struct Frameless {
    pub strict: bool,
    pub arrow: bool,
    /// The call's stack-trace site (`SITE_PC | pc`).
    pub site: u32,
    /// The site's [`SiteCell`] (the callee).
    pub cell: usize,
    /// Shadow-stack bytes of the committed call: save area, record and frame.
    pub size: Cell<usize>,
    /// The callee's chunk, its constants and slot count, and its frame's `canon`: the header
    /// fields the body's own code never reads, written by the commit.
    pub chunk: usize,
    pub consts: usize,
    pub n_slots: usize,
    pub canon: u64,
    /// `FL_*`: the header fields the site writes itself (the commit leaves them).
    pub eager: u8,
}

/// [`Frameless::eager`] bits.
pub(crate) const FL_ENV: u8 = 1;
pub(crate) const FL_BUDGET: u8 = 2;
pub(crate) const FL_CANON: u8 = 4;
pub(crate) const FL_THIS: u8 = 8;

/// The engine state a committed frameless call saved (see [`Frameless`]), on the shadow stack
/// below its call record. The first byte of each 16-byte word stays a trivially droppable
/// tag (see [`Shadow`]): byte 0 is never written and `new_target` is a `Value`.
#[repr(C)]
pub(crate) struct InlineSave {
    pad: u8,
    pub strict: bool,
    pub tco: bool,
    pub ctor: bool,
    pub field_init: bool,
    pub agb: bool,
    pad2: [u8; 10],
    pub new_target: Value,
}

/// Shadow-stack bytes of an [`InlineSave`].
pub(crate) const INLINE_SAVE: usize = 32;
#[cfg(target_pointer_width = "64")]
const _: () = assert!(
    std::mem::size_of::<InlineSave>() == INLINE_SAVE
        && std::mem::offset_of!(InlineSave, new_target) == 16
);

/// Exits of an inlined body after which its site stops inlining.
const INLINE_EXIT_LIMIT: u32 = 16;

/// Count an exit of the body inlined at `s` (or a miss of its argument checks); at
/// [`INLINE_EXIT_LIMIT`] the site stops inlining and the code that inlines it is retired.
///
/// # Safety
///
/// `s` belongs to code that is running: its chunks and entry cell are alive.
pub(crate) unsafe fn inline_note(s: &InlineSite) {
    let chunk = &*s.chunk;
    let n = s.exits.get().saturating_add(1);
    s.exits.set(n);
    if n < INLINE_EXIT_LIMIT {
        return;
    }
    chunk.jit.set_no_inline(s.site);
    if n == INLINE_EXIT_LIMIT && log_enabled() {
        eprintln!("[jit] inlined call at {} keeps exiting: not inlined", s.site);
    }
    let entry = (*(s.entry as *const Cell<usize>)).get();
    retire_running(&*s.root, entry);
}

/// Retire the code of `chunk` entered at `entry` (its function code or one of its loops).
fn retire_running(chunk: &Chunk, entry: usize) {
    let jit = &chunk.jit;
    if let Ok(mut fs) = jit.func.try_borrow_mut() {
        if fs.code.as_ref().is_some_and(|c| c.entry as usize == entry) {
            retire_fn(jit, &mut fs);
            return;
        }
    }
    if let Ok(mut loops) = jit.loops.try_borrow_mut() {
        if let Some(l) = loops
            .iter_mut()
            .find(|l| l.code.as_ref().is_some_and(|c| c.entry as usize == entry))
        {
            l.code = None;
            l.deopts.clear();
            jit.invalidate();
        }
    }
}

/// A resume exit inside `try` regions the loop pushed itself (`set`, outermost first): the
/// interpreter's handler stack does not have them, so run the ops one at a time here with them
/// installed — unwinding to them on a throw exactly as `drive_vm` would — until the last one is
/// popped (or the function returns); then the caller's loop continues with its own handlers.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn finish_handlers(
    i: &mut Interp,
    chunk: &Chunk,
    env: &Env,
    slots: &mut [Value],
    stack: &mut Vec<Value>,
    pc: &mut usize,
    this_val: &Value,
    set: &[(usize, usize)],
) -> Result<Option<VmStep>, Abrupt> {
    let mut hs: Vec<super::Handler> = set
        .iter()
        .map(|&(catch_pc, stack_depth)| super::Handler {
            catch_pc,
            stack_depth,
        })
        .collect();
    while !hs.is_empty() {
        match super::run_vm::<true>(i, chunk, env, slots, stack, pc, this_val, &mut hs) {
            // One op ran (`Done(Empty)` is the single-step marker; a real completion is never
            // `Empty`).
            Ok(VmStep::Done(Value::Empty)) => {}
            Ok(step) => return Ok(Some(step)),
            Err(Abrupt::Throw(e)) => {
                // An op may drop every handler before throwing (`DerivedReturn`: [[Construct]]'s
                // own TypeError is not catchable by the body); it then propagates.
                let Some(h) = hs.pop() else {
                    return Err(Abrupt::Throw(e));
                };
                stack.truncate(h.stack_depth);
                stack.push(e);
                *pc = h.catch_pc;
            }
            Err(other) => return Err(other),
        }
    }
    Ok(None)
}

// ---- lazy call records of directly called frames ------------------------------------------------
//
// A call native code makes directly (see `build::call`) does not push an `Interp::fn_frames`
// entry. It fills the record fields of its callee's `JitFrame` header and links it from
// `Interp::jit_frames` (newest first); the call pops it by restoring the link. Pending records
// are always logically *above* every `fn_frames` entry: anything that pushes to `fn_frames`
// first calls [`sync_frames`], which copies the pending records in (oldest first) and marks
// them `REC_SYNCED` (such a call pops its `fn_frames` entry when it returns). The full call
// stack, oldest first, is therefore `fn_frames` followed by [`pending_frames`]. A stack trace
// reads it that way; code that needs `&mut` access to a frame calls `sync_frames` first.

pub(crate) use super::seed::{seed_raw, Seed};

/// Whether [`call_direct`] can run `chunk` now: it has function code and the shadow stack has
/// room for its frame.
#[inline(always)]
pub(crate) fn direct_ready(i: &mut Interp, chunk: &Chunk) -> bool {
    let entry = chunk.jit.dentry.get();
    // A call trace keeps every call in the interpreter (see `crate::calltrace`).
    #[cfg(feature = "profiler")]
    if i.call_trace.is_some() {
        return false;
    }
    // SAFETY: the shadow stack belongs to the exclusively running interpreter.
    entry != 0
        && unsafe {
            let sh = shadow(i);
            (*sh).top + chunk.jit.dsize.get() <= (*sh).end
        }
}

/// A call of `chunk`'s function code straight from Rust (a prepared callback, see
/// `bytecode::prepared_call`), made as a direct call site makes it (see `build::call`): the
/// frame on the shadow stack, the code entered at its direct entry, a lazy call record for
/// `fn_frames`, and any exit other than a return finished by the interpreter on the same slots
/// (`helpers::finish_exit`). The caller checked [`direct_ready`] and did `Interp::call`'s
/// entry work (the recursion depth, the GC poll) and does its exit work (a pending proper tail
/// call, the depth). `seed` writes the arguments.
///
/// # Safety
/// `chunk`, `env`, `fn_ptr` and the flags are those of a live compiled function (see
/// `prepared_call::Compiled`).
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn call_direct(
    i: &mut Interp,
    chunk: &Chunk,
    env: &Env,
    fn_ptr: usize,
    strict: bool,
    arrow: bool,
    this: &Value,
    seed: impl FnOnce(&mut Seed),
) -> Result<Value, Abrupt> {
    let pinned = pin(i);
    let entry = chunk.jit.dentry.get();
    let sh = shadow(i);
    let top0 = (*sh).top;
    (*sh).top = top0 + chunk.jit.dsize.get();
    // --- enter_frame (an ordinary call) ---
    let saved_ctor = std::mem::replace(&mut i.constructing, false);
    let saved_nt = if !arrow && !matches!(i.new_target, Value::Undefined) {
        Some(std::mem::replace(&mut i.new_target, Value::Undefined))
    } else {
        None
    };
    let this_val = if chunk.uses_this() {
        i.bind_compiled_this_flags(strict, chunk, this.clone(), false)
    } else {
        Value::Undefined
    };
    let saved_strict = std::mem::replace(&mut i.strict, strict);
    let saved_tco = std::mem::replace(&mut i.tco_ok, strict);
    let saved_field_init = i.in_field_init_code;
    let saved_agb = i.in_async_gen_body;
    if !arrow {
        i.in_field_init_code = false;
        i.in_async_gen_body = false;
    }
    // [record | header | slots | operand-stack area] (the area needs no clearing, see `Shadow`)
    let rec = top0 as *mut CallRec;
    let nf = (top0 + REC_BYTES) as *mut JitFrame;
    let slots = (top0 + REC_BYTES + FRAME_HDR) as *mut Value;
    let n = chunk.n_slots;
    let mut s = Seed {
        p: slots,
        n: 0,
        cap: chunk.n_params.min(n),
    };
    seed(&mut s);
    for k in s.n..n {
        slots.add(k).write(Value::Undefined);
    }
    for &k in &chunk.var_force_resets {
        super::drop_value_fast(std::ptr::replace(slots.add(k as usize), Value::Undefined));
    }
    nf.write(JitFrame {
        shadow: sh,
        pad6: 0,
        exception: Value::Undefined,
        budget: safepoint_budget(),
        slots,
        exit_depth: 0,
        consts: chunk.consts.as_ptr(),
        exit_hset: 0,
        stack: slots.add(n),
        canon: canon_flags(i),
        interp: i as *mut Interp,
        resume: 0,
        chunk: chunk as *const Chunk,
        pad2: 0,
        env: env as *const Env,
        pad3: 0,
        this_val: &this_val as *const Value,
        pad4: 0,
        ta_data: std::ptr::null_mut(),
        pad5: 0,
        ta_len: 0,
    });
    // (The record's `pad` keeps its byte, see `CallRec`.)
    (*rec).flags = if strict { REC_STRICT } else { 0 };
    (*rec).site = std::mem::replace(&mut i.cur_site, crate::interpreter::frames::NO_SITE);
    (*rec).link = i.jit_frames;
    (*rec).coro = i.cur_coro;
    (*rec).fn_ptr = fn_ptr;
    i.jit_frames = rec as usize;
    // --- run ---
    drop(pinned);
    let code: NativeFn = std::mem::transmute::<usize, NativeFn>(entry);
    let word = code(nf);
    i.jit_atomic_lease = None;
    record_execution(i, chunk);
    let r = if word & 0xff == EXIT_RETURN {
        let v = std::ptr::replace((*nf).stack, Value::Undefined);
        for k in 0..n {
            super::drop_value_fast(std::ptr::replace(slots.add(k), Value::Undefined));
        }
        Ok(v)
    } else {
        helpers::finish_exit(i, nf, word, entry)
    };
    // --- leave_frame ---
    if (*rec).flags & REC_SYNCED != 0 {
        i.fn_frames.pop();
    }
    i.jit_frames = (*rec).link;
    i.cur_site = (*rec).site;
    if cfg!(target_pointer_width = "32") {
        let mut off = 0;
        while off < FRAME_HDR {
            *(nf as *mut u8).add(off) = 0;
            off += 16;
        }
    }
    (*sh).top = top0;
    super::drop_value_fast(this_val);
    i.strict = saved_strict;
    i.tco_ok = saved_tco;
    i.in_field_init_code = saved_field_init;
    i.in_async_gen_body = saved_agb;
    i.constructing = saved_ctor;
    if let Some(nt) = saved_nt {
        super::drop_value_fast(std::mem::replace(&mut i.new_target, nt));
    }
    r
}

/// Copy the pending direct-call records into `i.fn_frames` (see above). Call before pushing to
/// `fn_frames`, and before reading it with `&mut` access (`f.caller` / `f.arguments`).
#[inline(always)]
pub(crate) fn sync_frames(i: &mut Interp) {
    if i.jit_frames != 0 {
        sync_frames_slow(i);
    }
}

/// The pending records, newest first (stops at the first synced one: every record below it
/// was synced too).
fn pending_recs(i: &Interp) -> Vec<*mut CallRec> {
    let mut v = Vec::new();
    let mut p = i.jit_frames as *mut CallRec;
    // SAFETY: every linked record belongs to a live directly called frame (a call unlinks its
    // record before its frame is released).
    unsafe {
        while !p.is_null() && (*p).flags & REC_SYNCED == 0 {
            v.push(p);
            p = (*p).link as *mut CallRec;
        }
    }
    v
}

fn rec_frame(p: *const CallRec) -> crate::interpreter::FnFrame {
    // SAFETY: see `pending_recs`.
    let r = unsafe { &*p };
    crate::interpreter::FnFrame {
        fn_ptr: r.fn_ptr,
        coro: r.coro,
        caller_site: r.site,
        strict: r.flags & REC_STRICT != 0,
        construct: r.flags & REC_CONSTRUCT != 0,
        extra: None,
    }
}

#[cold]
#[inline(never)]
fn sync_frames_slow(i: &mut Interp) {
    let recs = pending_recs(i);
    for &p in recs.iter().rev() {
        i.fn_frames.push(rec_frame(p));
        // SAFETY: see `pending_recs`.
        unsafe { (*p).flags |= REC_SYNCED };
    }
}

/// The pending direct-call records as frames, oldest first: they go on top of `i.fn_frames`
/// (see above). Empty — and allocation-free — when there are none.
pub(crate) fn pending_frames(i: &Interp) -> Vec<crate::interpreter::FnFrame> {
    if i.jit_frames == 0 {
        return Vec::new();
    }
    pending_recs(i)
        .into_iter()
        .rev()
        .map(|p| rec_frame(p))
        .collect()
}

/// A coroutine body died (its worker is gone): unlink its pending records, like the
/// `fn_frames` entries it owned.
pub(crate) fn evict_coro_frames(i: &mut Interp, coro: u32) {
    let mut keep = Vec::new();
    let mut p = i.jit_frames as *mut CallRec;
    // SAFETY: see `pending_recs` (a dead body's frames are parked, not released).
    unsafe {
        while !p.is_null() {
            if (*p).coro != coro {
                keep.push(p);
            }
            p = (*p).link as *mut CallRec;
        }
        for w in keep.windows(2) {
            (*w[0]).link = w[1] as usize;
        }
        if let Some(&last) = keep.last() {
            (*last).link = 0;
        }
    }
    i.jit_frames = keep.first().map_or(0, |&p| p as usize);
}
