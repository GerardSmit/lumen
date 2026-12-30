//! The shared register bytecode and its dispatch loop.
//!
//! - [`op`]: the core op set (`Op`), instruction formats, the extension opcode range
//!   ([`EXT_BASE`]`..=255`) a language fills with its own ops.
//! - [`insn`]: word encoding and the decoder / iterator a JIT front end or disassembler walks.
//! - [`Proto`] / [`Builder`]: prototypes (code, constants, child prototypes, line table, IC
//!   slots, tier counters), assembled and verified by the builder.
//! - [`Lang`]: what the loop asks of a language (value type, number fast paths, slow paths,
//!   cells and closures, call protocol, extension ops, errors, tier hooks).
//! - [`Thread`] / [`call`] / [`run`] / [`coroutine`]: execution. One register stack per thread,
//!   frames switched inside the loop, handlers through `exec::unwind`, coroutines as parked
//!   threads behind `exec::Coroutine`.
//!
//! See `docs/lumen-vm.md` (`bytecode`).

pub mod insn;
#[cfg(feature = "hosted")]
pub mod debug;
#[cfg(any(feature = "hosted", feature = "portable-package"))]
mod fingerprint;
#[cfg(feature = "hosted")]
pub mod image;
#[cfg(feature = "hosted")]
pub mod instrument;
#[cfg(feature = "jit")]
pub mod jit;
#[cfg(feature = "hosted")]
mod memory;
#[cfg(feature = "hosted")]
mod lang;
#[cfg(feature = "hosted")]
mod math;
#[cfg(feature = "hosted")]
mod locals;
#[cfg(feature = "hosted")]
mod numeric_leaf;
pub mod op;
#[cfg(feature = "hosted")]
mod operator;
#[cfg(feature = "portable-interpreter")]
pub mod portable;
#[cfg(feature = "hosted")]
mod captures;
#[cfg(feature = "hosted")]
mod park;
#[cfg(feature = "hosted")]
mod proto;
#[cfg(feature = "hosted")]
mod run;
#[cfg(feature = "hosted")]
pub mod saved;
#[cfg(feature = "hosted")]
mod stack;
#[cfg(feature = "hosted")]
mod step;
#[cfg(feature = "hosted")]
mod thread;
#[cfg(feature = "hosted")]
mod ticks;

pub use insn::{decode_core, Insn};
#[cfg(feature = "hosted")]
pub use insn::{decode, Insns};
#[cfg(feature = "hosted")]
pub use lang::{
    power, CallOther, Callee, ExtCtx, ExtFlow, ForPart, FrameEntry, IterStep, Lang, NativeCall, NativeRet, PassedArgs, PassedCall, Site, VmError,
};
#[cfg(feature = "hosted")]
pub use captures::{Captured, Captures, Given, Lent};
#[cfg(feature = "hosted")]
pub use memory::{ArrayLayout, ElementOp, MemWidth, MemoryBase, MemoryOp};
#[cfg(feature = "hosted")]
pub use locals::{LocalFlow, PendingLocals};
#[cfg(feature = "hosted")]
pub use proto::{FrameField, FrameLayout, FrameSlot};
#[cfg(feature = "hosted")]
pub use numeric_leaf::{CallBudget, NumericLeaf};
#[cfg(feature = "hosted")]
pub use math::{BodyCall, CodeTable, EachOp, F32Op, F64Op, IntArgs, IntMath, MathCall, MathFn, MathOp, MathTable};
#[cfg(feature = "hosted")]
pub use operator::{call_operator, in_operator, Operator};
pub use op::{flags, ArithOp, Aux, CmpOp, Format, Op, OpInfo, CAPTURE_REG, CAPTURE_UPVAL, CMP_NEGATE, EXT_BASE, NIL_NULL};
#[cfg(feature = "hosted")]
pub use proto::{kind_key, Fold, FoldUses, Moved, LeafOp, Operand, Storage, Builder, Closure, Label, Parts, Proto, VerifyError, IC_WAYS, MAX_REGS};
#[cfg(feature = "jit")]
pub use proto::Inlined;
#[cfg(feature = "hosted")]
pub use run::Exit;
#[cfg(feature = "hosted")]
pub use saved::{closure_in, Parked};
#[cfg(feature = "hosted")]
pub use thread::{go_on, Went, call, call1, call1_on, call_closure, call_closure_with, coroutine, run, FrameInfo, Rets, Thread, DEFAULT_MAX_DEPTH};
#[cfg(feature = "hosted")]
pub use ticks::{begin_time, Began, charge_ticks, end_time, poll_native, spend_compile, spend_ticks};

/// What a loop over a sequence whose steps give the index of the element alone has more in its position than
/// that index.
pub const PLACE: f64 = 0.25;
/// The same for one whose steps give a pair of the index and the element.
pub const PLACED: f64 = 0.5;
