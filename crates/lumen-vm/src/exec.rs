//! Execution machinery every language's dispatch loop builds on: pooled frame buffers, the
//! `try` handler stack and its unwind, frame-based coroutines, the JIT tier state machine with
//! its exit-word and frame contract, inline-cache pages, and the call-depth guard. Bytecode,
//! the dispatch loop and the meaning of cached IC states stay with each language. See
//! `docs/lumen-vm.md` (`exec`).

#[cfg(feature = "hosted")]
pub mod attention;
mod coro;
#[cfg(feature = "hosted")]
mod frame;
#[cfg(feature = "hosted")]
mod guard;
#[cfg(feature = "hosted")]
mod ic;
#[cfg(feature = "jit")]
pub mod mem_class;
#[cfg(feature = "jit")]
pub mod native;
#[cfg(feature = "hosted")]
pub mod tier;
#[cfg(feature = "hosted")]
mod virtual_cache;

pub use coro::{Body, Coroutine, Delivery, Resumable, Resume, State, Suspend};
#[cfg(feature = "hosted")]
pub use frame::{unwind, FrameOps, FramePool, Handler, HandlerStack, Pool, SingleFrame};
#[cfg(feature = "hosted")]
pub use guard::{depth_ceiling, over_depth};
#[cfg(feature = "hosted")]
pub use ic::{IcCopies, IcSites, IcSlot};
#[cfg(feature = "hosted")]
pub use virtual_cache::{FieldCache, VirtualCache};
#[cfg(feature = "hosted")]
pub use tier::{
    exit, exit_kind, exit_pc, JitFrame, EXIT_ENTRY_FAIL, EXIT_RESUME, EXIT_RETURN, EXIT_THROW,
    SAFEPOINT_BUDGET, STATUS_OK, STATUS_THROW,
};
