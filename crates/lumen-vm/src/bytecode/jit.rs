//! The shared JIT front end: a prototype of the shared register bytecode compiles to
//! `lumen-codegen` IR (one native function per prototype, with an entry at pc 0 and one at every
//! loop header), and the dispatch loop's tier hooks enter it at function entry or by on-stack
//! replacement at a loop header. Every language on the loop gets it by describing its values in a
//! [`JitSpec`] (`Lang::JIT`).
//!
//! # Contract
//!
//! **Native signature.** `extern "C" fn(frame: *mut Frame<L>) -> u64`, where [`Frame`] is
//! `exec::JitFrame` with a [`Ctx`] (the language and thread) as the interpreter state, the
//! prototype as the code unit and a [`Tail`]. `frame.resume` selects the entry: 0 is pc 0,
//! `k` the `k`-th loop header of `Native::osr`.
//!
//! **Registers.** The frame's registers stay where the interpreter keeps them
//! (`frame.slots`, reloaded after every helper call: a helper may grow the stack). A register
//! whose writes all produce numbers (or all booleans) lives unboxed in an SSA variable; its slot
//! then holds a trivially droppable value. Every other register lives in its slot and is read
//! and written there, with the language's reference counting. Unboxed registers live at an
//! entry are guarded there (`EXIT_ENTRY_FAIL` before anything ran on a mismatch); numeric ops on
//! boxed operands guard the operand kinds and exit to the interpreter at the op's pc
//! (speculation; `DEOPT_LIMIT` exits at one pc widen it to the generic path on recompile).
//!
//! **Exits** return `exec::tier::exit(pc, kind)` after writing every unboxed register back:
//! `EXIT_RESUME` (continue interpreting at `pc`), `EXIT_RETURN` (run the `Return` at `pc`),
//! `EXIT_THROW` (throw `frame.exception` at `pc`; `tail.raised == 0` when it came out of a
//! bytecode callee) and `EXIT_ENTRY_FAIL`.
//!
//! **Helpers** are `extern "C"` functions generic over the language ([`helpers`]): they take the
//! frame and the op's pc, run the interpreter's semantics for that op through the language's
//! hooks, and return a status (`STATUS_OK`, `STATUS_THROW` with the exception in
//! `frame.exception`, or [`STATUS_DEOPT`]: nothing was done, continue in the interpreter at the
//! op). Calls that are not direct (below) run callees through a nested dispatch loop; on
//! coroutine threads (a callee may yield) and when the native stack runs low they deopt instead,
//! and the interpreter makes the call in its own loop.
//!
//! **Not compiled** (exits to the interpreter): `TailCall`, `Varargs`, `Yield`, and extension
//! ops unless `Lang::jit_ext` lowers them to a helper call. Languages with integers
//! (`Lang::HAS_INT`) compile when their spec names the integer tag ([`JitSpec::int_tag`]).
//!
//! **Calls** to a closure whose prototype has native code ([`JitSpec::call`]) push the callee's
//! frame inline and call its code on a frame of the thread's slab ([`Slab`]); a callee that
//! returns what its caller wants pops its own frame (`EXIT_DONE`). A callee that exits any other
//! way stays innermost: its callers exit after it and the interpreter continues them in order.

pub mod aot;
#[cfg(feature = "llvm")]
pub mod llvm;
mod analyze;
mod caches;
mod emit;
mod exits;
mod frozen;
mod helpers;
mod hint;
mod layout;
pub mod probe;
#[cfg(feature = "patterns")]
pub mod pattern;
#[cfg(not(feature = "jit-profile"))]
pub(super) mod profile;
#[cfg(feature = "jit-profile")]
pub mod profile;
#[cfg(feature = "jit-profile-file")]
pub mod profile_file;
pub mod record;
mod steps;
pub mod boxes;
pub mod text;
mod trace;
mod translate;
mod words;

pub(super) use words::call_given;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use web_time::{Duration, Instant};

pub use hint::{compile_now, supported};
use super::insn::{a_of, b_of};
use super::op::{flags, ArithOp, CmpOp, Op};
use super::thread::Thread;
use super::{Insn, Lang, Proto};
use crate::exec::native;
use crate::kind::Kinds;
use crate::exec::tier::{
    calls_enough, exit_kind, exit_pc, note_deopt, CompileSlot, Starvation, EXIT_ENTRY_FAIL, EXIT_RESUME, FIRST_LOOP_HEAT, FN_CALLS, LOOP_HEAT,
    EXIT_RETURN, EXIT_THROW, FS_CODE, FS_COLD, FS_COMPILING, FS_DEAD,
    FS_PENDING, MAX_COMPILES, MAX_ENTRY_FAILS, STARVED_BACKOFF,
};
use crate::exec::{JitFrame, SAFEPOINT_BUDGET};
use lumen_codegen::opt::OptLevel;
use crate::value::{PackLayoutInfo, DirectPack, PackSpec, Packed, VALUE_LAYOUT};

/// The most arguments that a call on words passes.
pub const MOST_WORDS: usize = 16;
/// A helper status: nothing was done; continue in the interpreter at the op's pc.
pub const STATUS_DEOPT: u32 = 2;
/// A helper status: a native the op called yielded; the thread suspends (the first yielded value
/// in `frame.exception`, the rest in `Thread::out`).
pub const STATUS_SUSPEND: u32 = 3;
/// Helper status: a callee that left its native code has to stay the innermost frame, so its caller
/// leaves too.
pub(super) const STATUS_LEFT: u32 = 4;

/// An exit kind of the shared JIT: the frame returned in native code (results placed, frame
/// popped) to a caller that wants exactly the values it returned.
pub(super) const EXIT_DONE: u64 = 4;
const _: () = assert!(EXIT_DONE != EXIT_RESUME && EXIT_DONE != EXIT_THROW && EXIT_DONE != EXIT_RETURN && EXIT_DONE != EXIT_ENTRY_FAIL);
/// An exit kind of the shared JIT: a native called at `pc` yielded; the thread suspends with the
/// value in `frame.exception` (the frame's pc is past the call).
pub(super) const EXIT_SUSPEND: u64 = 5;
const _: () = assert!(EXIT_SUSPEND != EXIT_RESUME && EXIT_SUSPEND != EXIT_THROW && EXIT_SUSPEND != EXIT_RETURN && EXIT_SUSPEND != EXIT_ENTRY_FAIL);

/// An exit kind of the shared JIT: a poll is due at the loop header `pc`. Nothing went wrong there.
pub(super) const EXIT_POLL: u64 = 6;
const _: () = assert!(EXIT_POLL != EXIT_RESUME && EXIT_POLL != EXIT_THROW && EXIT_POLL != EXIT_RETURN && EXIT_POLL != EXIT_ENTRY_FAIL);

/// An exit kind of the shared JIT: what goes on at `pc` is not in the code, as it was not seen to
/// run there, or not to be needed in the loop it heads.
pub(super) const EXIT_SKIP: u64 = 7;
/// An exit kind of the shared JIT: the thread suspends with what the `Yield` at `pc` gives.
pub(super) const EXIT_YIELD: u64 = 8;
const _: () = assert!(EXIT_SKIP != EXIT_RESUME && EXIT_SKIP != EXIT_THROW && EXIT_SKIP != EXIT_RETURN && EXIT_SKIP != EXIT_ENTRY_FAIL);

/// Frames of the per-thread slab native code calls native code on ([`Slab`]), and the most there get to
/// be for functions entered on words.
const SLAB_FRAMES: usize = 128;
const SLAB_MOST: usize = 4096;
/// The most of the native stack that a function entered on words takes, with what it calls that checks
/// nothing.
const WORDS_STACK: usize = 4 << 10;

/// Something the process has not seen yet: once on, a switch stays on.
pub struct Switch(crate::heap::Signal);

impl Switch {
    pub const fn new() -> Switch {
        Switch(crate::heap::Signal::new())
    }

    pub fn turn_on(&self) {
        self.0.end();
    }

    /// What reads 1 for as long as it is off, and ends the flags it [carries](crate::heap::Signal::carry) when it
    /// is turned on.
    pub(super) fn off(&'static self) -> &'static crate::heap::Signal {
        &self.0
    }
}

impl Default for Switch {
    fn default() -> Switch {
        Switch::new()
    }
}

impl std::fmt::Debug for Switch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Switch").field(&!self.0.holds()).finish()
    }
}

impl PartialEq for Switch {
    fn eq(&self, other: &Switch) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for Switch {}

/// Truthiness of the values of one tag ([`JitSpec::truth`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Truth {
    True,
    False,
    /// The `bool` payload.
    Bool,
    /// A number: true unless it is zero (NaN is true).
    Nonzero,
    /// A number: true unless it is zero or NaN.
    NonzeroNotNan,
    /// Ask `Lang::truthy` (and `Lang::truthy_slow`) through a helper.
    Slow,
    /// A handle: true while the switch is off, and when the byte this far past its pointer is set;
    /// else as [`Truth::Slow`].
    Flag(i32, &'static Switch),
    /// A handle: true unless the `u32` this far past its pointer is zero.
    Len(i32),
}

/// The kind of the values of one tag ([`JitSpec::kinds`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TagKind {
    /// An `ON_*` number of [`crate::kind`].
    Is(u8),
    /// A handle: the kind that the byte `at` past its pointer stands for in `kinds`, which has at most
    /// 32. Once the switch of `odd` is on, a value may also be of the kind there, and
    /// `Lang::kind_of` tells which.
    Byte { at: i32, kinds: &'static [u8], odd: Option<(&'static Switch, u8)> },
    /// `Lang::kind_of` tells it.
    Ask,
}

/// [`JitSpec::kinds`] of a language whose tags all have one kind.
pub const fn tag_kinds<const N: usize>(kinds: [u8; N]) -> [TagKind; N] {
    let (mut out, mut tag) = ([TagKind::Ask; N], 0);
    while tag < N {
        out[tag] = TagKind::Is(kinds[tag]);
        tag += 1;
    }
    out
}

/// What the tag of a value says about [`Op::IsKind`].
struct KindTest {
    /// The tags of which every value is of one of the kinds, and those of which none is.
    yes: u64,
    no: u64,
    /// The tags of which some are.
    some: Vec<(u8, KindByte)>,
    /// Every other tag, or there is none.
    whole: bool,
}

/// How a byte of an object says whether it is of one of the kinds of an [`Op::IsKind`].
#[derive(Clone, Copy)]
struct KindByte {
    /// How far the byte is past the pointer of the handle.
    at: i32,
    /// The values of the byte, as bits, that say so.
    set: u32,
    /// It says nothing once this is on.
    odd: Option<&'static Switch>,
}

/// Handles native code may count inline ([`JitSpec::rc`]): the strong count of the object a
/// handle payload points to is the `u64` (`wide`) or `u32` at `offset`; a `sticky` count stays
/// at its maximum. The last reference is always released by a helper (`Drop` runs in Rust).
#[derive(Clone, Copy, Debug)]
pub struct RcSpec {
    /// Tags (bit `t`) whose payload is such a handle.
    pub tags: u64,
    pub offset: i32,
    pub wide: bool,
    pub sticky: bool,
    /// Dropping the last reference runs no code of the language and writes nothing that lives on
    /// but such counts.
    pub quiet: bool,
}

/// What the shared JIT needs to know about a language's values (`Lang::JIT`). Values follow the
/// layout contract of `value` (`VALUE_LAYOUT`): the tag byte, a number's `f64` and a handle's
/// pointer at the payload offset, a `bool` at `bool_offset`. Every tag is below 64.
#[derive(Clone, Copy, Debug)]
pub struct JitSpec {
    /// The tag of numbers: `Lang::num` is `Some` exactly for it, and `Lang::from_num` makes it.
    pub num_tag: u8,
    /// The tag of `Default::default()`, which `LoadNil` writes and `Lang::is_nil` tests.
    pub nil_tag: u8,
    /// The tag `Lang::is_null` tests, if any value passes it.
    pub null_tag: Option<u8>,
    /// Tags (bit `t`) whose values have no drop glue and copy as bits (`Lang::trivial`).
    pub trivial: u64,
    /// Truthiness by tag; tags past the end are [`Truth::Slow`].
    pub truth: &'static [Truth],
    /// The kinds of the values of every tag ([`Op::IsKind`]).
    pub kinds: &'static [TagKind],
    /// Operators `Lang::arith_num` computes as plain IEEE arithmetic (always `Some`): inlined.
    /// The others call `Lang::arith_num` through a helper.
    pub ieee: &'static [ArithOp],
    /// Inline reference counting, if the language's handles allow it.
    pub rc: Option<RcSpec>,
    /// Cells native code reads inline, if their layout allows it.
    pub cell: Option<CellSpec>,
    /// Function values native code calls directly, if their layout allows it.
    pub call: Option<CallSpec>,
    /// The tag of integers (only with `Lang::HAS_INT`; `None` leaves such languages
    /// interpreted): `Lang::int` is `Some` exactly for it, with the `i64` at the payload offset;
    /// `Lang::from_int` makes it; `Lang::arith_int` of `Add`, `Sub` and `Mul` is the integer result
    /// whenever it does not overflow; `Truth::Nonzero` for the tag tests the integer.
    pub int_tag: Option<u8>,
    /// Numbers with integral values live as integers in native code where that pays (a language
    /// without an integer tag, `int_tag` `None`): integer constants, the results of
    /// [`ExtJit::Int32`] and of `Add`, `Sub`, `Mul`, `Neg` and `Mod` by a constant on them, and registers that held
    /// such numbers when the code was compiled. Such a register holds an exact integer of
    /// magnitude at most 2^53 (never negative zero) and is written back as a number; arithmetic
    /// leaving that range resumes the interpreter, and its pc computes in numbers afterwards.
    pub num_ints: bool,
    /// Integer division native code does inline (with [`JitSpec::int_tag`]).
    pub int_div: Option<IntDivSpec>,
    /// What `Lang::arith_num` of `Mod` computes, if native code can do it inline.
    pub float_mod: Option<FloatMod>,
    /// Float vectors held inline in the value, whose arithmetic native code does as SIMD.
    pub vector: Option<VecSpec>,
}

/// What `Lang::equals` (the `JumpIfEq` / `JumpIfNe` test) decides from two values' tags and
/// payload words alone ([`Lang::JIT_EQ`]); native code compares such pairs inline and leaves
/// every other pair to the helper. Bit `t` of a set stands for tag `t`.
#[derive(Clone, Copy, Debug)]
pub struct EqSpec {
    /// Two values of one such tag are equal exactly when their payloads are: as numbers for
    /// the number tag, the boolean byte for the boolean tag, the payload word otherwise.
    pub identity: u64,
    /// Two values of one such tag are always equal (the payload means nothing).
    pub unit: u64,
    /// A value of such a tag never equals a value of another tag.
    pub distinct: u64,
    /// Values compared by their contents that keep their length in their handle.
    pub sized: Option<SizedEq>,
}

/// [`EqSpec::sized`]: two values of one of these tags are equal when their payload words are,
/// and unequal when the `u32`s at `len` past their handles' pointers differ; every other such
/// pair is compared by `eq` (the handles' pointers in, 1 or 0 out; it reads memory of the heap
/// and writes none but the hashes), else runs the op.
#[derive(Clone, Copy, Debug)]
pub struct SizedEq {
    pub tags: u64,
    pub len: i32,
    /// The offset of a `u32` that is a hash of the contents when it is not below the second number:
    /// values with different ones differ.
    pub hash: Option<(i32, u32)>,
    /// That hash of the value there, worked out if it was not yet.
    pub hash_of: Option<unsafe extern "C" fn(*const u8) -> u32>,
    pub eq: Option<unsafe extern "C" fn(*const u8, *const u8) -> u32>,
}

/// The integer a number is, if native code keeps it as one ([`JitSpec::num_ints`]).
pub(crate) fn num_int(x: f64) -> Option<i64> {
    const MAX: f64 = (1u64 << 53) as f64;
    (x.trunc() == x && x.abs() <= MAX && x.to_bits() != (-0.0f64).to_bits()).then_some(x as i64)
}

/// How a quotient of integers is rounded ([`IntDivSpec`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntRound {
    /// Toward zero: the remainder takes the dividend's sign (C, GDScript).
    Trunc,
    /// Toward negative infinity: the remainder takes the divisor's sign (Python).
    Floor,
}

/// Integer division ([`JitSpec::int_div`]): for integer operands and a nonzero divisor,
/// `Lang::arith_int` of `Mod` is the remainder and of `div` the quotient, both rounded per
/// `round`, whenever the quotient does not overflow. `MIN / -1` always leaves native code;
/// `MIN % -1` does under `checked_rem` and is 0 otherwise.
#[derive(Clone, Copy, Debug)]
pub struct IntDivSpec {
    /// The operator that divides integers to an integer (`Div` or `IDiv`).
    pub div: ArithOp,
    pub round: IntRound,
    /// `Lang::arith_int` does not compute `MIN % -1` (the language raises an overflow).
    pub checked_rem: bool,
}

impl IntDivSpec {
    /// Whether `op` (`Mod`, `ModK`, ...) is integer division or remainder under this spec.
    pub fn covers(&self, op: Op) -> bool {
        ArithOp::of(op).is_some_and(|a| a == ArithOp::Mod || a == self.div)
    }
}

/// The float remainder `Lang::arith_num` computes for `Mod` ([`JitSpec::float_mod`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FloatMod {
    /// C `fmod` (JavaScript `%`): the result takes the dividend's sign, a zero divisor, an
    /// infinite dividend or a NaN gives NaN, and an infinite divisor gives the dividend. Native
    /// code computes it inline for integral operands within 2^53 and calls the helper otherwise.
    Fmod,
    /// `a - floor(a / b) * b` in IEEE arithmetic (Luau `%`), with no special cases.
    Floored,
}

/// Inline float vectors ([`JitSpec::vector`]): a value with tag `tag` is four `f32` lanes over its
/// 16 bytes, the lanes in `lanes` (bit `k` for bytes `4k..4k+4`) holding its components and the
/// others the tag word (rewritten as `tag` followed by zero bytes). For the operators in `lanewise`,
/// `Lang::arith` of two such vectors is the vector of the component-wise `f32` results; for those
/// in `scaled`, a vector and a number (either order) give the vector of each component combined
/// with the number rounded to `f32`; `Neg` (when `neg`) negates each component. No metamethod
/// is consulted for these. The language's values are 16 bytes.
#[derive(Clone, Copy, Debug)]
pub struct VecSpec {
    pub tag: u8,
    pub lanes: u8,
    pub lanewise: &'static [ArithOp],
    pub scaled: &'static [ArithOp],
    pub neg: bool,
}

/// Function values whose compiled callees native code calls directly ([`JitSpec::call`]): values
/// with tag `tag` whose handle points to an object with a `Closure<L>` at `closure()` bytes
/// past the handle's pointer, if the byte at `kind.0()` past it equals `kind.1` (every value of
/// the tag without `kind`). `Lang::callee` returns that closure for exactly those values.
#[derive(Clone, Copy, Debug)]
pub struct CallSpec {
    pub tag: u8,
    pub kind: Option<(fn() -> i32, u8)>,
    pub closure: fn() -> i32,
}

/// Cells (`Lang::new_cell`) whose value native code reads in place ([`JitSpec::cell`]):
/// `Lang::cell_get` of a value with tag `tag` is a clone of the value at its handle payload plus
/// `offset()` (a function: it may have to measure a layout Rust does not fix).
#[derive(Clone, Copy, Debug)]
pub struct CellSpec {
    pub tag: u8,
    pub offset: fn() -> i32,
    /// The value at `offset` is one word of this NaN-boxed encoding instead of a `Lang::Value`.
    pub packed: Option<PackFns>,
    /// For cells whose tag other values share: the byte at this offset from the handle's
    /// pointer, and the value it has in a cell.
    pub kind: Option<fn() -> (i32, u8)>,
    /// The alias class of the kind byte.
    pub kind_class: lumen_codegen::ir::AliasClass,
    /// The alias class of the value: of cells alone, stores to other memory leave what native
    /// code knows of it.
    pub class: lumen_codegen::ir::AliasClass,
    /// Where facts are relied on of cells ([`Lang::JIT_STEADY_CELL`]): the offset from the handle's
    /// pointer of a halfword that is not 0 for those. A store to one goes through [`Lang::cell_set`].
    pub relied: Option<fn() -> i32>,
}

/// Object memory a language does not tell apart (`CellSpec::class` and the like).
pub const HEAP: lumen_codegen::ir::AliasClass = lumen_codegen::ir::AliasClass::HEAP;

/// A fixed-arity suspended body. Its virtual record contains the callee, the
/// binding returned by `start`, the resume pc and the body registers in order.
pub struct Suspension {
    /// Positional arguments start at register zero. All other entry registers
    /// are nil, except an optional receiver which the body must not read.
    pub params: usize,
    pub receiver: Option<usize>,
    /// `start(lang, callee_word, expected_proto, next_word)`: check the actual
    /// call and iteration protocol without effects. A borrowed binding word,
    /// zero on failure. The callee keeps the binding through the loop.
    pub start: unsafe extern "C" fn(*mut u8, u64, *const u8, u64) -> u64,
    pub of: Arc<dyn RecordKind>,
}

/// Loops over sequences by index, which native code steps in place (`Lang::JIT_SEQUENCE`, for
/// `IterNext`): their elements are those [`ElemSpec::get`] reads.
pub struct SequenceSpec<L: super::Lang> {
    /// The length (`F64`) of the sequence whose value is at the address given, else to the block.
    pub len: fn(&mut lumen_codegen::FunctionBuilder<'_>, lumen_codegen::Value, lumen_codegen::Block) -> lumen_codegen::Value,
    /// `at(fb, v, index, past, miss)`: the word of the element at the index (`F64`) of the sequence whose
    /// value is at `v`, without a look at its length. To `past` where no element is kept there, which its
    /// length then tells to be the end or not.
    pub at: ElementFn,
    /// `len` in code for this process only.
    pub len_native: LengthFn,
    /// The registers of an instruction that starts a loop over the value in the second one: the
    /// first one of its iterator.
    pub start: fn(&super::Insn) -> Option<(u8, u8)>,
    /// Guards that the loop over the value in the slot at `v` steps by index: `(fb, view, pins, v,
    /// miss)`. They may rest on what the language held, with what keeps that added to the pins.
    /// `None`, emitting nothing, when it cannot tell.
    pub steps: SequenceFn<L>,
    /// The first register of the iterator that an instruction closes before it is done.
    pub close: fn(&super::Insn) -> Option<u8>,
    /// Guards that closing one that steps by index does nothing: `(fb, view, pins, miss)`.
    pub closes: CloseFn<L>,
    /// `next(lang, at, to)`: step the iterator at `at` without running code. 1 with the element at
    /// `to`, 0 with the default value there once it is done, 2, changing nothing, when it takes
    /// [`Lang::next_value`](super::Lang::next_value), 3 with the default value there when the loop asks it itself
    /// ([`Lang::asks`](super::Lang::asks)).
    pub next: Option<unsafe extern "C" fn(*mut u8, *mut u8, *mut u8) -> u32>,
    /// Guards that a loop over a list the language just made ([`RecordMake::list`]) steps by index:
    /// as `closes`.
    pub usual: CloseFn<L>,
    /// The steps through the characters of a text.
    pub text: Option<TextSteps>,
    /// The registers that an instruction puts the first elements of a sequence in, the first one and
    /// how many, the default value where there is none, and the register of the sequence.
    pub unpack: fn(&super::Insn) -> Option<(u8, u8, u8)>,
    /// The registers of an instruction that adds the elements of the value in the second one to the list
    /// in the first one.
    pub extend: fn(&super::Insn) -> Option<(u8, u8)>,
    /// Spread the receiver into a new list in one call, giving an owned word or the hole
    /// with nothing changed. A last use of an owned temporary may hand over its storage
    /// if the language also proves at run time that nobody else holds it.
    pub copy: Option<fn(bool) -> WordFn>,
    /// The register of the list that an instruction adds values to, that of the first of them, and how many.
    pub append: fn(&super::Insn) -> Option<(u8, u8, u8)>,
    /// What makes a list of so many elements, with room for more when it `grows`.
    pub list: fn(usize, bool) -> Arc<dyn RecordKind>,
    /// `given(lang, call, this, list)`: what `call` gives for the elements of `list`; the hole, having
    /// changed nothing, also where it cannot take them as they are.
    pub given: unsafe extern "C" fn(*mut u8, ManyFn, u64, u64) -> u64,
    /// `entry(lang, over, position, pair, to)`: a step of a loop that goes over the entries of the
    /// value in the word `over`, which its position, a negative number, tells: the next position,
    /// with the word of the element at `to` (with `pair`, the words of the two values its element is
    /// made of), which the entry keeps; 0 when there is none, a NaN when it takes the op's helper. It
    /// changes nothing.
    pub entry: Option<EntryFn>,
    /// `step(fb, over, position, pair, on, miss)`: `entry` in place, leaving for `on` with the words of
    /// the element (zeros where there is none) and the next position, or, having changed nothing, for
    /// `miss`. The emitted code is for this process only.
    pub step: Option<StepFn>,
    /// `start_entries(lang, over)`: the position where a loop over the value in the word `over` starts
    /// when it goes over its entries, a NaN when it does not.
    pub start_entries: Option<unsafe extern "C" fn(*mut u8, u64) -> f64>,
    /// Guards that a loop over an iterator the language just made is what [`RecordKind::loops`] tells: as
    /// `closes`.
    pub usual_entries: CloseFn<L>,
    /// Whether the elements from a negative position on are made of two values each.
    pub pairs: fn(f64) -> bool,
    /// What those are.
    pub pair: fn() -> Arc<dyn RecordKind>,
}

/// [`SequenceSpec::len`].
pub type LengthFn = fn(&mut lumen_codegen::FunctionBuilder<'_>, lumen_codegen::Value, lumen_codegen::Block) -> lumen_codegen::Value;

/// [`SequenceSpec::at`].
pub type ElementFn = fn(
    &mut lumen_codegen::FunctionBuilder<'_>,
    lumen_codegen::Value,
    lumen_codegen::Value,
    lumen_codegen::Block,
    lumen_codegen::Block,
) -> lumen_codegen::Value;

/// [`SequenceSpec::entry`].
pub type EntryFn = unsafe extern "C" fn(*mut u8, u64, f64, u32, *mut u64) -> f64;

/// [`SequenceSpec::text`].
#[derive(Clone, Copy)]
pub struct TextSteps {
    /// The tag of a text.
    pub tag: u8,
    /// `at(fb, view, text, index, past, miss)`: the word of the character at `index` of the text in the word
    /// `text`, which the language keeps, where the next one is at the index behind it. To `past` behind the
    /// last one.
    pub at: fn(&mut lumen_codegen::FunctionBuilder<'_>, *const u8, [lumen_codegen::Value; 2], lumen_codegen::Block, lumen_codegen::Block) -> Option<lumen_codegen::Value>,
}

/// [`SequenceSpec::step`].
pub type StepFn = fn(
    &mut lumen_codegen::FunctionBuilder<'_>,
    lumen_codegen::Value,
    lumen_codegen::Value,
    bool,
    lumen_codegen::Block,
    lumen_codegen::Block,
);

/// [`SequenceSpec::closes`].
pub type CloseFn<L> =
    for<'f> fn(&mut lumen_codegen::FunctionBuilder<'f>, &<L as super::Lang>::JitView, &mut Vec<Rc<dyn std::any::Any>>, lumen_codegen::Block) -> Option<()>;

/// [`SequenceSpec::steps`].
pub type SequenceFn<L> = for<'f> fn(
    &mut lumen_codegen::FunctionBuilder<'f>,
    &<L as super::Lang>::JitView,
    &mut Vec<Rc<dyn std::any::Any>>,
    lumen_codegen::Value,
    lumen_codegen::Block,
) -> Option<()>;

/// Tables native code indexes inline (`Lang::JIT_TABLE`): `GetIndex` / `SetIndex` with a key in
/// the array part and `Len`, each behind guards that fall back to the op's helper (the
/// interpreter's semantics) when one fails. Offsets are from a table value's handle pointer;
/// they are functions because a language may have to measure a layout Rust does not fix.
#[derive(Clone, Copy, Debug)]
pub struct TableSpec {
    /// The tag of table values (a handle payload).
    pub tag: u8,
    /// The `u16` borrow state of the handle's box (`heap::GcBox::BORROW_OFFSET`: 0 free,
    /// `heap::BORROW_MUT` borrowed mutably): inline reads need it below `BORROW_MUT`, inline
    /// writes need it free.
    pub borrow: Option<fn() -> i32>,
    /// Fields that must be zero for an inline write (a frozen flag).
    pub write_ok: &'static [Zero],
    /// Fields that must also be zero for one where the table has the empty value (no metatable, so no
    /// `__newindex`).
    pub fresh_ok: &'static [Zero],
    /// Fields that must be zero for an inline read that finds no element to give the empty
    /// value (no metatable, so no `__index`). A read that finds an element returns it whatever
    /// these hold.
    pub miss_ok: &'static [Zero],
    pub array: Option<ArraySpec>,
    pub len: Option<LenSpec>,
    pub field: Option<FieldSpec>,
}

/// `GetField` / `SetField` of a table through the site's inline cache ([`TableSpec::field`]).
/// The table's entries are a vector of `entry_size`-byte entries (its data pointer word at
/// `entries()`, its `usize` length at `count()`), each with a key value at `key` and a value at
/// `val`. The site's first cache cell (`Lang::Ic`, a `u32`) holds `k + 1` once entry `k` was
/// found to hold the constant key; native code takes entry `k` when its key is bit for bit the
/// constant (tag and handle word; constants with counted handles only). A miss runs the helper,
/// which refreshes the cell.
#[derive(Clone, Copy, Debug)]
pub struct FieldSpec {
    pub entries: fn() -> i32,
    pub count: fn() -> i32,
    pub entry_size: i32,
    pub key: i32,
    pub val: i32,
    /// Fields an inline write zeroes (caches of what the table holds, such as known-absent
    /// metamethods).
    pub write_clear: &'static [Zero],
}

/// Where a `Vec` keeps its data pointer and its length (offsets of words, measured: Rust does
/// not fix the layout), for [`FieldSpec`] offsets.
pub fn vec_layout() -> (i32, i32) {
    let (data, len) = crate::table::ordered_map::vec_layout();
    (data as i32, len as i32)
}

/// A field a guard requires to be zero ([`TableSpec`]).
#[derive(Clone, Copy, Debug)]
pub struct Zero {
    pub offset: fn() -> i32,
    pub width: Width,
}

/// The width of a [`Zero`] field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Width {
    U8,
    U32,
    U64,
}

/// The array part of a table ([`TableSpec::array`]): a `table::PackedVec` of NaN-boxed words at
/// `vec()`; element `k` holds key `base + k` (an integer, or a number with an integral value).
/// Inside its length every key reads and writes the element: an absent element is the hole
/// word (and writing the empty value writes it).
#[derive(Clone, Copy, Debug)]
pub struct ArraySpec {
    pub vec: fn() -> i32,
    pub base: i64,
    pub words: PackFns,
}

/// The new list of an element walk that native code runs in place (`EachOp::lists`): it leaves the
/// words of the elements in memory of the language, which makes the list of them at the end.
#[derive(Clone, Copy, Debug)]
pub struct EachList {
    /// `room(lang, receiver, n)`: memory for `n` words until the next call, or null when the walk of
    /// this receiver gives something other than an ordinary new list, or runs code to find out.
    /// `receiver` points to the value.
    pub room: unsafe extern "C" fn(*mut u8, *const u8, f64) -> *mut u64,
    /// `list(lang, n)`: the handle of a new list of the first `n` of them, which it adds references
    /// to.
    pub list: unsafe extern "C" fn(*mut u8, usize) -> u64,
}

/// A NaN-boxed word encoding (`value::PackSpec`) as native code uses it: the layout it converts
/// inline (numbers, the hole, booleans and counted handles whose `by_tag` word is their own),
/// and leaf functions for the rest. Build it with [`PackFns::of`].
#[derive(Clone, Copy, Debug)]
pub struct PackFns {
    pub layout: PackLayoutInfo,
    /// The word of a clone of the value at the pointer.
    pub pack: unsafe extern "C" fn(*const u8) -> u64,
    /// The word of the value at the pointer, which goes on to own what the word holds. None when some
    /// words hold more than the value has.
    pub word: Option<unsafe extern "C" fn(*const u8) -> u64>,
    /// Write a clone of the value a word holds to the (uninitialized) value at the pointer.
    pub unpack: unsafe extern "C" fn(u64, *mut u8),
    /// Release whatever a word owns.
    pub release: unsafe extern "C" fn(u64),
}

unsafe extern "C" fn pack_word<P: PackSpec>(v: *const u8) -> u64
where
    P::Value: Clone,
{
    let p = std::mem::ManuallyDrop::new(Packed::<P>::pack((*(v as *const P::Value)).clone()));
    p.bits()
}

unsafe extern "C" fn word_of_value<P: DirectPack>(v: *const u8) -> u64 {
    Packed::<P>::bits_of(&*v.cast())
}

unsafe extern "C" fn unpack_word<P: PackSpec>(bits: u64, out: *mut u8) {
    let p = std::mem::ManuallyDrop::new(Packed::<P>::from_bits(bits));
    std::ptr::write(out as *mut P::Value, p.unpack());
}

unsafe extern "C" fn release_word<P: PackSpec>(bits: u64) {
    drop(Packed::<P>::from_bits(bits));
}

impl PackFns {
    /// The functions of encoding `P`, whose values are the language's values.
    pub const fn of<P: PackSpec>() -> PackFns
    where
        P::Value: Clone,
    {
        PackFns {
            layout: P::LAYOUT,
            pack: pack_word::<P>,
            word: None,
            unpack: unpack_word::<P>,
            release: release_word::<P>,
        }
    }

    /// [`PackFns::of`] an encoding whose words can borrow what a value holds.
    pub const fn direct<P: DirectPack>() -> PackFns
    where
        P::Value: Clone,
    {
        PackFns { word: Some(word_of_value::<P>), ..Self::of::<P>() }
    }
}


/// Element access whose fast path a language emits as IR itself (`Lang::JIT_ELEM`), for
/// element storage the generic [`ArraySpec`] does not describe. `GetIndex` / `SetIndex` whose
/// key is a number call the emitters; every guard they emit branches to `miss` (the op's helper
/// runs the interpreter's semantics), and nothing is written before the last guard.
#[derive(Clone, Copy)]
pub struct ElemSpec {
    /// `get(fb, obj, index, miss)`: `obj` the address of the indexed value (any tag), `index` an
    /// `F64`; returns the element's word in the encoding `words` (borrowed: nothing retained).
    pub get: ElemGetFn,
    /// `set_num(fb, obj, index, n, miss)`: overwrite the element with the number `n` (`F64`).
    pub set_num: Option<ElemSetFn>,
    /// `get` for code that runs in this process only: it may embed addresses of the running
    /// process's memory (for example a table of element views). Used instead of `get` unless
    /// the code is compiled ahead of time.
    pub get_native: Option<ElemGetFn>,
    /// `set_num` for code that runs in this process only (see `get_native`).
    pub set_num_native: Option<ElemSetFn>,
    /// `get_view(fb, obj, index, kind, miss)`: only the case `get_native` adds to `get`, for a
    /// site that saw nothing else ([`Lang::jit_elem_class`] gave only [`ElemClass::View`]);
    /// with the kinds it saw. Code for this process only, like `get_native`.
    pub get_view: Option<ElemViewGetFn>,
    /// `set_num` of the same views (see `get_view`).
    pub set_num_view: Option<ElemViewSetFn>,
    /// `set_num_view` of one kind in two steps.
    pub view_ref: Option<ElemViewRef>,
    /// A store of any value over an element `get` reads.
    pub plain: Option<ElemPlainRef>,
    /// The store of a new element right behind the last one of a list or in a hole, as a call with the list, the
    /// value and the index ([`super::Lang::jit_elem_grows`]).
    pub append: Option<WordFn>,
    /// The read of the element under any key, as a call with the container and the key.
    pub get_key: Option<WordFn>,
    /// The read of a character of a text ([`ElemClass::Text`]), as a call with the text and the index.
    pub text: Option<WordFn>,
    /// The store of any value under any key, as a call with the container, the value and the key.
    /// It needs the ordinary store where the element was a value with a handle.
    pub set_key: Option<WordFn>,
    /// That store of any value over any other, or where there was none. It gives what was under the
    /// key, which is the caller's then.
    pub put: Option<WordFn>,
    pub words: PackFns,
    /// The tags of values with elements the emitters find; they send every other one to `miss`.
    pub tags: u64,
}

/// What container an element access found ([`Lang::jit_elem_class`]), sampled per site so
/// native code tries only the paths the site needed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElemClass {
    /// Neither fast path applies.
    Other,
    /// The elements [`ElemSpec::get`] reads.
    Ordinary,
    /// A view onto raw memory of this kind, which only the process-local emitters read.
    View(u8),
    /// The characters of a text, which [`ElemSpec::text`] reads.
    Text,
}

/// The kinds of views ([`ElemClass::View`]) an element access saw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewKinds(u16);

impl ViewKinds {
    /// It may see any.
    pub const ANY: ViewKinds = ViewKinds(0);
    /// Kinds that are told apart; one of the others stands for any.
    const TOLD: u32 = 11;

    pub(super) fn bit(kind: u8) -> u16 {
        1 << u32::from(kind).min(Self::TOLD)
    }

    fn of(sample: Sample) -> ViewKinds {
        let bits = (sample >> FB_KINDS) as u16;
        ViewKinds(if bits >> Self::TOLD == 0 { bits } else { 0 })
    }

    pub fn has(self, kind: u8) -> bool {
        self == ViewKinds::ANY || self.0 & Self::bit(kind) != 0
    }

    /// The kind, when it is one.
    pub fn only(self) -> Option<u8> {
        self.0.is_power_of_two().then(|| self.0.trailing_zeros() as u8)
    }

    fn covers(self, o: ViewKinds) -> bool {
        self == ViewKinds::ANY || o != ViewKinds::ANY && o.0 & !self.0 == 0
    }
}

/// An emitter of [`ElemSpec::get_view`].
pub type ElemViewGetFn = for<'f> fn(
    &mut lumen_codegen::FunctionBuilder<'f>,
    lumen_codegen::Value,
    lumen_codegen::Value,
    ViewKinds,
    lumen_codegen::Block,
) -> lumen_codegen::Value;

/// An emitter of [`ElemSpec::set_num_view`].
pub type ElemViewSetFn = for<'f> fn(
    &mut lumen_codegen::FunctionBuilder<'f>,
    lumen_codegen::Value,
    lumen_codegen::Value,
    lumen_codegen::Value,
    ViewKinds,
    lumen_codegen::Block,
);

/// Accesses of the element a number names in the value at an address, by calls that run no code
/// and change nothing but caches ([`super::Lang::JIT_LEAF_ELEM`]). Their first arguments: the
/// `*mut L`, the address of the value, the index.
#[derive(Clone, Copy)]
pub struct ElemLeaf {
    /// Bring the caches for the view up to date whose handle word is given, if it is one.
    pub fill: unsafe extern "C" fn(*mut u8, u64),
    /// [`ElemLeaf::get`] of what is no view: the hole for one. Changes nothing.
    pub plain: unsafe extern "C" fn(*mut u8, *const u8, f64) -> u64,
    /// The word of the element in the packed layout of [`ElemSpec::words`], borrowed, or the
    /// layout's hole when the read needs code, or the value is not a view of the kind given last
    /// ([`ElemLeaf::ANY`]: any value will do).
    pub get: unsafe extern "C" fn(*mut u8, *const u8, f64, u32) -> u64,
    /// The address [`ElemViewRef::put`] stores at in a view of the kind given last, where a store
    /// that changes nothing may write to memory nobody reads. Null for any other store.
    pub at: unsafe extern "C" fn(*mut u8, *const u8, f64, u32) -> *mut u8,
    /// The memory of those caches.
    pub writes: &'static [lumen_codegen::ir::AliasClass],
}

impl ElemLeaf {
    pub const ANY: u32 = u32::MAX;

    pub(crate) fn effects(&self) -> lumen_codegen::CallEffects {
        let writes = self.writes.iter().fold(lumen_codegen::ir::AliasSet::NONE, |s, &c| s.with(c));
        lumen_codegen::CallEffects::writes(writes)
    }
}

/// A store of a number into a view of a known kind, the guards apart from the store.
#[derive(Clone, Copy)]
pub struct ElemViewRef {
    /// `at(fb, obj, index, kind, miss)`: the address of the element, which `put` may overwrite.
    /// Views may share it, no other memory does.
    pub at: for<'f> fn(
        &mut lumen_codegen::FunctionBuilder<'f>,
        lumen_codegen::Value,
        lumen_codegen::Value,
        u8,
        lumen_codegen::Block,
    ) -> lumen_codegen::Value,
    /// `put(fb, at, n, kind)`: the element becomes the number `n` (`F64`).
    pub put: for<'f> fn(&mut lumen_codegen::FunctionBuilder<'f>, lumen_codegen::Value, lumen_codegen::Value, u8),
}

/// A store of any word over an element, the guards apart from the store.
#[derive(Clone, Copy)]
pub struct ElemPlainRef {
    /// `at(fb, obj, index, miss)`: where the element's word is (encoding [`ElemSpec::words`]), which
    /// the reference to another value may move into and whose own is then to be released. Changes
    /// nothing that shows: at most it ends a proof that the storage keeps about its elements.
    pub at: ElemGetFn,
    pub class: lumen_codegen::ir::AliasClass,
}

/// An emitter of [`ElemSpec::get`].
pub type ElemGetFn = for<'f> fn(&mut lumen_codegen::FunctionBuilder<'f>, lumen_codegen::Value, lumen_codegen::Value, lumen_codegen::Block) -> lumen_codegen::Value;

/// An emitter of [`ElemSpec::set_num`].
pub type ElemSetFn = for<'f> fn(
    &mut lumen_codegen::FunctionBuilder<'f>,
    lumen_codegen::Value,
    lumen_codegen::Value,
    lumen_codegen::Value,
    lumen_codegen::Block,
);

impl ElemSpec {
    /// The read emitter for code compiled ahead of time (`aot`) or for this process.
    pub fn get_fn(&self, aot: bool) -> ElemGetFn {
        match self.get_native {
            Some(native) if !aot => native,
            _ => self.get,
        }
    }

    /// The store emitter for code compiled ahead of time (`aot`) or for this process.
    pub fn set_num_fn(&self, aot: bool) -> Option<ElemSetFn> {
        match self.set_num_native {
            Some(native) if !aot => Some(native),
            _ => self.set_num,
        }
    }
}

/// Field access (`GetField` / `SetField`) a language emits as IR from the site's inline cache
/// (`Lang::JIT_FIELD`), for objects the generic [`TableSpec`] does not describe.
#[derive(Clone, Copy)]
pub struct IcFieldSpec<I: 'static> {
    /// `get(fb, cells, obj, miss)`: `cells` the site's cache cells (see [`FieldSet`]), `obj` the
    /// address of the receiver value (any tag). `Some` word (encoding `words`, borrowed: nothing
    /// retained) of the field the cells resolve at compile time, every guard branching to `miss`
    /// and nothing written before the last; `None`, emitting nothing, when they resolve nothing
    /// to inline.
    pub get: for<'f> fn(
        &mut lumen_codegen::FunctionBuilder<'f>,
        *const std::cell::Cell<I>,
        lumen_codegen::Value,
        lumen_codegen::Block,
    ) -> Option<lumen_codegen::Value>,
    pub words: PackFns,
    /// The tags of receivers `get` and `set` find fields of; they send every other one to `miss`.
    pub tags: u64,
    /// `values(view, cells)`: the values of the field that the `cells` find, where the language keeps account of
    /// them: code may write one of another tag only by a call then. `view` is the [`Lang::JitView`].
    pub values: Option<fn(*const u8, *const std::cell::Cell<I>) -> FieldValues>,
    /// As `get`, for a field that a function computes: the word of that function, which the read calls
    /// with the receiver. `None`, emitting nothing, when the cells tell of none.
    pub getter: Option<for<'f> fn(
        &mut lumen_codegen::FunctionBuilder<'f>,
        *const std::cell::Cell<I>,
        lumen_codegen::Value,
        lumen_codegen::Block,
    ) -> Option<lumen_codegen::Value>>,
    /// Whether the site saw more receivers than its `cells` keep.
    pub full: fn(*const std::cell::Cell<I>) -> bool,
    /// Whether a read or store that the site saw runs code.
    pub calls: fn(*const std::cell::Cell<I>) -> bool,
    /// How many kinds of objects they know.
    pub kinds: fn(*const std::cell::Cell<I>) -> usize,
    /// `key(view, proto, k)`: the word of the name that constant `k` of the prototype at `proto` is,
    /// for [`ElemSpec::get_key`] to read a field of any receiver by, and what keeps it.
    pub key: Option<fn(*const u8, *const u8, usize) -> Option<(u64, Pin)>>,
    /// Fields read as a number computed from the receiver (JS `length`), see [`FieldNum`]. The `cells` never
    /// know receivers it is computed from, only others that have such a field.
    pub num: Option<FieldNum>,
    /// `SetField` stores, see [`FieldSet`].
    pub set: Option<FieldSet<I>>,
}

/// The values that code may write in a place of which the language keeps account.
#[derive(Clone, Debug)]
pub struct MayWrite {
    /// The bits of their tags.
    pub tags: u64,
    /// Numbers only where they are integers of 32 bits, and not negative zero: of a language whose words
    /// have numbers as their bits.
    pub whole: bool,
    /// The addresses of the `u16` with the bits of each that `tags` has in common, which get more in time.
    /// Without any, `tags` will do.
    pub now: Vec<usize>,
}

impl MayWrite {
    pub const ANY: MayWrite = MayWrite { tags: u64::MAX, whole: false, now: Vec::new() };
    pub const NONE: MayWrite = MayWrite { tags: 0, whole: false, now: Vec::new() };
    /// The bit in what `now` tells, above those of all tags, that there are numbers which `whole` leaves out.
    /// Where it is, that of numbers is as well.
    pub const BROKEN: u32 = 12;

    pub fn is_any(&self) -> bool {
        self.tags == u64::MAX
    }

    /// Those that may be written in `other` as well.
    pub fn and(mut self, other: MayWrite) -> MayWrite {
        self.tags &= other.tags;
        self.whole |= other.whole;
        self.now.extend(other.now);
        self
    }
}

/// The values of a field (see [`IcFieldSpec::values`]).
#[derive(Clone, Debug)]
pub struct FieldValues {
    /// The bits of the tags of those there are, for as long as all holds that the unit takes for given.
    pub reads: Option<u64>,
    /// The numbers among those are what [`MayWrite::whole`] allows.
    pub whole: bool,
    /// Those that code may write over another one, or give an object that gets the field.
    pub writes: MayWrite,
    pub adds: MayWrite,
}

impl FieldValues {
    /// Nobody keeps account of them.
    const FREE: FieldValues = FieldValues { reads: None, whole: false, writes: MayWrite::ANY, adds: MayWrite::ANY };
    /// Nothing is known.
    const UNKNOWN: FieldValues = FieldValues { reads: None, whole: false, writes: MayWrite::NONE, adds: MayWrite::NONE };
}

impl<I: 'static> IcFieldSpec<I> {
    /// How to compute the field that constant `k` of the prototype at `proto` names, for a read whose
    /// receivers were `seen` (`None`: the code is for any process), and the tags of the receivers to do it for.
    fn number(&self, proto: *const u8, k: usize, seen: Option<Receivers>) -> Option<(FieldNumFn, u64)> {
        let num = self.num.filter(|n| (n.key)(proto, k))?;
        let tags = match seen {
            Some(s) if s.others != (s.views || s.lists) => if s.others { num.tags & !self.tags } else { num.tags & self.tags },
            _ => num.tags,
        };
        Some((num.get_fn(seen), tags))
    }

    /// `get`, and `number` for receivers that the `cells` know nothing of.
    fn read(
        &self, fb: &mut lumen_codegen::FunctionBuilder<'_>, cells: *const std::cell::Cell<I>, number: Option<FieldNumFn>,
        obj: lumen_codegen::Value, miss: lumen_codegen::Block,
    ) -> Option<lumen_codegen::Value> {
        let Some(number) = number else { return (self.get)(fb, cells, obj, miss) };
        let (other, got) = (fb.create_block(), fb.create_block());
        let word = fb.append_block_param(got, lumen_codegen::Type::I64);
        if let Some(w) = (self.get)(fb, cells, obj, other) {
            fb.jump(got, &[w]);
            fb.switch_to_block(other);
        }
        let n = number(fb, obj, miss);
        let w = fb.convert(lumen_codegen::ConvOp::Bitcast, lumen_codegen::Type::I64, n);
        fb.jump(got, &[w]);
        fb.switch_to_block(got);
        Some(word)
    }
}

/// Memory holding a value that a language finds from a site's inline cache and native code
/// reads or overwrites in place (`Lang::JIT_SLOT_FIELD` for `GetField` / `SetField`,
/// `Lang::JIT_SLOT_GLOBAL` for `GetGlobal`). Emitters get `cells` (the site's
/// first way, see [`IcSites`](crate::exec::IcSites)), `name` (the address of the key constant) and
/// `obj` (a field op's receiver value address, any tag; a global op's: the running closure's
/// upvalue array); every guard branches to `miss` (the op's helper runs). They return the
/// address of the value, or `None`, emitting nothing, when the cells resolve nothing to inline.
#[derive(Clone, Copy)]
pub struct SlotSpec<I: 'static> {
    pub layout: SlotLayout,
    /// The alias class of the memory the emitters address (`AliasClass::HEAP` when they use
    /// no finer classes): a word store to it then leaves what they read of the object's
    /// structure known.
    pub class: lumen_codegen::ir::AliasClass,
    /// The value a read copies (borrowed).
    pub get: Option<SlotFn<I>>,
    /// The existing value a store overwrites. A [`SlotLayout::Value`] store takes the helper
    /// when the release of the old value would drop it (its last reference); a
    /// [`SlotLayout::Word`] store releases it through the encoding's `release`. An emitter may
    /// write only what stays correct when the helper then runs the op (a version tag reset).
    pub set: Option<SlotFn<I>>,
}

/// How the memory a [`SlotSpec`] emitter finds holds its value.
#[derive(Clone, Copy)]
pub enum SlotLayout {
    /// One word of this NaN-boxed encoding (8 bytes).
    Word(PackFns),
    /// A `Lang::Value` (16 bytes: the tag byte, the payload at 8).
    Value,
}

/// The access at a live field cache. A call hint affects which fast
/// paths are worth emitting. It does not prove anything about the value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotAccess {
    Read,
    ReadCallee,
    Write,
}

/// A relocatable slot lookup for [`Lang::AOT_SLOT_FIELD`]. The first
/// value is the runtime address of the site's cache cells, the second is
/// the receiver slot. Validate the current cache and object on every use.
/// A write must additionally guard mutability and exclusive storage. Return
/// the value address (using [`SlotSpec`]'s layout and alias class), branch
/// to `miss` before side effects, or decline without emitting instructions.
pub type LiveSlotFn = for<'f> fn(
    &mut lumen_codegen::FunctionBuilder<'f>,
    lumen_codegen::Value,
    lumen_codegen::Value,
    SlotAccess,
    lumen_codegen::Block,
) -> Option<lumen_codegen::Value>;

/// What native code need not look for when it reads or writes a value, for as long as the word at
/// `flag` is 1 ([`Given::steady`]).
#[derive(Clone, Copy, Debug)]
pub struct Steady {
    pub what: Known,
    flag: *const u32,
}

/// What is known of a place that holds a value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Known {
    /// The word of the value, in the packed layout of [`Lang::JIT_FIELD`].
    Word(u64),
    /// The address of that word, which code reads and may write over.
    Place(usize),
    /// Reading it calls the function of this word, with what it is read from for the receiver.
    Getter(u64),
}

impl Known {
    /// The word that code will know for the value.
    pub fn word(self) -> Option<u64> {
        if let Known::Word(word) = self { Some(word) } else { None }
    }
}

impl Steady {
    /// Guard that the place still holds it, else branch to `miss`.
    pub fn guard(&self, fb: &mut lumen_codegen::FunctionBuilder<'_>, miss: lumen_codegen::Block) {
        let at = fb.iconst(crate::exec::native::PTR, self.flag as i64);
        steady_guard(fb, at, miss);
    }
}

/// Guard that what the flag at `at` ([`crate::heap::GcBox::watch`]) belongs to has not changed.
pub fn steady_guard(fb: &mut lumen_codegen::FunctionBuilder<'_>, at: lumen_codegen::Value, miss: lumen_codegen::Block) {
    let same = steady_holds(fb, at);
    fb.guard(same, miss);
}

/// Whether what the flag at `at` belongs to has not changed.
fn steady_holds(fb: &mut lumen_codegen::FunctionBuilder<'_>, at: lumen_codegen::Value) -> lumen_codegen::Value {
    let flags = lumen_codegen::MemFlags::new(STEADY_CLASS).notrap();
    let on = fb.load_with(lumen_codegen::MemKind::I32, at, 0, flags);
    let one = fb.iconst(lumen_codegen::Type::I32, 1);
    fb.icmp(lumen_codegen::IntCC::Eq, on, one)
}

/// The pointer of a closure to its captured values. Neither it nor they change while the closure
/// lives.
pub const CLOSURE_CLASS: lumen_codegen::ir::AliasClass = lumen_codegen::ir::AliasClass(11);

/// The flags of [`Steady`] values. What may change something that is taken for given writes them.
pub const STEADY_CLASS: lumen_codegen::ir::AliasClass = lumen_codegen::ir::AliasClass(29);

/// [`Lang::JIT_KIND_FIELD`]: `(view, p, pc)`. Gives the tag of the values.
pub type KindFieldFn<L> = fn(&<L as Lang>::JitView, &crate::bytecode::Proto<L>, usize) -> Option<(u8, Steady)>;

/// [`Lang::JIT_STEADY_FIELD`]: `(view, object, p, k)`, the object as a word.
pub type SteadyFieldFn<L> = fn(&<L as super::Lang>::JitView, u64, &crate::bytecode::Proto<L>, usize) -> Option<Steady>;

/// [`Lang::JIT_STEADY_CELL`]: `(view, cell)`, the cell as a word.
pub type SteadyCellFn<L> = fn(&<L as super::Lang>::JitView, u64) -> Option<Steady>;

/// The words [`Lang::jit_bind`] gave for a callee native code runs in place.
#[derive(Clone, Copy)]
pub enum Bound {
    At(lumen_codegen::Value),
    /// The first of them, which is all that a function takes that is called without telling the language
    /// ([`LateFrames::plain`]).
    First(lumen_codegen::Value),
    /// Those of the one function the code is for, which its unit keeps.
    Known(*const [u64; CALL_WORDS]),
}

/// What [`Lang::JIT_GLOBAL_GET`] reads.
#[derive(Clone, Copy)]
pub enum GlobalAt {
    /// The guards are there.
    Known(Known),
    Word(lumen_codegen::Value),
    /// The value itself, at an address and an offset.
    At(lumen_codegen::Value, i32),
}

/// Where a `SetGlobal` stores.
#[derive(Clone, Copy)]
pub enum GlobalPlace {
    /// The value is at an address and an offset.
    Value(lumen_codegen::Value, i32),
    /// Its word is at an address, one like those of [`Lang::JIT_SLOT_FIELD`].
    Word(lumen_codegen::Value),
}

/// [`Lang::JIT_GLOBAL_SET`]: `(fb, view, pins, p, pc, lang, words, miss)`.
pub type GlobalSetFn<L> = for<'f, 'p> fn(
    &mut lumen_codegen::FunctionBuilder<'f>,
    &<L as super::Lang>::JitView,
    &mut Vec<Rc<dyn std::any::Any>>,
    &'p crate::bytecode::Proto<L>,
    usize,
    lumen_codegen::Value,
    Bound,
    lumen_codegen::Block,
) -> Option<GlobalPlace>;

/// [`Lang::JIT_GLOBAL_GET`]: `(fb, view, pins, p, pc, lang, words, miss)`.
pub type GlobalGetFn<L> = for<'f, 'p> fn(
    &mut lumen_codegen::FunctionBuilder<'f>,
    &<L as super::Lang>::JitView,
    &mut Vec<Rc<dyn std::any::Any>>,
    &'p crate::bytecode::Proto<L>,
    usize,
    lumen_codegen::Value,
    Option<Bound>,
    lumen_codegen::Block,
) -> Option<GlobalAt>;

/// An emitter of [`SlotSpec`]: `(fb, cells, name, obj, miss) -> address`.
pub type SlotFn<I> = for<'f> fn(
    &mut lumen_codegen::FunctionBuilder<'f>,
    *const std::cell::Cell<I>,
    *const u8,
    lumen_codegen::Value,
    lumen_codegen::Block,
) -> Option<lumen_codegen::Value>;

/// `SetField` stores a language emits from the site's cache cells (`cells`: the first way of a copy
/// of the site, see [`IcCopies`](crate::exec::IcCopies)), into `obj` (the address of the
/// receiver value, any tag). Every guard branches to `miss`, nothing is written before the last,
/// and an emitter that finds nothing in the cells it can store through emits nothing and returns
/// `None` or `false`. Between a store through `plain_ref` and `create` a store of any value over
/// an existing field goes through `Lang::JIT_SLOT_FIELD`'s `set` (a [`SlotSpec`]).
#[derive(Clone, Copy)]
pub struct FieldSet<I: 'static> {
    /// `plain_ref(fb, cells, obj, miss)`: where an existing field whose value needs no release
    /// is held, for `plain_put`; emits reads only. While nothing but `plain_put` writes, the
    /// address stays good and is the field of no other key constant and no element.
    pub plain_ref: for<'f> fn(
        &mut lumen_codegen::FunctionBuilder<'f>,
        *const std::cell::Cell<I>,
        lumen_codegen::Value,
        lumen_codegen::Block,
    ) -> Option<lumen_codegen::Value>,
    /// `plain_put(fb, at, word)`: overwrite the field `plain_ref` found with `word` (encoding
    /// [`IcFieldSpec::words`]), a value that needs no release either.
    pub plain_put: for<'f> fn(&mut lumen_codegen::FunctionBuilder<'f>, lumen_codegen::Value, lumen_codegen::Value),
    /// `adds(view, cells)`: whether the cells have such states.
    pub adds: fn(*const u8, *const std::cell::Cell<I>) -> bool,
    /// `create(fb, view, cells, obj, word, miss)`: add the field as the cells' creation states
    /// record, holding `word` (encoding [`IcFieldSpec::words`]; its reference moves in). `view` is
    /// the [`Lang::JitView`].
    pub create: for<'f> fn(
        &mut lumen_codegen::FunctionBuilder<'f>,
        *const u8,
        *const std::cell::Cell<I>,
        lumen_codegen::Value,
        lumen_codegen::Value,
        lumen_codegen::Block,
    ) -> bool,
    /// `put(lang, obj, word, name, cells)`: store `word` as the field `name` (a word of
    /// [`IcFieldSpec::key`]) of `obj` where that runs no code, and note where it went in the cells. Gives
    /// what the field had, with its reference, or the layout's hole when nothing was stored.
    pub put: unsafe extern "C" fn(*mut u8, u64, u64, u64, *const u8) -> u64,
    /// What `put` writes.
    pub writes: &'static [lumen_codegen::ir::AliasClass],
    /// [`IcFieldSpec::getter`] for a store: the word of the function that it calls with the receiver and
    /// the value.
    pub setter: Option<for<'f> fn(
        &mut lumen_codegen::FunctionBuilder<'f>,
        *const std::cell::Cell<I>,
        lumen_codegen::Value,
        lumen_codegen::Block,
    ) -> Option<lumen_codegen::Value>>,
}

/// A `GetField` key whose value the language computes as a number from the receiver's layout
/// (an array's or a string's `length`).
#[derive(Clone, Copy)]
pub struct FieldNum {
    /// `key(proto, k)`: whether constant `k` of the prototype (`*const Proto<L>`) is such a key.
    pub key: fn(*const u8, usize) -> bool,
    /// The tags of the receivers it is computed for.
    pub tags: u64,
    /// `get(fb, obj, miss)`: the `F64` value for the receiver at address `obj` (any tag), every
    /// guard branching to `miss`.
    pub get: FieldNumFn,
    /// `get` for code that runs in this process only.
    pub get_here: FieldNumFn,
    /// `get` for code that runs in this process only, as [`ElemSpec::get_native`], where the
    /// receiver may be a view ([`super::Lang::jit_is_view`]).
    pub get_native: Option<FieldNumFn>,
    /// `get_native` where only views were seen: what is none goes to `miss`.
    pub get_view: Option<FieldNumFn>,
}

/// An emitter of [`FieldNum`].
pub type FieldNumFn = for<'f> fn(&mut lumen_codegen::FunctionBuilder<'f>, lumen_codegen::Value, lumen_codegen::Block) -> lumen_codegen::Value;

impl FieldNum {
    fn get_fn(&self, seen: Option<Receivers>) -> FieldNumFn {
        let Some(seen) = seen else { return self.get };
        let only = self.get_view.filter(|_| seen.views && !seen.lists && !seen.others);
        only.or(self.get_native.filter(|_| seen.views)).unwrap_or(self.get_here)
    }
}

/// The kinds of receivers that a field read saw.
#[derive(Clone, Copy)]
struct Receivers {
    /// Views ([`super::Lang::jit_is_view`]).
    views: bool,
    /// Others of the tags that fields are found of ([`IcFieldSpec::tags`]).
    lists: bool,
    /// Values of other tags.
    others: bool,
}

impl Receivers {
    const ANY: Self = Receivers { views: true, lists: true, others: true };
}

/// One way of the cache of a direct call site in native code (a site has [`CALL_WAYS`]): a
/// callee value it resolved (its handle word, pinned by a clone so the word cannot come to
/// name another object), that callee's closure and what the language keeps per site
/// ([`Lang::jit_bind`]). A call whose callee has a cached word skips the resolve; any other
/// value binds a way (`h_bind`).
#[repr(C)]
pub struct CallCell<L: Lang> {
    /// The cached callee's handle word (0: nothing bound).
    pub(super) key: u64,
    pub(super) closure: *const super::Closure<L>,
    /// `*Lang::jit_call_epoch()` when the cell was bound.
    pub(super) epoch: u32,
    /// In a site's first way: binds of the site so far; past [`CALL_REBINDS`] a way only moves
    /// on to another closure of its prototype (a megamorphic site resolves the other callees
    /// each call). In the third: the way whose `left` is the oldest. In the fourth: the way a
    /// helper found last, from bit 8 on, and how often in a row.
    pub(super) rebinds: u32,
    /// The handle word of a callee the site moved on from. One that comes back alternates with
    /// others and gets a way of its own.
    pub(super) left: u64,
    pub(super) words: [u64; CALL_WORDS],
    pub(super) pin: L::Value,
}

/// Words a language keeps per bound call site ([`Lang::jit_bind`]).
pub const CALL_WORDS: usize = 4;
/// Rebinds after which a call site stops caching its callee.
pub(super) const CALL_REBINDS: u32 = 16;

/// Ways of a call site's cache.
pub(super) const CALL_WAYS: usize = 4;
/// Times in a row a way behind the first is found before it becomes the first.
pub(super) const CALL_TURNS: u32 = 8;

impl<L: Lang> CallCell<L> {
    /// What native code reads through a way's closure it may read before it knows that the way
    /// holds the callee: whatever pointer it reads there leads to the same page again.
    fn no_closure() -> *const super::Closure<L> {
        #[repr(C, align(16))]
        struct Page([*const Page; Page::WORDS]);
        impl Page {
            const WORDS: usize = 8192 / std::mem::size_of::<*const ()>();
        }
        // SAFETY: nothing writes to the page.
        unsafe impl Sync for Page {}
        static UNBOUND: Page = Page([&raw const UNBOUND; Page::WORDS]);
        const {
            assert!(std::mem::size_of::<super::Closure<L>>() <= 4096 && std::mem::size_of::<Proto<L>>() <= 4096);
            assert!(std::mem::align_of::<super::Closure<L>>() <= 16);
        }
        UNBOUND.0.as_ptr().cast()
    }

    /// Exchange the callees of two ways.
    pub(super) fn trade(&mut self, other: &mut Self) {
        std::mem::swap(&mut self.key, &mut other.key);
        std::mem::swap(&mut self.closure, &mut other.closure);
        std::mem::swap(&mut self.epoch, &mut other.epoch);
        std::mem::swap(&mut self.words, &mut other.words);
        std::mem::swap(&mut self.pin, &mut other.pin);
    }

    /// Forget the callee and hand out its handle.
    fn unbind(&mut self) -> L::Value {
        self.key = 0;
        self.closure = Self::no_closure();
        self.words = [0; CALL_WORDS];
        std::mem::take(&mut self.pin)
    }

    /// The unbound ways of one site.
    pub(super) fn site() -> Box<[Self; CALL_WAYS]> {
        Box::new(std::array::from_fn(|_| CallCell {
            key: 0,
            closure: Self::no_closure(),
            epoch: 0,
            rebinds: 0,
            left: 0,
            words: [0; CALL_WORDS],
            pin: Default::default(),
        }))
    }
}

/// The fast forms of a language's frame hooks for direct calls from native code
/// (`Lang::JIT_FRAME`): leaf functions that do the common case and decline the rest.
#[derive(Clone, Copy, Debug)]
pub struct FrameLeaves {
    /// `enter(lang, words, regs, nargs) -> u32` for the frame native code just pushed at a
    /// bound call site (`words`: the site's [`Lang::jit_bind`] words, `regs`: the frame's
    /// register 0, the function value in the register below it, `nargs` arguments passed).
    /// 0: it did all of `Lang::frame_enter`, and gave the parameters the call did not pass
    /// the empty value. Nonzero: it changed nothing and the generic entry runs. It must not
    /// run code, throw or move the register stack.
    pub enter: unsafe extern "C" fn(*mut u8, *const u64, *mut u8, u32) -> u32,
    /// `leave(lang, regs, ret) -> u32` for the innermost frame about to return in native code
    /// (`regs`: its register 0; `ret`: the register holding its first result, which the leaf
    /// may rewrite, or null when there is none or it is an unboxed number or boolean). 0: it
    /// did all of `Lang::frame_leave`. Nonzero: it changed nothing and the interpreter
    /// finishes the return.
    pub leave: unsafe extern "C" fn(*mut u8, *mut u8, *mut u8) -> u32,
    /// `(word, mask)`: a callee may run in place of its call (`Lang::CALL_FEEDBACK`) only at a
    /// site whose bound word `word` has a bit of `mask` set. `None`: never.
    pub inline: Option<(usize, u64)>,
    /// The same for a callee that fills an object ([`RecordFill`], [`PassedCall::fills`](super::PassedCall::fills)).
    pub fills: Option<FillLeaves>,
}

/// [`FrameLeaves::fills`].
#[derive(Clone, Copy, Debug)]
pub struct FillLeaves {
    pub word: usize,
    pub mask: u64,
    /// The tag of the results that take the place of the object.
    pub result: Option<u8>,
}

/// How native code calls a function without telling the language ([`Lang::frame_enter`]), which
/// hears of the call when code asks that is not native ([`Lang::JIT_LATE`]).
pub struct LateFrames<L: Lang> {
    /// `(callee)`: whether an ordinary call of it makes nothing but lists of its arguments
    /// ([`EntryReg::List`]), so that it may run in place of one. It holds for as long as
    /// [`Lang::jit_call_epoch`] stays.
    pub plain: fn(&crate::bytecode::Proto<L>) -> bool,
    /// `(callee)`: whether it may be called so, one that is `plain`, and then whether it reads its receiver. Its registers hold at entry what [`Lang::jit_entry_reg`] says.
    pub callee: fn(&crate::bytecode::Proto<L>) -> Option<bool>,
    /// `(caller, pc)`: whether the call there may be made so.
    pub site: fn(&crate::bytecode::Proto<L>, usize) -> bool,
    /// `(fb, lang, due)`: count a call, or branch to `due`, having changed nothing, when it has to do more.
    pub count: for<'f> fn(&mut lumen_codegen::FunctionBuilder<'f>, lumen_codegen::Value, lumen_codegen::Block),
    /// Whether what `count` found due comes to nothing. Then the call is counted.
    pub idle: fn(&mut L) -> bool,
    /// `(lang, function, callee, caller, pc)`: [`Lang::frame_enter`] for a call that was counted and
    /// whose registers are in place. The calls around it were told before.
    ///
    /// # Safety
    /// The function is the running one of the innermost frame, whose code is the callee.
    pub enter: unsafe fn(&mut L, &L::Value, &crate::bytecode::Proto<L>, &crate::bytecode::Proto<L>, usize),
}

/// How far the value is behind the address that an `Rc<A>` is.
pub fn rc_value<A>() -> i64 {
    layout::rc_value::<A>().into()
}

/// How far the strong count of an `Rc` is behind the address that this is.
pub fn rc_strong() -> Option<usize> {
    static AT: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    *AT.get_or_init(layout::rc_strong)
}

/// How native code gets from a function value to what a call of it takes ([`Lang::JIT_FUNCTION`]).
/// [`Lang::new_closure`] makes the functions of such a language, while [`Lang::jit_unseen`] tells it of
/// the one that runs.
#[derive(Clone, Copy)]
pub struct FunctionSpec {
    /// `(fb, handle, miss)`: the closure that calls of the function run, for as long as
    /// [`Lang::jit_call_epoch`] stays; to `miss` when it has none, unless it is known to have one.
    pub closure: for<'f> fn(&mut lumen_codegen::FunctionBuilder<'f>, lumen_codegen::Value, Option<lumen_codegen::Block>) -> Option<lumen_codegen::Value>,
    /// `(fb, handle)`: the first of the words that [`Lang::jit_bind`] gives for it.
    pub scope: for<'f> fn(&mut lumen_codegen::FunctionBuilder<'f>, lumen_codegen::Value) -> lumen_codegen::Value,
}

/// How native code makes cells and functions itself ([`Lang::JIT_MAKE`]).
#[derive(Clone, Copy)]
pub struct MakeSpec {
    /// `(fb, view, pins, word, miss)`: the handle of a new cell that holds the value of `word` (encoding
    /// [`CellSpec::packed`]) and takes over its reference. To `miss`, nothing being done, when
    /// [`Lang::new_cell`] has to make it. `None` when that always does.
    pub cell: for<'f> fn(
        &mut lumen_codegen::FunctionBuilder<'f>, *const u8, &mut Vec<Rc<dyn std::any::Any>>, lumen_codegen::Value, lumen_codegen::Block,
    ) -> Option<lumen_codegen::Value>,
    /// The same for a function, which [`Lang::new_closure_by`] makes otherwise.
    pub function: for<'f> fn(
        &mut lumen_codegen::FunctionBuilder<'f>, *const u8, &mut Vec<Rc<dyn std::any::Any>>, NewFn<'_>, lumen_codegen::Block,
    ) -> Option<lumen_codegen::Value>,
    /// What those of [`Lang`] write that native code may have read before.
    pub writes: &'static [lumen_codegen::ir::AliasClass],
}

/// A function that native code makes.
pub struct NewFn<'a> {
    /// The prototype whose instruction makes it, by its address, and which of its functions.
    pub of: usize,
    pub child: usize,
    /// The handle of the function that makes it, a value of the tag that functions have.
    pub maker: lumen_codegen::Value,
    /// The values that it captures, each as the two words that it is of.
    pub captured: &'a [[lumen_codegen::Value; 2]],
}

/// What tells of a value which fields it has and what it inherits: a number that is the same for all values
/// of one sort ([`Lang::JIT_SORT`]).
#[derive(Clone, Copy)]
pub struct SortSpec {
    /// The tag of the values that have one.
    pub tag: u8,
    /// `(fb, handle)`: that of the value with this handle, an `I32`.
    pub of: for<'f> fn(&mut lumen_codegen::FunctionBuilder<'f>, lumen_codegen::Value) -> Option<lumen_codegen::Value>,
    /// `(sort, usual)`: [`IcSlot::is_early`](crate::exec::IcSlot::is_early).
    pub is_early: fn(u32, u32) -> bool,
}

/// What a callee's register holds at entry (`Lang::jit_entry_reg`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryReg {
    /// The call's argument of this index.
    Arg(usize),
    /// The value in the register below the function (`Lang::CALL_RECEIVER`).
    Receiver,
    /// That value when it has this tag; a call with another receiver is made for real.
    ReceiverTagged(u8),
    /// The language's nil (`JitSpec::nil_tag`).
    Nil,
    /// A list of the call's arguments from this one on ([`Lang::jit_entry_list`]), which with `function`
    /// has the function for its last field.
    List { from: usize, function: bool },
    /// Anything else: a callee reading it is not run in place.
    Unknown,
}

/// `Len` of a table whose `ok` fields are zero ([`TableSpec::len`]): `len(handle)` (it runs
/// with the borrow guard passed), or a negative value to take the helper.
#[derive(Clone, Copy, Debug)]
pub struct LenSpec {
    pub ok: &'static [Zero],
    pub len: unsafe extern "C" fn(*const u8) -> i64,
}

impl JitSpec {
    fn truth_of(&self, tag: u8) -> Truth {
        self.truth.get(tag as usize).copied().unwrap_or(Truth::Slow)
    }

    fn kind_test(&self, kinds: Kinds) -> KindTest {
        let mut test = KindTest { yes: 0, no: 0, some: Vec::new(), whole: !self.kinds.is_empty() };
        for (tag, kind) in self.kinds.iter().enumerate().take(64) {
            let (any, all) = match *kind {
                TagKind::Is(k) => (kinds.has(k), kinds.has(k)),
                TagKind::Byte { kinds: of, odd, .. } => {
                    let mut has = of.iter().copied().chain(odd.map(|o| o.1)).map(|k| kinds.has(k));
                    (has.clone().any(|h| h), has.all(|h| h))
                }
                TagKind::Ask => {
                    test.whole = false;
                    continue;
                }
            };
            match *kind {
                _ if all => test.yes |= 1 << tag,
                TagKind::Byte { at, kinds: of, odd } if any => {
                    let set = of.iter().take(32).enumerate().filter(|(_, k)| kinds.has(**k)).fold(0, |set, (b, _)| set | 1 << b);
                    test.some.push((tag as u8, KindByte { at, set, odd: odd.map(|o| o.0) }));
                }
                _ => test.no |= 1 << tag,
            }
        }
        test
    }

    fn is_ieee(&self, op: ArithOp) -> bool {
        self.ieee.contains(&op)
    }

    /// Whether integer operands of arithmetic `op` give an integer native code computes inline
    /// (overflow and a zero divisor deopt).
    pub(crate) fn int_op(&self, op: Op) -> bool {
        self.int_tag.is_some()
            && (matches!(op, Op::Add | Op::Sub | Op::Mul | Op::AddK | Op::SubK | Op::MulK)
                || self.int_div.is_some_and(|d| d.covers(op)))
    }
}

pub use caches::{CallCaches, Given};
pub use frozen::Walk;

/// Whether and when prototypes compile (`Lang::jit_mode`). `LUMEN_VM_JIT` selects it for
/// languages that keep the default: `0` / `off`, `aot-only`, `eager` (compile at the first entry or
/// backedge), `leaf-loops`, `traces`, `background` (compile on the background thread), anything else `On`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JitMode {
    Off,
    /// Compile hot prototypes (call and backedge counters), synchronously.
    On,
    /// Compile every prototype at its first entry or loop backedge.
    Eager,
    /// As `On`, compiling on the background thread when there is one (the default; `sync`
    /// in `LUMEN_VM_JIT` asks for `On`).
    Background,
    /// Compile only after a hot backedge in a leaf prototype. Useful when each
    /// compilation instantiates a separate WebAssembly module on the main thread.
    /// Explicit requests for native code still take precedence.
    LeafLoops,
    /// Compile regions around hot backedges and frequently called computational
    /// methods, including fixed-arity calls. A trace has only a header entry.
    /// Unsupported operations and edges out of the region resume in the interpreter.
    Traces,
    /// Run installed native code, with bytecode fallback. Never start a
    /// runtime compilation, even on a hot backedge or explicit native hint.
    AotOnly,
}

/// [`JitMode::set_process_default`]'s choice, or what the environment asks for once it was read:
/// 0 none, else 1 + the mode's index.
static PROCESS_MODE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

impl JitMode {
    /// What [`JitMode::from_env`] returns from now on, in place of `LUMEN_VM_JIT`; `None` goes
    /// back to the variable. For embedders without a process environment (wasm32) and
    /// benchmarks that compare the tiers.
    pub fn set_process_default(mode: Option<JitMode>) {
        PROCESS_MODE.store(mode.map_or(0, JitMode::index), Ordering::Relaxed);
    }

    fn index(self) -> u8 {
        match self {
            JitMode::Off => 1,
            JitMode::On => 2,
            JitMode::Eager => 3,
            JitMode::Background => 4,
            JitMode::LeafLoops => 5,
            JitMode::Traces => 6,
            JitMode::AotOnly => 7,
        }
    }

    /// The mode `LUMEN_VM_JIT` asks for (read once), unless an embedder chose one with
    /// [`JitMode::set_process_default`].
    #[inline]
    pub fn from_env() -> JitMode {
        match PROCESS_MODE.load(Ordering::Relaxed) {
            1 => JitMode::Off,
            2 => JitMode::On,
            3 => JitMode::Eager,
            4 => JitMode::Background,
            5 => JitMode::LeafLoops,
            6 => JitMode::Traces,
            7 => JitMode::AotOnly,
            _ => JitMode::asked_for(),
        }
    }

    #[cold]
    fn asked_for() -> JitMode {
        static MODE: OnceLock<JitMode> = OnceLock::new();
        let mode = *MODE.get_or_init(|| match std::env::var("LUMEN_VM_JIT").as_deref() {
            Ok("0" | "off") => JitMode::Off,
            Ok("eager") => JitMode::Eager,
            Ok("sync") => JitMode::On,
            Ok("leaf-loops") => JitMode::LeafLoops,
            Ok("traces") => JitMode::Traces,
            Ok("aot-only") => JitMode::AotOnly,
            // Compiling off the main thread keeps the program running meanwhile; without a
            // compile thread it is `On`.
            _ => JitMode::Background,
        });
        // An embedder's choice made meanwhile stays.
        let _ = PROCESS_MODE.compare_exchange(0, mode.index(), Ordering::Relaxed, Ordering::Relaxed);
        mode
    }
}

// Keep the native API while the optimizer shares these descriptions.
pub use super::memory::{ArrayLayout, ElementOp, MemWidth, MemoryBase, MemoryOp};

/// A value at a fixed address ([`Lang::jit_slot`]).
#[derive(Clone, Copy, Debug)]
pub struct FixedSlot {
    pub addr: usize,
    /// Stored to rather than loaded.
    pub store: bool,
    /// The one tag the value has while the instruction is a plain copy, for a trivial value.
    pub tag: Option<u8>,
    /// A tag (of a counted value) that stands for the variable having moved elsewhere.
    pub moved: u8,
}

/// How wide an integer is and how it extends. A payload holds the narrow ones as 32 bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntWidth {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    /// A host pointer, zero-extended.
    Pointer,
}

#[derive(Clone, Copy, Debug)]
pub struct IntOperand {
    pub tag: u8,
    /// See [`MemoryBase::integer`].
    pub integer: Option<u8>,
    pub width: IntWidth,
}

pub use super::math::F32Op;

/// A leaf operation on boxed scalars. Conversions and unary operations read B, the others
/// B and C, and all write only A. Comparisons produce i32 zero or one.
#[derive(Clone, Copy, Debug)]
pub enum ScalarOp {
    /// Two's-complement wrapping negation or IEEE floating-point negation.
    Neg { ty: super::op::RegType },
    /// Reinterpret a float's bits as an equal-width integer, or vice versa.
    Bitcast { from: super::op::RegType },
    /// Convert between IEEE single and double precision. An input already
    /// at the requested width is copied bit for bit. With `to_double`, an
    /// [`ExtJit::ToNum`] may also accept the language's `JIT_F32` tag.
    FloatConvert { to_double: bool },
    /// True for any NaN, including either sign and every payload.
    IsNaN { double: bool },
    /// Round a signed or unsigned integer to the nearest single-precision value.
    I32ToF32 { unsigned: bool },
    /// Truncate with saturation at the integer bounds and convert NaN to zero.
    F32ToI32 { unsigned: bool },
    /// IEEE comparison of two single-precision values, optionally inverting the result (including
    /// on NaN).
    F32Compare { op: CmpOp, negate: bool },
    /// The same comparison and NaN rules for two double-precision values.
    F64Compare { op: CmpOp, negate: bool },
    /// A comparison (`Eq` to `GeUn`) of integers of any width, as the wider one.
    IntCompare { op: I32Op, x: IntOperand, y: IntOperand },
    F32 { op: F32Op },
    F64 { op: super::math::F64Op },
    /// An unsigned comparison of the addresses of two handles, each of a tag in `tags` or of
    /// `nil`, which counts as zero.
    HandleCompare { op: I32Op, tags: u64, nil: u8 },
    /// A wrapping operation (`Add` to `Mul`, `And`, `Or`, `Xor`) on integers of any width.
    Int { op: I32Op, x: IntOperand, y: IntOperand, to: IntOperand },
    /// An integer extended as `from` says and cut to `to`.
    IntConvert { from: IntOperand, to: IntOperand },
}

/// How native code runs an extension instruction (`Lang::jit_ext`).
#[derive(Clone, Copy, Debug)]
pub enum ExtJit {
    /// Exit to the interpreter at the instruction.
    Deopt,
    /// Call `Lang::ext` through a helper. Every register it writes is in `writes` (`(first,
    /// count)`), it never suspends, and it only continues at the next instruction or at
    /// `branch`.
    Call {
        writes: Option<(u8, u8)>,
        branch: Option<usize>,
    },
    /// `R(dst) = op(ToInt32(R(x)), ToInt32(R(y)))` (ECMAScript semantics: shift counts modulo
    /// 32, `UShr` an unsigned result) when both operands are numbers; otherwise the op runs
    /// like `Call { writes: Some((dst, 1)), branch: None }`. When either operand is a number the
    /// result is a number (or the op throws).
    Int32 { op: Int32Op, dst: u8, x: u8, y: u8 },
    /// `R(dst) = R(x) == R(y)` (`!=` when `negate`), a boolean: a value whose tag is in `alike`
    /// equals exactly the values whose tags are in it; two values of one tag in `identity` are
    /// equal when their payloads are (numbers as IEEE doubles, booleans as booleans, others as
    /// words). Anything else runs like `Call { writes: Some((dst, 1)), branch: None }`. The result
    /// is always a boolean (or the op throws). While `loose` (when given) is on, values outside
    /// `alike` may equal those in it: such a pair runs the op.
    Equal { dst: u8, x: u8, y: u8, negate: bool, identity: u64, alike: u64, loose: Option<&'static Switch> },
    /// No effect when the tag of `R(reg)` is in `tags`; otherwise runs like
    /// `Call { writes, branch: None }`.
    Pass { reg: u8, tags: u64, writes: Option<(u8, u8)> },
    /// `R(reg)` becomes the language's nil (`JitSpec::nil_tag`), releasing what it held (a
    /// discarded temporary): inline for trivial values and counted handles with a reference
    /// left; otherwise the op runs like `Call { writes: Some((reg, 1)), branch: None }`. It reads
    /// no register. After the inline clear `poll` (when given) says whether work the language
    /// deferred to its next safe point is waiting (nonzero): the op then runs as well.
    Clear { reg: u8, poll: Option<unsafe extern "C" fn() -> u32> },
    /// Try `leaf` first, a cheap fast path without the helper's set-up; when it returns
    /// nonzero the op runs like `Call { writes, branch: None }`. See [`ExtLeaf`].
    Leaf { writes: Option<(u8, u8)>, leaf: ExtLeaf },
    /// Try `Lang::ext_fast_state`, then the op runs like `Call { writes, branch: None }`. For an op
    /// of two words.
    State { writes: Option<(u8, u8)> },
    /// [`ExtJit::Leaf`] for an op that may branch: `leaf` returns 0 having done the op and
    /// continuing, 2 having done it and taking the branch; when it declines, the op runs like
    /// `Call { writes, branch: Some(branch) }`. The op does nothing and continues when a
    /// register of `idle` holds a number.
    LeafBranch { writes: Option<(u8, u8)>, leaf: ExtLeaf, branch: usize, idle: Option<(u8, u8)> },
    /// [`ExtJit::Leaf`] whose result the language can also read inline from its own caches
    /// (see [`ExtRead`]): the inline read first, then the leaf, then the helper.
    LeafRead { writes: Option<(u8, u8)>, leaf: ExtLeaf, read: ExtRead },
    /// `R(on + 1)` is the key of an entry of the object `R(on)` itself, whose value goes to `R(dst)`.
    /// [`OwnUse`] tells what else it does with it. Native code finds the entry through the field cache
    /// `site` ([`Proto::ic`], [`Lang::JIT_FIELD`]) while the key is [`Lang::jit_own_key`]; otherwise the op
    /// runs like `Leaf { writes: Some((dst, 1)), leaf }`.
    Own { dst: u8, on: u8, how: OwnUse, site: u32, leaf: ExtLeaf },
    /// `R(dst) = K(k)`, what the op was found to give before its function ran, while the byte at offset
    /// `stale` of the `L` is zero. After that, and when `K(k)` is nil, the op runs like
    /// `Call { writes: Some((dst, 1)), branch: None }`.
    Known { dst: u8, k: u32, stale: usize },
    /// `R(dst) = op(R(x), R(y))` on the language's integers (`JitSpec::int_tag`, 64-bit) when
    /// both operands are integers (a shift count outside `0..64` takes the helper); otherwise
    /// the op runs like `Call { writes: Some((dst, 1)), branch: None }`. When both operands are
    /// integers the result is an integer (or the op throws).
    Int64 { op: Int64Op, dst: u8, x: u8, y: u8 },
    /// `R(dst) = op(R(x), K(k))`, as [`ExtJit::Int64`]; also when `K(k)` is no integer the op runs
    /// like `Call { writes: Some((dst, 1)), branch: None }`.
    Int64K { op: Int64Op, dst: u8, x: u8, k: u32 },
    /// `R(dst) = R(src)` (a copy, as `Op::Move`) unless the tag of `R(src)` is in `deny`; then the
    /// op runs like `Call { writes: Some((dst, 1)), branch: None }`. `holes`: only constants, cells
    /// and extension ops make values with these tags, which lets the check go where none of them
    /// can come from.
    Move { dst: u8, src: u8, deny: u64, holes: bool },
    /// `R(dst) = R(src)` as a number. Accept numbers, signed integers and
    /// singles when `jit_scalar` advertises a [`ScalarOp::FloatConvert`] to double.
    /// Other tags run like `Call { writes: Some((dst, 1)), branch: None }`.
    /// The result is always a number (or the op throws).
    ToNum { dst: u8, src: u8 },
    /// [`ExtJit::Call`] of an op that moves `R(reg)` into a place the language can also write
    /// inline (see [`ExtStore`]), leaving its nil in the register: the inline store first, then
    /// the helper.
    Store { reg: u8, store: ExtStore },
    /// `R(dst) = op(R(x), R(y))` on the language's 32-bit integers (`Lang::JIT_I32`) when both
    /// registers hold one; the result is one as well. Otherwise `leaf` first when given (see
    /// [`ExtLeaf`]), then the op runs like `Call { writes: Some((dst, 1)), branch: None }`.
    I32 { op: I32Op, dst: u8, x: u8, y: u8, leaf: Option<ExtLeaf> },
}

/// The operation of an [`ExtJit::I32`] on two 32-bit integers. Arithmetic wraps, shift counts
/// are taken modulo 32, and a compare gives 1 or 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum I32Op {
    Add,
    Sub,
    Mul,
    /// Signed quotient, truncated; a zero divisor or `MIN / -1` takes the slow path.
    Div,
    /// Signed remainder (the dividend's sign); a zero divisor or `MIN % -1` takes the slow path.
    Rem,
    /// Unsigned quotient; a zero divisor takes the slow path.
    DivUn,
    /// Unsigned remainder; a zero divisor takes the slow path.
    RemUn,
    And,
    Or,
    Xor,
    Shl,
    /// Arithmetic.
    Shr,
    /// Logical.
    ShrUn,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    LtUn,
    LeUn,
    GtUn,
    GeUn,
}

/// The operation of an [`ExtJit::Int64`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Int64Op {
    And,
    Or,
    Xor,
    Shl,
    /// Arithmetic.
    Shr,
    /// `R(x)` cut to a width and extended again; `y` is `x`.
    Narrow(IntWidth),
}

/// The inline store of an [`ExtJit::Store`].
#[derive(Clone, Copy)]
pub struct ExtStore {
    /// `slot(fb, lang, proto, pc, miss)`: the address of the VM value the op overwrites, every
    /// guard branching to `miss` and nothing written; `None`, emitting nothing, when the op has
    /// nothing to inline. Native code releases the old value inline, taking the helper instead when
    /// that would drop it.
    pub slot: for<'f> fn(
        &mut lumen_codegen::FunctionBuilder<'f>,
        lumen_codegen::Value,
        *const u8,
        usize,
        lumen_codegen::Block,
    ) -> Option<lumen_codegen::Value>,
    /// How accesses through `slot`'s address are flagged.
    pub flags: lumen_codegen::ir::MemFlags,
    /// Tried when the inline store misses or there is none, before the helper (see
    /// [`ExtLeaf`]): the whole op, or nothing.
    pub leaf: Option<ExtLeaf>,
}

impl std::fmt::Debug for ExtStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtStore").finish_non_exhaustive()
    }
}

/// The inline read of an [`ExtJit::LeafRead`]: the op writes one value to `R(reg)` and the
/// language's nil (`JitSpec::nil_tag`) to the other registers of its `writes`.
#[derive(Clone, Copy)]
pub struct ExtRead {
    /// `get(fb, lang, proto, pc, miss)`: `lang` the `*mut L` value, `proto` the `*const
    /// Proto<L>`. `Some` word (encoding `words`, borrowed) of the value, every guard branching to
    /// `miss` and nothing written; `None`, emitting nothing, when the op has nothing to inline.
    pub get: for<'f> fn(
        &mut lumen_codegen::FunctionBuilder<'f>,
        lumen_codegen::Value,
        *const u8,
        usize,
        lumen_codegen::Block,
    ) -> Option<lumen_codegen::Value>,
    pub words: PackFns,
    /// `slot(fb, lang, proto, pc, miss)`, tried before `get`: the address of the value where it
    /// lives as a VM value (a binding, say), borrowed, under the same contract.
    pub slot: Option<
        for<'f> fn(
            &mut lumen_codegen::FunctionBuilder<'f>,
            lumen_codegen::Value,
            *const u8,
            usize,
            lumen_codegen::Block,
        ) -> Option<lumen_codegen::Value>,
    >,
    /// How loads through `slot`'s address are flagged (`MemFlags::new(AliasClass::HEAP)` when the
    /// language has nothing finer).
    pub slot_flags: lumen_codegen::ir::MemFlags,
    pub reg: u8,
}

impl std::fmt::Debug for ExtRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtRead").field("reg", &self.reg).finish_non_exhaustive()
    }
}

/// `leaf(lang, proto, pc, regs) -> u32`: the fast path of the extension op at `pc` of `proto`
/// (a `*mut L`, a `*const Proto<L>`, the frame's register 0 as `*mut L::Value`). It returns 0
/// when it did the op (writing only registers in the op's `writes`, reading only those
/// `Lang::jit_ext_reads` names), nonzero to decline having changed nothing. It must not
/// throw, collect, grow the stack or otherwise touch the thread's slots beyond its `writes`.
///
/// Native code calls the op's helper right after a leaf declines, for the same instruction and
/// with nothing in between, so a language may let a leaf decline after doing work its helper
/// then finishes (raising an error the leaf parked, say). A leaf may also run code that leaves
/// the thread alone (on threads of its own, without a collection that needs this thread's
/// slots): native code writes back every register the instruction uses before the call, the
/// visible ones included (`Lang::JIT_FRAME_VISIBLE`), and treats the call as writing any
/// memory.
pub type ExtLeaf = unsafe extern "C" fn(*mut u8, *const u8, u32, *mut u8) -> u32;

/// An [`ExtLeaf`] making a record. In addition to its ordinary writes, on success it
/// may take the input registers of the fields whose bits are set in the last argument,
/// leaving nil in their place. A decline leaves every input untouched.
pub type MovingLeaf = unsafe extern "C" fn(*mut u8, *const u8, u32, *mut u8, u32) -> u32;

/// The most values of a [`RecordMake`] that is a list, and of any that native code makes itself.
pub const MOST_VALUES: usize = 16;

/// An object with fields that an extension instruction makes of values ([`Lang::jit_record`]): a
/// literal, a list, or an instance of a class whose constructor only stores what it gets. Making it
/// has no other effect, so native code leaves it out while it can tell who reads and changes the object.
pub struct RecordMake<L: Lang> {
    /// The register that gets it. The `clears` registers behind it are nil then.
    pub dst: u8,
    pub clears: u8,
    /// What each field holds at first.
    pub fields: Vec<RecordField<L>>,
    pub of: Arc<dyn RecordKind>,
    /// The function that makes it, when the instruction calls one.
    pub by: Option<RecordBy>,
    /// Where the instruction goes on when it made the object; none: behind it.
    pub next: Option<usize>,
    /// The function runs then, with the object for its receiver.
    pub fill: Option<RecordFill>,
}

impl<L: Lang> Clone for RecordMake<L> {
    fn clone(&self) -> Self {
        RecordMake { fields: self.fields.clone(), of: self.of.clone(), by: self.by.clone(), ..*self }
    }
}

/// The first value of a field of a [`RecordMake`].
pub enum RecordField<L: Lang> {
    Nil,
    Reg(u8),
    /// A value that [`RecordMake::of`] keeps.
    Const(*const L::Value),
    /// The register's, or such a value in place of nil.
    Or(u8, *const L::Value),
}

impl<L: Lang> Clone for RecordField<L> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<L: Lang> Copy for RecordField<L> {}

/// How the function that makes a [`RecordMake`] fills the object, for itself. [`RecordMake::next`] is
/// where the instruction goes on once it did.
#[derive(Clone, Copy)]
pub struct RecordFill {
    /// The `Call` that the instruction goes on to when it leaves the function to the interpreter: the
    /// object is below the function then, the arguments behind it ([`Lang::jit_fills`]).
    pub call: usize,
}

/// The function a [`RecordMake`] calls.
#[derive(Clone)]
pub struct RecordBy {
    pub reg: u8,
    /// Tag and payload word of its value, which [`RecordMake::of`] keeps from being another's.
    pub word: (u8, u64),
    /// What it makes is the same only as long as all holds that the look took for given.
    pub given: bool,
}

/// What an [`ExtJit::Own`] does with the entry.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OwnUse {
    Get,
    /// The entry gets the value `R(on + 2)`, and `R(dst)` the language's nil.
    Put,
    /// The same for an object that has no such entry yet and gets it.
    Add,
}

/// What an instruction finds a field by.
#[derive(Clone, Copy)]
pub enum FieldName {
    /// The constant of a prototype.
    Const(*const u8, usize),
    /// The key [`Lang::jit_own_key`] gave, by its payload: only the object itself is asked.
    Own(usize),
}

/// What a [`RecordMake`] makes. Its fields hold any value and are not observed. Compile threads have
/// it too, for all but [`RecordKind::make`] and [`RecordKind::busy`].
pub trait RecordKind: std::any::Any {
    /// Only a side exit can make this record. It cannot be passed to another operation.
    fn resume_only(&self) -> bool { false }
    /// The tag of the object's value.
    fn tag(&self) -> u8;
    /// Which field `name` is the name of, if any.
    fn field(&self, name: FieldName) -> Option<usize>;
    /// Whether what its objects inherit is known for as long as all holds that the unit takes for given.
    fn rests(&self) -> bool {
        false
    }
    /// What reading `name` gives, of none of its fields, as [`RecordKind::rests`] tells. `view` is the
    /// [`Lang::JitView`].
    fn inherited(&self, view: *const u8, name: FieldName) -> Option<Steady> {
        let _ = (view, name);
        None
    }
    /// What makes the same objects with one more field behind the others, for the store to `name`, which is
    /// that of none of theirs, as [`RecordKind::rests`] tells. `cells` is the copy of the store's inline
    /// cache.
    fn grown(&self, view: *const u8, name: FieldName, cells: *const u8) -> Option<Arc<dyn RecordKind>> {
        let _ = (view, name, cells);
        None
    }
    /// What makes objects that also got the fields of those that `other` makes, but for the ones with the keys
    /// whose payloads are in `without`, and which field each of `other`'s is in them.
    fn joined(&self, view: *const u8, other: &dyn RecordKind, without: &[usize]) -> Option<(Arc<dyn RecordKind>, Vec<Option<usize>>)> {
        let _ = (view, other, without);
        None
    }
    /// What is known of reading `name`, which is that of none of its fields. Only the
    /// language's thread asks, while it looks at a function. `look` is the [`Lang::JitLook`].
    fn inherits(&self, look: *const u8, name: FieldName) -> Option<Known> {
        let _ = (look, name);
        None
    }
    /// Whether `other` makes the same object of the same values.
    fn alike(&self, other: &dyn RecordKind) -> bool;
    /// How many of its fields are elements: the first ones, from 0.
    fn elements(&self) -> Option<usize> {
        None
    }
    /// Whether reading `name` gives how many elements it has.
    fn counts(&self, name: FieldName) -> bool {
        let _ = name;
        false
    }
    /// A loop over it steps through its elements by index ([`SequenceSpec`]).
    fn steps(&self) -> bool {
        false
    }
    /// It is an iterator, and a loop over it one over the entries of its first field from this position
    /// ([`SequenceSpec::entry`]).
    fn loops(&self) -> Option<f64> {
        None
    }
    /// Whether [`RecordKind::words`] always makes it: no work that waits comes first, and there is no
    /// [`RecordKind::place`].
    fn always(&self) -> bool {
        false
    }
    /// Memory of the language's own that making it may write.
    fn writes(&self) -> &'static [lumen_codegen::ir::AliasClass];
    /// Write the object whose fields hold the values at `values`, so many, left there, over the value
    /// at `to`.
    ///
    /// # Safety
    /// `lang` is the language, `values` has a value per field and `to` holds one.
    unsafe fn make(&self, lang: *mut u8, values: (*const u8, usize), to: *mut u8);
    /// The handle of the object whose fields hold the values of `words` (encoding
    /// [`FieldSpec::words`]). Those whose bits are set in `moved` give it their reference, the others
    /// are lent.
    ///
    /// # Safety
    /// `lang` is the language, and `words` has a word per field.
    unsafe fn words(&self, lang: *mut u8, words: &[u64], moved: u32) -> u64;
    /// What [`RecordKind::words`] does with words that all give their reference, in place; to `miss`,
    /// nothing being done, when that takes the call. `None` when it always does. `view` is the
    /// [`Lang::JitView`].
    fn place(
        &self, fb: &mut lumen_codegen::FunctionBuilder<'_>, view: *const u8, pins: &mut Vec<Rc<dyn std::any::Any>>, words: &[lumen_codegen::Value],
        miss: lumen_codegen::Block,
    ) -> Option<lumen_codegen::Value> {
        let _ = (fb, view, pins, words, miss);
        None
    }
    /// What [`RecordKind::words`] does, in place, with `words` when only the first gives its reference; to `miss`,
    /// nothing being done, when that takes the call. `None` when it always does. Asked where [`RecordKind::always`].
    fn extend(
        &self, fb: &mut lumen_codegen::FunctionBuilder<'_>, words: &[lumen_codegen::Value], miss: lumen_codegen::Block,
    ) -> Option<lumen_codegen::Value> {
        let _ = (fb, words, miss);
        None
    }
    /// The values that [`RecordKind::place`] may write in field `k`.
    fn takes(&self, view: *const u8, k: usize) -> MayWrite {
        let _ = (view, k);
        MayWrite::ANY
    }
    /// Whether work waits that only the ordinary instruction gets to.
    ///
    /// # Safety
    /// `lang` is the language.
    unsafe fn busy(&self, lang: *mut u8) -> bool;
}

/// What an instruction copies all fields of an object to ([`CopySpec`]).
#[derive(Clone, Copy, Debug)]
pub enum CopyUse {
    /// `R(dst)` gets a new object with those of `R(from)`.
    New { dst: u8, from: u8 },
    /// The object `R(on)` gets those of `R(from)`, but for the ones with the keys in the `without`
    /// registers behind it, and `R(dst)` the language's nil.
    Into { dst: u8, on: u8, from: u8, without: u8 },
}

/// Objects that an instruction copied the fields of.
#[derive(Clone)]
pub struct CopiedFrom {
    pub of: Arc<dyn RecordKind>,
    /// What the language knows them by.
    pub shapes: Vec<u32>,
}

/// How native code copies the fields of objects ([`Lang::JIT_COPY`]). `host`: the [`Lang::JitView`].
#[derive(Clone, Copy)]
pub struct CopySpec {
    pub of: fn(&Insn) -> Option<CopyUse>,
    /// What makes an object without fields.
    pub empty: fn(*const u8) -> Option<Arc<dyn RecordKind>>,
    /// `seen(host, q, insn)`: the objects that the instruction of the prototype at `q` copied from.
    pub seen: fn(*const u8, *const u8, &Insn) -> Vec<CopiedFrom>,
    /// `words(fb, from, on, miss)`: the words of all fields of the object at `on` when it is one of
    /// `from`.
    pub words: fn(&mut lumen_codegen::FunctionBuilder<'_>, &CopiedFrom, lumen_codegen::Value, lumen_codegen::Block) -> Option<Vec<lumen_codegen::Value>>,
}

/// How values join to a text ([`Lang::JIT_JOIN`]). Native code keeps a text it joined as its parts
/// until something needs the text.
#[derive(Clone, Copy)]
pub struct JoinSpec {
    /// The tag of a text.
    pub tag: u8,
    /// What makes the text of any number of parts.
    pub of: fn() -> Arc<dyn RecordKind>,
    /// The tags of the values besides texts that join as the text that they are written as.
    pub others: u64,
    /// `adds(p, after)`: whether the addition of the prototype `p` that ends before `after` joins its
    /// operands when one of them is a text.
    pub adds: fn(*const u8, usize) -> bool,
    /// `short(fb, text, miss)`: guard that the text whose handle is `text` is short enough for
    /// [`MOST_VALUES`] of them to join.
    pub short: fn(&mut lumen_codegen::FunctionBuilder<'_>, lumen_codegen::Value, lumen_codegen::Block),
    /// `length(lang, word)`: how long the text is that the value of `word`, one of `others`, joins as, in
    /// the measure of [`FieldNum`].
    pub length: unsafe extern "C" fn(*mut u8, u64) -> f64,
    /// The registers of an instruction that writes the text of the value in the second one to the
    /// first one.
    pub text: fn(&Insn) -> Option<(u8, u8)>,
}

/// A native that works on words of the encoding of [`FieldSpec::words`] ([`Lang::word_call`]). It
/// does not enter the VM, throw or poll.
#[derive(Clone, Copy)]
pub struct WordFn {
    /// `call(lang, receiver, first, second)`, the arguments past `args` holes: the word of the
    /// result, which something else keeps, or the hole, nothing having changed, when the ordinary
    /// call is needed.
    pub call: unsafe extern "C" fn(*mut u8, u64, u64, u64) -> u64,
    /// The usual case of `call` in place.
    pub inline: Option<WordInlineFn>,
    /// How many arguments it takes, at most two, or three with `wide`.
    pub args: u8,
    /// How many of them it needs.
    pub least: u8,
    pub gives: WordGives,
    /// The memory it writes; none: it changes nothing.
    pub writes: &'static [lumen_codegen::ir::AliasClass],
    /// The memory it writes that only `inline` reads.
    pub caches: &'static [lumen_codegen::ir::AliasClass],
    /// Whether it may release a value that something kept until then, and with it any object.
    pub releases: bool,
    /// Whether it releases nothing all the same where its first argument is a number.
    pub spares_numbers: bool,
    /// What it makes that code can leave out.
    pub makes: Option<WordMakes>,
    /// `call` with a third argument.
    pub wide: Option<unsafe extern "C" fn(*mut u8, u64, u64, u64, u64) -> u64>,
    /// `call` for any number of arguments.
    pub many: Option<WordMany>,
    /// Does what `call` does, but gives no more of its result than what that counts as in a condition: a
    /// boolean, or the hole.
    pub counts: Option<unsafe extern "C" fn(*mut u8, u64, u64, u64) -> u64>,
}

/// A [`WordFn`] with any number of arguments.
#[derive(Clone, Copy)]
pub struct WordMany {
    /// `call(lang, this, args, n)`, with the words of the arguments at `args`.
    pub call: ManyFn,
    /// What shows that it only adds them behind the last element of a list the language just made, and
    /// gives how many that then has: `(fb, view, pins, miss)`, as [`WordInlineFn`].
    pub adds: Option<AddsFn>,
    /// Like [`WordFn::inline`] for a single newly made argument. The new element takes
    /// the argument's owned reference on success. A miss leaves it with the caller.
    pub move_one: Option<WordInlineFn>,
}

pub type ManyFn = unsafe extern "C" fn(*mut u8, u64, *const u64, usize) -> u64;

/// [`WordMany::adds`].
pub type AddsFn = for<'f> fn(&mut lumen_codegen::FunctionBuilder<'f>, *const u8, &mut Vec<Rc<dyn std::any::Any>>, lumen_codegen::Block) -> Option<()>;

/// `(fb, word, count, miss)`: what the value in `word` has for the calls that it passes on
/// ([`Lang::held_call`](super::Lang::held_call)), with `count` arguments: the word of what is called, and the
/// addresses of the receiver and of the arguments, one value after another. To `miss` for any other value.
pub type HeldFn = fn(&mut lumen_codegen::FunctionBuilder<'_>, lumen_codegen::Value, usize, lumen_codegen::Block) -> Option<[lumen_codegen::Value; 3]>;

/// The object that a [`WordFn`] makes of its receiver and its arguments, which are its fields.
#[derive(Clone, Copy)]
pub struct WordMakes {
    pub of: fn() -> Arc<dyn RecordKind>,
    /// `guard(fb, words, miss)`: that it makes one of `words`, those of [`WordFn::call`].
    pub guard: fn(&mut lumen_codegen::FunctionBuilder<'_>, [lumen_codegen::Value; 3], lumen_codegen::Block),
}

/// The words of the elements of a list not made yet ([`crate::bytecode::jit::EachList::room`]), and
/// of the entry a loop is at ([`crate::bytecode::jit::SequenceSpec::entry`]).
pub const ROOM_CLASS: lumen_codegen::ir::AliasClass = lumen_codegen::ir::AliasClass(8);

/// An extension instruction that is the call of a [`WordFn`] with all the arguments it takes.
#[derive(Clone, Copy)]
pub struct ExtWords {
    pub call: WordFn,
    /// The registers of the receiver and of the arguments.
    pub from: [u8; 3],
    pub dst: u8,
}

impl ExtWords {
    /// The call of [`Lang::JIT_LEN`] that the `Len` `insn` is.
    pub(super) fn length<L: Lang>(insn: &Insn) -> Option<ExtWords> {
        Some(ExtWords { call: L::JIT_LEN?, from: [insn.b() as u8, 0, 0], dst: insn.a() as u8 })
    }

    pub(super) fn reads(&self) -> &[u8] {
        &self.from[..1 + self.call.args as usize]
    }
}

/// An extension instruction that has the value of register `by` make an object with the `count` arguments
/// behind it ([`Lang::word_make`]). The object takes its place, and nil theirs.
#[derive(Clone, Copy)]
pub struct ExtMaker {
    pub by: u8,
    pub count: u8,
    /// Where it goes on once the object is made.
    pub next: usize,
}

/// What a [`WordFn`] gives.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WordGives {
    /// A value something else keeps.
    Kept,
    Number,
    /// A boolean.
    Truth,
    /// A value that is the caller's.
    Own,
}

impl WordFn {
    /// The same native where only what its result counts as in a condition is of use.
    pub(super) fn counting(self) -> Option<WordFn> {
        let call = self.counts?;
        let args = self.args.min(2);
        Some(WordFn { call, args, inline: None, gives: WordGives::Truth, makes: None, wide: None, many: None, counts: None, ..self })
    }

    /// What a call of `call` does to memory.
    pub(super) fn call_effects(&self) -> lumen_codegen::CallEffects {
        use lumen_codegen::{ir::AliasClass, AliasSet, CallEffects};
        match self.effects() {
            _ if self.releases => CallEffects::CLOBBERS_ALL,
            AliasSet::NONE => CallEffects::reads(AliasSet::of(AliasClass::HEAP)),
            written => CallEffects::writes(written),
        }
    }

    /// The memory `call` writes.
    pub(super) fn effects(&self) -> lumen_codegen::AliasSet {
        self.writes.iter().chain(self.caches).fold(lumen_codegen::AliasSet::NONE, |set, &class| set.with(class))
    }
}

/// [`WordFn::inline`]: `(fb, view, pins, words, miss)`, the words those of `call`, gives the word of
/// the result or branches to `miss` before it wrote anything. It may rest on what the language held
/// (`view`, its [`Lang::JitView`]), with what keeps that added to the pins. `None`, emitting nothing, when it cannot tell.
pub type WordInlineFn = for<'f> fn(
    &mut lumen_codegen::FunctionBuilder<'f>,
    *const u8,
    &mut Vec<Rc<dyn std::any::Any>>,
    [lumen_codegen::Value; 3],
    lumen_codegen::Block,
) -> Option<lumen_codegen::Value>;

/// What native code can do with a call of a native.
#[derive(Clone, Copy)]
pub(super) enum NativeUse {
    /// An element walk ([`Lang::each_call`]).
    Each(super::EachOp),
    /// What says itself what it does ([`Lang::body_call`]).
    Body(super::BodyCall),
    Word(WordFn),
    Raw(lumen_common::native::raw::RawEntry),
}

/// The operation of an [`ExtJit::Int32`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Int32Op {
    And,
    Or,
    Xor,
    Shl,
    Shr,
    UShr,
}

/// The interpreter state a frame's helpers reach: the language and the thread.
pub struct Ctx<L: Lang> {
    pub(super) lang: *mut L,
    pub(super) th: *mut Thread<L>,
}

/// The shared JIT's part of a [`Frame`].
#[repr(C)]
pub struct Tail {
    /// Operands and result of `Lang::arith_num` calls.
    pub scratch: [f64; 2],
    /// The running closure's upvalues, for a language without [`Lang::JIT_LATE`].
    pub upvals: *const u8,
    /// 0 when the exception of an `EXIT_THROW` came out of a bytecode callee (it passed this
    /// frame rather than being raised by its op).
    pub raised: u64,
    /// Where register 0 is on the register stack, for a frame that is not `late`.
    pub base: usize,
    /// The first of the words the running function is bound to ([`Lang::jit_bind`]).
    pub scope: u64,
    /// Where the caller goes on, for a frame that is `late`.
    pub at: u32,
    /// Neither the thread nor the language know of this call yet ([`Lang::JIT_LATE`]): one more than
    /// the results its caller wants. 0: they do.
    pub late: u32,
    /// The running closure.
    pub closure: *const u8,
    /// How many handlers the thread had when the running function was entered, if that has some of
    /// its own ([`ProtoJit::catches`]).
    pub hands: usize,
    /// For a frame entered on words ([`words`]): the word of its function, and those of the functions
    /// run in place around the call.
    pub func: u64,
    pub places: [u64; words::MOST_PLACES],
    /// The call it is of, since the thread knows of it.
    site: *const words::CallSite,
}

/// The frame native code runs against.
pub type Frame<L> = JitFrame<<L as Lang>::Value, Ctx<L>, Proto<L>, Tail>;

fn blank_frame<L: Lang>() -> Frame<L> {
    JitFrame {
        exception: Default::default(),
        budget: SAFEPOINT_BUDGET,
        slots: std::ptr::null_mut(),
        exit_depth: 0,
        consts: std::ptr::null(),
        exit_hset: 0,
        stack: std::ptr::null_mut(),
        canon: 0,
        interp: std::ptr::null_mut(),
        resume: 0,
        chunk: std::ptr::null(),
        pad2: 0,
        tail: Tail {
            scratch: [0.0; 2],
            upvals: std::ptr::null(),
            raised: 1,
            base: 0,
            scope: 0,
            closure: std::ptr::null(),
            at: 0,
            late: 0,
            hands: 0,
            func: 0,
            places: [0; words::MOST_PLACES],
            site: std::ptr::null(),
        },
    }
}

/// A thread's frames for native code called directly from native code: `top` is the next free
/// one (a direct call takes it and gives it back when the callee returns), `end` the end of
/// those for direct calls; both are null until a native run allocates some. A free frame's `exception` is
/// the empty value, its `resume` 0 and its interpreter context the thread's.
pub(super) struct Slab<L: Lang> {
    pub(super) top: *mut Frame<L>,
    pub(super) end: *mut Frame<L>,
    /// The end of those for functions entered on words: null where there are to be none.
    pub(super) words_end: *mut Frame<L>,
    /// Calls in tail position that wait for the native code that runs (see [`Lang::TAIL_NEST`]).
    pub(super) tails: u32,
    /// The part of the frames in use: native code that runs below other native code goes on in the next
    /// one when little is left.
    at: usize,
    space: Box<Space<L>>,
    /// The space of its own that [`Slab::wake`] put another one in the place of.
    own: Option<Box<Space<L>>>,
    /// It had frames when it was put to rest.
    calls: bool,
    /// Native code left and made the innermost frames itself, or left a call it could have made to
    /// the dispatch loop: the pc it left with is no guard of the code there.
    pub(super) rebuilt: bool,
    /// A reconstructed driver still has to observe its initial suspension.
    pub(super) parked_yield: bool,
    /// How many frames lie above the one whose native code left.
    pub(super) above: u32,
    /// Index in the current body's entries. Always recheck the pc after a suspension.
    resumed_at: u32,
    /// The turns that loops of natives over a callback made since it was cleared.
    pub(super) turns: Cell<u32>,
    /// What [`lumen_common::stack::lowest`] gave since the thread began to run; 0 before anything asked.
    lowest: Cell<usize>,
    /// [`FINISHED`] when the thread last had finished code installed.
    looked: Cell<u32>,
    exits: Option<Box<exits::Counts>>,
    /// What enters a function on words that are in memory, by the number of its parameters ([`words::Given`]).
    given: [Option<words::Given<L>>; words::MOST_ARGS + 1],
}

/// What native code works in while a thread runs. A thread that is suspended needs none.
struct Space<L: Lang> {
    ctx: Ctx<L>,
    /// The frames, [`SLAB_FRAMES`] at a time.
    parts: Vec<Box<[Frame<L>]>>,
    /// Registers for an instruction that runs without a frame, empty while none does.
    room: Vec<L::Value>,
}

impl<L: Lang> Default for Space<L> {
    fn default() -> Self {
        Space { ctx: Ctx { lang: std::ptr::null_mut(), th: std::ptr::null_mut() }, parts: Vec::new(), room: Vec::new() }
    }
}

/// How many spaces an OS thread keeps for the threads that run next: about as many as run at once, each
/// resumed by the one before.
const SPACES: usize = 8;

thread_local! {
    /// The spaces (`Box<Space<L>>` of any language) that no thread runs in.
    static IDLE: std::cell::RefCell<Vec<Box<dyn std::any::Any>>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn idle_space<L: Lang>() -> Option<Box<Space<L>>> {
    let mut idle = IDLE.try_with(|idle| {
        let mut idle = idle.borrow_mut();
        let at = idle.iter().rposition(|space| space.is::<Space<L>>())?;
        Some(idle.swap_remove(at))
    });
    idle.as_mut().ok()?.take()?.downcast().ok()
}

/// What [`Slab::enter`] found, for [`Slab::left`].
struct Entered<L: Lang> {
    ctx: Ctx<L>,
    at: usize,
    ends: [*mut Frame<L>; 3],
}

impl<L: Lang> Default for Slab<L> {
    fn default() -> Self {
        Slab {
            top: std::ptr::null_mut(),
            end: std::ptr::null_mut(),
            words_end: std::ptr::null_mut(),
            tails: 0,
            at: 0,
            space: Box::default(),
            own: None,
            calls: false,
            rebuilt: false,
            parked_yield: false,
            above: 0,
            resumed_at: 0,
            turns: Cell::new(0),
            lowest: Cell::new(0),
            looked: Cell::new(0),
            exits: log_wanted().2.then(Box::default),
            given: Default::default(),
        }
    }
}

impl<L: Lang> Slab<L> {
    /// The first frame of the part in use.
    pub(super) fn first(&self) -> *const Frame<L> {
        self.space.parts[self.at].as_ptr()
    }

    /// The bytes of the space it has.
    pub(super) fn bytes(&self) -> usize {
        let parts: usize = self.space.parts.iter().map(|part| size_of_val(&**part)).sum();
        size_of::<Space<L>>() + parts + self.space.room.capacity() * size_of::<L::Value>()
    }

    /// The thread is about to run: have frames at hand if it had some before.
    #[inline(always)]
    pub(super) fn wake(&mut self) {
        if self.calls {
            self.take_space();
        }
    }

    #[inline(never)]
    fn take_space(&mut self) {
        self.calls = false;
        if let Some(space) = idle_space() {
            self.own = Some(std::mem::replace(&mut self.space, space));
            self.start_over();
        }
    }

    /// The thread does not run any more: what it ran in is for others.
    #[inline(always)]
    pub(super) fn rest(&mut self) {
        if !self.space.parts.is_empty() || !self.space.room.is_empty() {
            self.give_space();
        }
    }

    #[inline(never)]
    fn give_space(&mut self) {
        self.calls = !self.space.parts.is_empty();
        let mut space = std::mem::replace(&mut self.space, self.own.take().unwrap_or_default());
        (self.at, self.top, self.end, self.words_end) = (0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
        space.parts.truncate(1);
        // A thread that ends with the OS thread finds no store.
        let _ = IDLE.try_with(|idle| {
            let mut idle = idle.borrow_mut();
            if idle.len() < SPACES {
                idle.push(space);
            }
        });
    }

    /// The thread runs, as many times inside itself as `nest` says: the first may be on another stack than
    /// the last time.
    #[inline(always)]
    pub(super) fn arrive(&self, nest: u32) {
        if nest <= 1 {
            self.lowest.set(0);
        }
    }

    /// The bytes of native stack left.
    #[inline(always)]
    pub(super) fn headroom(&self) -> Option<usize> {
        let mut lowest = self.lowest.get();
        if lowest == 0 {
            lowest = lumen_common::stack::lowest();
            self.lowest.set(lowest);
        }
        lumen_common::stack::headroom_above(lowest)
    }

    /// No frame is in use.
    fn start_over(&mut self) {
        self.at = 0;
        if !self.space.parts.is_empty() {
            self.top = self.first().cast_mut();
            self.end = self.stop();
        }
    }

    /// Install the helper context alone. While the slab is empty, both direct-call limits
    /// equal the null top, so even a speculative direct call has to take its slow path.
    #[inline(always)]
    fn bind(&mut self, ctx: Ctx<L>) -> Entered<L> {
        Entered {
            ctx: std::mem::replace(&mut self.space.ctx, ctx),
            at: self.at,
            ends: [self.top, self.end, self.words_end],
        }
    }

    /// Have frames for the native code of the thread of `ctx` to go on, `words`: for functions entered
    /// on words too, as many as the native stack has room for. What it gives is for [`Slab::left`].
    #[inline(always)]
    fn enter(&mut self, ctx: Ctx<L>, words: bool) -> Entered<L> {
        if self.top.is_null() {
            self.onward();
        }
        let last = self.bind(ctx);
        self.words_end = std::ptr::null_mut();
        if L::JIT_FUNCTION.is_some() {
            if words {
                let room = self.headroom().unwrap_or(0).saturating_sub(helpers::CALL_HEADROOM) / WORDS_STACK;
                let free = self.free();
                let free = if free < SLAB_FRAMES / 2 && free < room { self.onward() } else { free };
                self.words_end = self.top.wrapping_add(room.min(free));
            }
            // Those that others end at are the first ones only.
            self.end = if self.at == 0 { self.stop() } else { self.top };
        }
        last
    }

    /// The native code entered last left.
    #[inline(always)]
    fn left(&mut self, last: Entered<L>) {
        self.space.ctx = last.ctx;
        // A helper may have reentered and provisioned the first part. Keep that empty
        // part available, just as when we provision it ourselves in `enter`.
        if last.ends[0].is_null() {
            return;
        }
        self.at = last.at;
        [self.top, self.end, self.words_end] = last.ends;
    }

    /// Past the last frame of the part in use.
    fn stop(&self) -> *mut Frame<L> {
        self.first().cast_mut().wrapping_add(SLAB_FRAMES)
    }

    /// The frames from `top` on.
    fn free(&self) -> usize {
        // SAFETY: both are in the part in use, or at its end.
        unsafe { self.stop().offset_from(self.top) as usize }
    }

    /// Go on in the next part, unless there are [`SLAB_MOST`] frames: how many there are from `top` on.
    #[cold]
    #[inline(never)]
    fn onward(&mut self) -> usize {
        let next = if self.space.parts.is_empty() { 0 } else { self.at + 1 };
        if next == self.space.parts.len() {
            if next == SLAB_MOST / SLAB_FRAMES {
                return self.free();
            }
            let context: *mut Ctx<L> = &mut self.space.ctx;
            let part = match idle_space::<L>().and_then(|mut space| space.parts.pop()) {
                Some(mut part) => {
                    part.iter_mut().for_each(|f| f.interp = context);
                    part
                }
                None => (0..SLAB_FRAMES).map(|_| Frame { interp: context, ..blank_frame::<L>() }).collect(),
            };
            self.space.parts.push(part);
        }
        self.at = next;
        self.top = self.space.parts[next].as_mut_ptr();
        self.end = self.stop();
        SLAB_FRAMES
    }

    /// As many empty registers as an instruction can name.
    fn room(&mut self) -> *mut L::Value {
        let room = &mut self.space.room;
        if room.is_empty() {
            room.resize_with(256, L::Value::default);
        }
        room.as_mut_ptr()
    }

    /// Have what runs below the code of `f` use the frames past it. What it gives is the `top` to put
    /// back.
    fn past(&mut self, f: *mut Frame<L>) -> *mut Frame<L> {
        if self.top.is_null() {
            self.onward();
        }
        let top = self.top;
        if self.space.parts[self.at].as_ptr_range().contains(&f.cast_const()) {
            // SAFETY: it is one of them.
            self.top = unsafe { f.add(1) };
        }
        top
    }
}

/// Header offsets: equal for every language (the value is 16 bytes with 8-byte alignment).
mod off {
    use super::Tail;
    use crate::exec::JitFrame;
    use std::mem::offset_of;

    #[repr(C, align(8))]
    struct V16([u8; 16]);
    type F = JitFrame<V16, (), (), Tail>;

    pub(super) const EXCEPTION: i32 = offset_of!(F, exception) as i32;
    pub(super) const SLOTS: i32 = offset_of!(F, slots) as i32;
    pub(super) const CONSTS: i32 = offset_of!(F, consts) as i32;
    pub(super) const RESUME: i32 = offset_of!(F, resume) as i32;
    const TAIL: usize = offset_of!(F, tail);
    pub(super) const SCRATCH: i32 = (TAIL + offset_of!(Tail, scratch)) as i32;
    pub(super) const UPVALS: i32 = (TAIL + offset_of!(Tail, upvals)) as i32;
    pub(super) const RAISED: i32 = (TAIL + offset_of!(Tail, raised)) as i32;
    pub(super) const BASE: i32 = (TAIL + offset_of!(Tail, base)) as i32;
    pub(super) const SCOPE: i32 = (TAIL + offset_of!(Tail, scope)) as i32;
    pub(super) const CLOSURE: i32 = (TAIL + offset_of!(Tail, closure)) as i32;
    pub(super) const AT: i32 = (TAIL + offset_of!(Tail, at)) as i32;
    pub(super) const LATE: i32 = (TAIL + offset_of!(Tail, late)) as i32;
    pub(super) const HANDS: i32 = (TAIL + offset_of!(Tail, hands)) as i32;
    pub(super) const FUNC: i32 = (TAIL + offset_of!(Tail, func)) as i32;
    pub(super) const PLACES: i32 = (TAIL + offset_of!(Tail, places)) as i32;
    const _: () = assert!(EXCEPTION == 0 && AT % 8 == 0 && LATE == AT + 4);
}

const _: () = assert!(VALUE_LAYOUT.size == 16 && VALUE_LAYOUT.tag_offset == 0);

/// One compiled prototype.
pub(super) struct Native {
    _keep: Box<dyn std::any::Any>,
    /// How long the code is.
    len: usize,
    entry: usize,
    /// Log the first observed transfer into this image.
    log_image_entry: Cell<bool>,
    /// An OSR-only region, with no function entry or direct-call target.
    trace: bool,
    /// Another independent trace of this prototype. The compile budget bounds
    /// the chain. Whole functions and AOT images never use this link.
    next_trace: std::cell::OnceCell<Rc<Native>>,
    /// Loop header pcs: entry `k` (`frame.resume`) is `osr[k - 1]`.
    osr: Vec<u32>,
    /// `(header, last backedge)` of the loops with an entry.
    loops: Vec<(u32, u32)>,
    /// Pcs of speculation guards (their resume exits count toward widening), sorted.
    guarded: Vec<u32>,
    /// `(exit pc, read pc)`: exits after typed reads, counted toward widening the read.
    read_guards: Vec<(u32, u32, u32)>,
    /// Pcs where the code leaves because a slow path did not produce what the code behind it
    /// was compiled for, sorted.
    fact_exits: Vec<u32>,
    /// Pcs where the code leaves because nothing had gone on there before it was compiled, sorted.
    untaken: Vec<u32>,
    /// It is for the only closure of its prototype.
    only: bool,
    /// The addresses of the flags of the values it takes for steady, which `_cells` keeps.
    steady: Vec<usize>,
    /// The code was found to leave at slow paths too often ([`skip`]).
    skips_told: Cell<bool>,
    /// The heads of the loops that had not run before it was compiled: they have no entry.
    idle: Vec<u32>,
    /// Headers of the loops without an entry as a loop around them has one: to enter a loop from two
    /// sides takes a copy of what is around it, of which each is optimized.
    inner: Vec<u32>,
    /// The code compiled quickly from the same IR, which enters the loops in `inner`.
    quick: Option<Rc<Native>>,
    /// It is for the rest of the only call there was, and has no start.
    onward: bool,
    /// The code that other calls enter then.
    start: Option<Rc<Native>>,
    /// Where the code leaves when a guard of the instructions from there on fails, which it counts
    /// itself, sorted.
    left: Vec<u32>,
    /// Those guards, and how often each failed.
    misses: Rc<translate::Misses>,
    /// Per entry: the unboxed registers live there and their kinds.
    entries: Vec<Vec<(u8, analyze::Kind)>>,
    /// The call-site caches the code reads (dropped with it).
    _cells: Rc<dyn std::any::Any>,
}

/// Enter a compiled body on the innermost VM frame. A native tail
/// transfer reuses the same JIT frame but changes all its closure data.
///
/// # Safety
/// `jf` points to a live frame with an initialized interpreter context.
/// `native` owns the entry for the current prototype and keeps its
/// executable memory alive even if the body releases its closure.
#[inline]
unsafe fn invoke<L: Lang>(jf: *mut Frame<L>, native: &Native, entry: u32) -> u64 {
    let th = &mut *(*(*jf).interp).th;
    let frame = *th.frames.last().unwrap_unchecked();
    let p = frame.proto();
    native.log_first_entry(&p.name, entry);
    (*jf).tail.upvals = (*frame.closure).upvals.as_ptr() as *const u8;
    (*jf).tail.raised = 1;
    (*jf).tail.base = frame.base as usize;
    (*jf).tail.closure = frame.closure.cast();
    (*jf).tail.scope = (*(*(*jf).interp).lang).jit_scope();
    (*jf).tail.late = 0;
    let tails = std::mem::replace(&mut th.jit.tails, frame.tails);
    (*jf).slots = th.stack.as_mut_ptr().add(frame.base as usize);
    (*jf).consts = p.consts.as_ptr();
    (*jf).resume = entry as u64;
    (*jf).chunk = p;
    let code = std::mem::transmute::<usize, native::Entry<Frame<L>>>(native.entry);
    let word = code(jf);
    (*jf).resume = 0;
    (*(*(*jf).interp).th).jit.tails = tails;
    word
}

impl Native {
    /// Whether all it took for given holds.
    fn is_steady(&self) -> bool {
        // SAFETY: the code keeps the flags.
        self.steady.iter().all(|&at| unsafe { *(at as *const u32) } == 1)
    }

    fn valid_for<L: Lang>(&self, p: &Proto<L>) -> bool {
        (!self.only || p.closures.get() == 1) && self.is_steady()
    }

    fn of(rest: translate::Rest, len: usize, entry: usize, keep: Box<dyn std::any::Any>) -> Native {
        Native {
            _keep: keep,
            len,
            entry,
            log_image_entry: Cell::new(false),
            trace: rest.trace,
            next_trace: Default::default(),
            osr: rest.osr,
            loops: rest.loops,
            guarded: rest.guarded,
            read_guards: rest.read_guards,
            fact_exits: rest.fact_exits,
            untaken: rest.untaken,
            only: rest.only,
            steady: rest.steady,
            skips_told: Cell::new(false),
            idle: rest.idle,
            inner: rest.inner,
            quick: None,
            onward: rest.onward,
            start: None,
            left: rest.left,
            misses: rest.misses,
            entries: rest.entries,
            _cells: rest.cells,
        }
    }

    #[inline]
    fn log_first_entry(&self, name: &str, entry: u32) {
        if self.log_image_entry.get() {
            self.log_image_entry.set(false);
            log(format_args!("entering native image for {name} (entry {entry})"));
        }
    }

    fn osr_entry(&self, pc: usize) -> u32 {
        if self.trace {
            let mut n = self;
            let mut index = 1;
            loop {
                if n.osr[0] as usize == pc {
                    return index;
                }
                let Some(next) = n.next_trace.get() else { return 0 };
                n = next;
                index += 1;
            }
        }
        match (self.osr.iter().position(|&h| h as usize == pc), &self.quick) {
            (Some(k), _) => k as u32 + 1,
            (None, Some(quick)) if self.inner.contains(&(pc as u32)) => match quick.osr_entry(pc) {
                0 => 0,
                k => k | QUICK_ENTRY,
            },
            _ => 0,
        }
    }

    /// The code a call enters.
    fn at_start(self: &Rc<Native>) -> &Rc<Native> {
        self.start.as_ref().unwrap_or(self)
    }

    /// Whether the code leaves at `pc` for a reason it knows.
    fn leaves_at(&self, pc: usize) -> bool {
        let pc = pc as u32;
        [&self.untaken, &self.left, &self.guarded, &self.fact_exits].iter().any(|pcs| pcs.binary_search(&pc).is_ok())
            || self.read_guards.binary_search_by_key(&pc, |g| g.0).is_ok()
    }

    /// The code that left at `pc`, this or the one for its start.
    fn that_left(self: &Rc<Native>, pc: usize) -> &Rc<Native> {
        self.start.as_ref().filter(|s| !self.leaves_at(pc) && s.leaves_at(pc)).unwrap_or(self)
    }

    /// Whether the function was called while it had this code.
    fn started(&self) -> bool {
        self.misses.started.get() != 0 || self.start.as_ref().is_some_and(|s| s.misses.started.get() != 0)
    }

    /// Whether `pc` is in a loop native code enters.
    fn osr_covers(&self, pc: usize) -> bool {
        self.loops.iter().any(|&(h, b)| (h as usize..=b as usize).contains(&pc))
    }
}

/// An entry of [`Native::quick`].
const QUICK_ENTRY: u32 = 1 << 31;

/// A compile in flight on the background thread.
struct Pending {
    at: Arc<Underway>,
    /// What there is to know of the code, once this thread has it.
    rest: Option<translate::Rest>,
    /// The code compiled quickly is still to be installed.
    quick: bool,
    /// The code there is stays until the optimized one is done.
    patient: bool,
    /// The job that makes the optimized code, until the quick code has shown to be worth it ([`warm`]).
    held: Option<Held>,
    generation: u32,
}

impl Pending {
    /// Whether a compile is at work, or its code waits to be installed.
    fn in_flight(&self) -> bool {
        self.rest.is_none() || self.held.as_ref().is_none_or(|h| h.queued) || self.quick
    }

    /// Until the quick body is installed, a warm poll belongs to the old
    /// code. Taking its successor's job would make `poll` treat that quick
    /// body as one without saved IR and cancel its queued optimization.
    fn warm_job(&self) -> Option<&Held> {
        self.held.as_ref().filter(|_| !self.quick)
    }
}

/// A compile as both threads know it.
#[derive(Default)]
struct Underway {
    /// Builds the IR; until that starts, or nobody wants it any more.
    start: Mutex<Option<Handed<Box<dyn FnOnce() -> Start>>>>,
    built: CompileSlot<Handed<Built>>,
    quick: Compiled,
    best: Compiled,
    /// Nobody waits for the code any more.
    dropped: AtomicBool,
}

/// What two threads hand each other as a whole, for one of them to use at a time.
struct Handed<T>(T);

// SAFETY: made only of what nothing outside of it shares, but for memory that both threads just read
// (see `frozen`). It is dropped by the thread of the functions.
unsafe impl<T> Send for Handed<T> {}

impl<T> Handed<T> {
    fn take(self) -> T {
        self.0
    }
}

/// What building gives the thread that does it.
struct Start {
    func: Option<(lumen_codegen::Function, translate::Classes)>,
    /// [`translate::Rest::counts`].
    counts: Option<usize>,
    cut: Option<translate::Cut>,
    settle: Settle,
}

/// Gives what there is to know of the code, or why there is none, and what keeps the function until
/// that is dealt with. For the thread of the functions.
type Settle = Box<dyn FnOnce() -> (Result<translate::Rest, String>, Rc<dyn std::any::Any>)>;

/// What building gives the thread of the functions.
struct Built {
    settle: Settle,
    /// There will be quickly compiled code.
    quick: bool,
    held: Option<Held>,
}

/// A job for the workers that is not sent yet. It is in the slot when the quick code is there, unless
/// there were too many: then the IR has to be built anew.
struct Held {
    job: Arc<Mutex<Option<native::worker::Job>>>,
    /// Counted in [`HELD`].
    insts: usize,
    /// It waits behind all other jobs, for a function that is known to run a lot: one of them takes it
    /// from the slot.
    queued: bool,
}

/// IR for a job that may never run, which then gives the memory back.
struct Loan(Option<lumen_codegen::Function>);

impl Loan {
    fn take(mut self) -> lumen_codegen::Function {
        self.0.take().expect("taken once")
    }
}

impl Drop for Loan {
    fn drop(&mut self) {
        if let Some(func) = self.0.take() {
            func.give_back();
        }
    }
}

/// The IR instructions of all jobs in [`Held`]s of the process, and how many there may be: they take
/// some hundred bytes each.
static HELD: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
const HELD_MAX: usize = 1 << 14;

impl Drop for Held {
    fn drop(&mut self) {
        HELD.fetch_sub(self.insts, Ordering::Relaxed);
    }
}

type Compiled = CompileSlot<Result<native::Payload, String>>;

impl Drop for Pending {
    fn drop(&mut self) {
        self.at.dropped.store(true, Ordering::Relaxed);
        let _ = WAITING.try_with(|w| w.borrow_mut().0.retain(|(at, ..)| !Arc::ptr_eq(at, &self.at)));
        if self.rest.is_some() {
            return;
        }
        // The functions the other thread looks into are dropped here, and not while it does.
        let start = lock(&self.at.start).take();
        if start.is_none() {
            let outdated = Outdated(self.at.clone());
            if DEFERS.try_with(Cell::get).unwrap_or(false) && !self.at.built.is_done() {
                // It counts in `FINISHED` once it is done, which has this thread look here.
                let _ = OUTDATED.try_with(|o| o.borrow_mut().push(outdated));
            }
        }
    }
}

/// A compile that nobody waits for, and whose building thread may still look into functions of this one.
struct Outdated(Arc<Underway>);

impl Drop for Outdated {
    fn drop(&mut self) {
        while !self.0.built.is_done() {
            if lumen_os::thread::is_last_of_process() {
                // Nobody builds it any more. What it refers to goes with the process.
                std::mem::forget(self.0.clone());
                return;
            }
            std::thread::yield_now();
        }
        drop(self.0.built.take());
    }
}

/// Drop the outdated compiles that are done, or `all` of them.
fn drop_outdated(all: bool) {
    let gone = OUTDATED.try_with(|o| {
        let mut o = o.borrow_mut();
        let (gone, stay): (Vec<_>, Vec<_>) = std::mem::take(&mut *o).into_iter().partition(|p: &Outdated| all || p.0.built.is_done());
        *o = stay;
        gone
    });
    drop(gone);
}

/// Let this thread go on while a compile it gave up is still at work. Whoever says so calls
/// [`forget_waiting`] before what its functions refer to goes.
pub fn defer_outdated() {
    // Use the same backing for the engine's first buffers as for those
    // handed back by the workers. The queue may start much later.
    #[cfg(target_os = "macos")]
    lumen_os::jitmem::use_data_pages();
    DEFERS.set(true);
}

fn lock<T>(of: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    of.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Compiles that finished in the background, in the whole process.
static FINISHED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The entry that is waiting for its code.
#[derive(Clone, Copy)]
enum PendingEntry {
    Body,
    Words,
}

/// Calls back on the owning thread, for any of the languages.
trait Waiter {
    fn poll(&self, entry: PendingEntry);
    fn forget(&self, entry: PendingEntry);
}

impl<L: Lang> Waiter for Proto<L> {
    fn poll(&self, entry: PendingEntry) {
        match entry {
            PendingEntry::Body => { poll(self); }
            PendingEntry::Words => poll_words(self),
        }
    }

    fn forget(&self, entry: PendingEntry) {
        match entry {
            PendingEntry::Body => forget(self),
            PendingEntry::Words => {
                for w in self.jit.all_words() {
                    let pending = w.code.borrow_mut().pending.take();
                    drop(pending);
                }
            }
        }
    }
}

type Waiting = (Arc<Underway>, std::rc::Weak<dyn Waiter>, PendingEntry);

/// What this thread waits for. An engine can outlive it when their thread ends, and would not find it any more.
struct AllWaiting(Vec<Waiting>);

impl Drop for AllWaiting {
    fn drop(&mut self) {
        let _ = DEFERS.try_with(|defers| defers.set(false));
        forget_all(std::mem::take(&mut self.0));
    }
}

thread_local! {
    /// [`FINISHED`] when this thread last installed what was there.
    static LOOKED: Cell<u32> = const { Cell::new(0) };
    static WAITING: RefCell<AllWaiting> = const { RefCell::new(AllWaiting(Vec::new())) };
    static OUTDATED: RefCell<Vec<Outdated>> = const { RefCell::new(Vec::new()) };
    /// See [`defer_outdated`].
    static DEFERS: Cell<bool> = const { Cell::new(false) };
}

/// Whether there is code that this thread may wait for and did not look at.
pub(super) fn any_finished() -> bool {
    LOOKED.get() != FINISHED.load(Ordering::Relaxed)
}

/// Install the code this thread waits for that is done.
#[inline(always)]
pub(super) fn install_finished() {
    let n = FINISHED.load(Ordering::Relaxed);
    if LOOKED.get() != n {
        LOOKED.set(n);
        poll_waiting();
    }
}

#[cold]
fn poll_waiting() {
    drop_outdated(false);
    let waiting = WAITING.with_borrow(|w| w.0.clone());
    visit_pending(waiting, |p, entry| p.poll(entry));
}

/// Give up the compiles this thread waits for, and what was found out for others. They keep functions and
/// values, so an engine does this before it goes; for another one of the thread they start anew.
pub fn forget_waiting() {
    frozen::forget_looks();
    forget_all(WAITING.try_with(|w| w.borrow().0.clone()).unwrap_or_default());
    drop_outdated(true);
}

fn forget_all(waiting: Vec<Waiting>) {
    visit_pending(waiting, |p, entry| p.forget(entry));
}

/// A pending compile may itself be the last owner of the prototype. Hold
/// it for the whole callback, including the other argument counts after a
/// cancelled or superseded compile. Do not retain it between callbacks.
fn visit_pending(waiting: Vec<Waiting>, visit: impl Fn(&dyn Waiter, PendingEntry)) {
    for (at, p, entry) in waiting {
        if at.dropped.load(Ordering::Relaxed) {
            continue;
        }
        if let Some(p) = p.upgrade() {
            visit(&*p, entry);
        }
    }
}

#[test]
fn cancelling_the_last_job_keeps_the_waiter_until_the_callback_returns() {
    struct Owner(RefCell<Option<Rc<Self>>>);

    impl Waiter for Owner {
        fn poll(&self, _: PendingEntry) {
            unreachable!()
        }

        fn forget(&self, _: PendingEntry) {
            let job = self.0.take().unwrap();
            let owner = Rc::downgrade(&job);
            drop(job);
            assert!(owner.upgrade().is_some());
        }
    }

    let owner = Rc::new(Owner(RefCell::new(None)));
    let weak: std::rc::Weak<dyn Waiter> = Rc::<Owner>::downgrade(&owner);
    owner.0.replace(Some(owner.clone()));
    drop(owner);
    let at = Arc::new(Underway::default());
    forget_all(vec![(at, weak.clone(), PendingEntry::Words)]);
    assert!(weak.upgrade().is_none());
}

/// Go on without the compile of `p` in flight.
fn forget<L: Lang>(p: &Proto<L>) {
    let pending = p.jit.pending.take();
    if pending.as_ref().is_some_and(Pending::in_flight) {
        p.jit.compiles.set(p.jit.compiles.get().saturating_sub(1));
        p.tier.fstate.set(if p.jit.native.borrow().is_some() { FS_CODE } else { FS_COLD });
    }
    // It may be all that keeps `p`.
    drop(pending);
}

/// IR below this many instructions is optimized at once.
const QUICK_INSTS: usize = if cfg!(target_family = "wasm") { 1500 } else { 400 };
/// The code words quickly compiled code runs before it is optimized.
const WARM_WORK: i64 = if cfg!(target_family = "wasm") { 1_000_000 } else { 300_000 };
/// Optimizing compiles of a unit given up because its quick code showed a wrong guess.
const GIVEN_UP_MAX: u32 = 6;

/// Per-prototype JIT state (`Proto::jit`).
#[derive(Default)]
#[repr(C)]
pub struct ProtoJit {
    // The interpreter reads these at every call.
    /// Per last word, either the kinds ([`FB_NUM`] / [`FB_OTHER`]) produced by
    /// a read or a pair of branch counters. These opcodes are disjoint.
    /// Allocated on the first sample, never just to translate or load code.
    fb: std::cell::OnceCell<Box<[Cell<Sample>]>>,
    /// `Lang::CALL_FEEDBACK`: per code word, the [`callee_key`] of the prototype the call instruction
    /// ending there entered in the interpreter (0: none yet, [`CALLEE_NATIVE`]:
    /// only natives that nothing more is known of, [`CALLEE_MANY`]: more than one),
    /// allocated at the first call; `callee_keep` holds a weak reference to each one, past
    /// [`MOST_CALLEES`] of a call only to one more, and an empty one for a callee of another kind.
    callees: std::cell::OnceCell<Box<[Cell<u32>]>>,
    /// Per code word, the [`callee_key`] of the first native that the call ending there made and that nothing
    /// more is known of.
    plain: std::cell::OnceCell<Box<[Cell<u32>]>>,
    native: RefCell<Option<Rc<Native>>>,
    /// The entry native code calls directly (0: none; vararg prototypes are never called
    /// directly) and the constants it runs against.
    pub(super) dentry: Cell<usize>,
    pub(super) dconsts: Cell<usize>,
    /// The code that takes the arguments on words.
    on_words: WordCode,
    /// That of a function that makes lists of its arguments, by the number of these ([`PerCount`]), and where
    /// native code finds it.
    listed: std::cell::OnceCell<Box<[WordCode; MOST_LISTED]>>,
    listed_at: Cell<usize>,
    /// Its native code pushes handlers, and keeps [`Tail::hands`].
    pub(super) catches: Cell<bool>,
    /// What [`Proto::left_loops`] goes through.
    leaving: std::cell::OnceCell<Box<[profile::Leaving]>>,
    compiles: Cell<u32>,
    entry_fails: Cell<u32>,
    deopts: RefCell<Vec<(u32, u32)>>,
    /// Pcs whose speculation failed too often: they take the generic path.
    widen_pcs: RefCell<Vec<u32>>,
    /// Arithmetic pcs (and the reads feeding them) whose number guards failed on integers:
    /// they speculate on integers instead (languages with `JitSpec::int_tag`).
    int_pcs: RefCell<Vec<u32>>,
    /// Arithmetic pcs whose integers left the range native code keeps (`JitSpec::num_ints`):
    /// they compute in numbers.
    num_pcs: RefCell<Vec<u32>>,
    /// Registers whose entry values were not the integers the code assumed: numbers there.
    num_regs: Cell<[u64; 4]>,
    /// Registers that stay boxed (their guards at the entry of a loop failed).
    widen_regs: Cell<[u64; 4]>,
    /// Registers whose values in a call were of other kinds: what comes in stays boxed, what the
    /// function writes there does not.
    widen_params: Cell<[u64; 4]>,
    /// Registers that held a denied tag when a loop was entered: their checked moves check.
    hole_regs: Cell<[u64; 4]>,
    /// Pcs that left native code `DEOPT_LIMIT` times without a speculation to widen there (a
    /// helper that deopts, an op native code does not run): their loops stay interpreted, so a
    /// loop does not pay a native entry and exit per iteration.
    exit_pcs: RefCell<Vec<u32>>,
    /// [`Native::fact_exits`] taken too often: the code behind them assumes nothing.
    loose_pcs: RefCell<Vec<u32>>,
    home: std::cell::OnceCell<profile::HomeOf>,
    /// Compiles [`leave_out`] and [`skip`] asked for, and the latter alone.
    left_out: Cell<u32>,
    /// Compiles for the sake of other containers (see [`wider`]).
    widened: Cell<u32>,
    skipped: Cell<u32>,
    /// The instructions whose slow paths are compiled as native code kept leaving at them, and those
    /// the code that runs left at.
    slow_pcs: RefCell<Vec<u32>>,
    skips: RefCell<Vec<u32>>,
    /// How often the fast way of the instruction ending at each word declined, up to 255.
    declined: std::cell::OnceCell<Box<[Cell<u8>]>>,
    /// Nanoseconds the code that runs lost by what it was not compiled for ([`lose`]).
    lost: Cell<u64>,
    /// The compile asked for now has no hurry.
    patient: Cell<bool>,
    /// When it was compiled first.
    since: Cell<Option<Instant>>,
    /// Where an activation was last seen at a loop or leaving native code.
    place: Cell<u32>,
    /// It was called again after its first compile, or more than once before.
    called: Cell<bool>,
    /// The [`Native::untaken`] pcs native code left at, and how often.
    taken_pcs: RefCell<Vec<(u32, u32)>>,
    /// Compiles [`take`] asked for.
    took: Cell<u32>,
    /// Compiles for the sake of the loops in [`Native::idle`], and the turns the interpreter
    /// made of them since the last.
    woken: Cell<u32>,
    idle_turns: Cell<u32>,
    /// The loops inside of others that get an entry of their own as the interpreter was found to
    /// stay in them, and how many turns of such loops it made since when.
    inner_pcs: RefCell<Vec<u32>>,
    inner_turns: Cell<(u32, Option<Instant>)>,
    starved: Cell<Starvation>,
    pending: RefCell<Option<Pending>>,
    /// See [`GIVEN_UP_MAX`].
    given_up: Cell<u32>,
    /// Its quick code ran enough once ([`warm`]).
    hot: Cell<bool>,
    /// Installation number for spliced calls. Recycled entry addresses cannot identify code.
    revision: Cell<usize>,
    /// Cached across backedges. A policy rejection is not a permanent tier failure:
    /// a host can still request native code or change its compilation policy.
    leaf: std::cell::OnceCell<Leaf>,
    /// Static method eligibility, checked only after the call threshold.
    hot_method: std::cell::OnceCell<bool>,
    /// Last hot header with no path back to itself through supported operations.
    trace_miss: Cell<Option<u32>>,
    callee_keep: RefCell<Vec<(u32, std::rc::Weak<dyn std::any::Any>)>>,
    /// The math functions called ([`Lang::math_call`]), at the sites `callees` holds the payload
    /// of one value for.
    math: RefCell<Vec<MathSite>>,
    /// The element walks called ([`Lang::each_call`]), at the sites `callees` holds the payload
    /// of one value for.
    natives: RefCell<Vec<NativeSite>>,
    /// The calls that what they call passed on.
    passes: RefCell<Vec<PassSite>>,
    stand_ins: RefCell<Vec<StandIn>>,
    /// See [`ProtoJit::note_maker`].
    makers: RefCell<Vec<(u32, Pin)>>,
    /// Counts the changes of `callees` and of what goes with them, from `callee_keep` to `makers`.
    noted: Cell<u32>,
    /// `noted` as it was for the last compile of the function's own code.
    told: Cell<u32>,
    /// What compiles found out about the function ([`frozen::Looks`]).
    looks: RefCell<Option<Rc<dyn frozen::Shelf>>>,
    words: u32,
}

/// What keeps something for the code of several units. Compile threads take references to it, but the
/// last one stays with the thread of the engine.
pub type Pin = Arc<dyn std::any::Any>;

/// A call site that called one element walk.
#[derive(Clone)]
pub(super) struct NativeSite {
    last: u32,
    pub(super) what: NativeUse,
    /// Tag and payload word of the native.
    pub(super) word: (u8, u64),
    /// Those of the called value, where the native is the call's first argument.
    pub(super) by: Option<(u8, u64)>,
    /// What keeps the words those values'.
    pub(super) pin: Pin,
}

/// A call site whose callee passed the call on ([`Lang::passes_call`]). What the site has of callees is
/// of those that it was passed to.
#[derive(Clone)]
pub(super) struct PassSite {
    last: u32,
    /// None once it had callees that do so in several ways, or by another value.
    call: Option<super::PassedCall>,
    /// Tag and payload word of what passes it on.
    pub(super) word: (u8, u64),
    /// What keeps the word that value's.
    pub(super) pin: Pin,
    /// With how many arguments, while they were always as many.
    pub(super) count: Option<usize>,
    /// The words of [`Lang::held_call`].
    pub(super) held: Option<Arc<[u64]>>,
    /// Several values passed it on, each with as many words.
    pub(super) several: bool,
}

/// A body behind a non-direct call. Only a native's callback needs a stand-in function.
struct StandIn {
    last: u32,
    function: Option<Pin>,
    /// The prototype of the callback; dead when there were others.
    of: std::rc::Weak<dyn std::any::Any>,
}

/// How many arguments the code is for that a function is entered on words in, when it makes lists of them:
/// it is compiled for each number of its own.
type PerCount = Option<u8>;

/// The numbers of arguments that there is such code for: those below this.
const MOST_LISTED: usize = 6;

/// The entry of the code that is entered on words (0: none), and what there is to that.
#[derive(Default)]
struct WordCode {
    entry: Cell<usize>,
    code: RefCell<OnWords>,
}

/// The code of a function that is entered on words ([`words`]).
#[derive(Default)]
struct OnWords {
    /// Requests from native callers while the interpreter has little feedback.
    requests: u32,
    code: Option<Rc<Native>>,
    pending: Option<Pending>,
    /// Compiles so far.
    compiles: u32,
    /// Those of them whose code took too much of the stack.
    large: u8,
    /// There is to be none.
    refused: bool,
    /// What was refused could not be told from what was seen so far: it may be asked for again when the
    /// function's own code is made anew.
    unseen: bool,
}

impl OnWords {
    /// A native caller may see a cold callee once. Wait for the same call
    /// threshold as ordinary entries, but let a hot loop pay for its code
    /// immediately. Replacements already have evidence from guard failures.
    fn gathering(&mut self, heat: u32) -> bool {
        if self.compiles != 0 || heat >= LOOP_HEAT || self.requests >= FN_CALLS {
            return false;
        }
        self.requests += 1;
        self.requests < FN_CALLS
    }
}

#[test]
fn packed_entry_waits_only_for_a_first_cold_request() {
    let mut entry = OnWords::default();
    for _ in 1..FN_CALLS {
        assert!(entry.gathering(0));
    }
    assert!(!entry.gathering(0));
    assert!(!entry.gathering(0));
    let mut active = OnWords::default();
    assert!(active.gathering(LOOP_HEAT - 1));
    assert!(!active.gathering(LOOP_HEAT));
    active.compiles = 1;
    assert!(!active.gathering(0));
}

const CALLEE_NATIVE: u32 = 1;
const CALLEE_MANY: u32 = 2;
/// The callees of a call that are told apart.
const MOST_CALLEES: usize = 4;

/// What stands for a callee by its address, or the payload of its value, in the table of a function's
/// calls. Two may have the same: native code tells them apart by a guard.
#[inline(always)]
fn callee_key(at: usize) -> u32 {
    ((at >> 4) as u32).max(CALLEE_MANY + 1)
}

/// A call site that called one math function.
#[derive(Clone)]
pub(super) struct MathSite {
    last: u32,
    pub(super) call: super::MathCall,
    /// Tag and payload word of the called value, and of the argument `call.at` names.
    pub(super) words: [(u8, u64); 2],
    /// What keeps the words those values'.
    pub(super) pin: Pin,
}

/// The tag and the payload word of a value.
fn words_of<V: crate::value::VmValue>(v: &V) -> (u8, u64) {
    let p = std::ptr::from_ref(v).cast::<u8>();
    // SAFETY: the layout contract of `VmValue`. The payload is read pointer-wide: on 32-bit hosts
    // the upper half of a handle's is padding.
    unsafe { (*p, *p.add(VALUE_LAYOUT.payload_offset).cast::<usize>() as u64) }
}

/// The feedback of an instruction.
pub(super) type Sample = u32;
/// Feedback bits: the instruction produced a number / a value of another kind.
pub(super) const FB_NUM: Sample = 1;
pub(super) const FB_OTHER: Sample = 2;
/// An element site's container was ordinary or neither kind ([`ElemClass`]).
pub(super) const FB_ELEM_PLAIN: Sample = 4;
/// An element site's container was a view; the bits from [`FB_KINDS`] on hold its kinds
/// ([`ViewKinds`]).
pub(super) const FB_ELEM_VIEW: Sample = 8;
const FB_KINDS: u32 = 4;
/// With no view seen: an element site stored behind the last element of a list.
const FB_ELEM_GREW: Sample = 1 << 4;
/// With no view seen: an element site had a key that is no number.
const FB_ELEM_NAMED: Sample = 1 << 5;
/// With no view seen: an element site's container was a text.
const FB_ELEM_TEXT: Sample = 1 << 6;
/// A field read's receiver had none of the tags that fields are found of ([`IcFieldSpec::tags`]).
const FB_FIELD_OTHER: Sample = 1 << 6;
/// A compare for equality had two numbers, none of them NaN, or anything else. (Above what a
/// conditional jump counts.)
const FB_EQ_NUMS: Sample = 1 << 24;
const FB_EQ_OTHER: Sample = 1 << 25;
/// A step of a loop went by index, over entries, or over entries that make pairs.
const FB_STEP_INDEX: Sample = 1;
const FB_STEP_ENTRY: Sample = 2;
const FB_STEP_PAIR: Sample = 4;
/// The loop asked its iterator itself.
const FB_STEP_ASKED: Sample = 8;
/// The step gave the index of the element, or that and the element.
const FB_STEP_PLACE: Sample = 16;
const FB_STEP_PLACED: Sample = 32;
const FB_STEP_TEXT: Sample = 64;
const FB_STEP_RESUME: Sample = 128;


impl ProtoJit {
    /// Whether the function, whose calls `tier` counts, was called again after its first compile, or more than
    /// once before.
    fn called_again(&self, tier: &crate::exec::tier::TierCounters) -> bool {
        self.called.get() || tier.calls.get() > 1 || self.native.borrow().as_ref().is_some_and(|n| n.started())
    }

    /// What a compile of the prototype starts from now, entered with registers `regs` (at loop
    /// header `header`, if any). `once`: the only call so far, if there was no other, is a long one.
    fn hints(&self, regs: Vec<analyze::Held>, header: Option<usize>, call_epoch: usize, eager: bool, once: bool) -> translate::Hints {
        let first = !self.called.get();
        translate::Hints {
            regs,
            header,
            widen_pcs: self.widen_pcs.borrow().clone(),
            int_pcs: self.int_pcs.borrow().clone(),
            num_pcs: self.num_pcs.borrow().clone(),
            num_regs: self.num_regs.get(),
            widen_regs: self.widen_regs.get(),
            widen_params: self.widen_params.get(),
            hole_regs: self.hole_regs.get(),
            exit_pcs: self.exit_pcs.borrow().clone(),
            loose_pcs: self.loose_pcs.borrow().clone(),
            slow_pcs: self.slow_pcs.borrow().clone(),
            slow_all: self.skipped.get() > 1,
            taken_pcs: (!eager && self.took.get() < TAKEN_MAX).then(|| self.taken_pcs.borrow().iter().map(|&(pc, _)| pc).collect()),
            idle_loops: !eager && self.woken.get() < WOKEN_MAX,
            onward: (once && first && !eager && self.woken.get() < WOKEN_MAX).then(|| self.place.get()),
            first,
            inner_pcs: (!eager && self.inner_pcs.borrow().len() < INNER_MAX).then(|| self.inner_pcs.borrow().clone()),
            leave: !eager && self.left_out.get() < LEFT_OUT_MAX,
            plain: Vec::new(),
            given: None,
            large: 0,
            background_version: 0,
            speculate: !eager,
            call_epoch,
            aot: false,
            metered: false,
            slots: Vec::new(),
        }
    }

    /// The code that is entered on words with `given` arguments.
    fn word_code(&self, given: PerCount) -> &WordCode {
        let Some(n) = given else { return &self.on_words };
        let all = self.listed.get_or_init(Default::default);
        self.listed_at.set(all.as_ptr() as usize);
        &all[n as usize]
    }

    fn words_code(&self, given: PerCount) -> &RefCell<OnWords> {
        &self.word_code(given).code
    }

    /// All there is that is entered on words: by [`PerCount`], its `None` first.
    fn all_words(&self) -> impl Iterator<Item = &WordCode> {
        std::iter::once(&self.on_words).chain(self.listed.get().into_iter().flat_map(|all| all.iter()))
    }

    /// The bytes of the native code and of what was noted for it.
    pub(super) fn bytes(&self) -> usize {
        fn code(native: &Native) -> usize {
            let others = [native.next_trace.get(), native.quick.as_ref(), native.start.as_ref()];
            size_of::<Native>() + native.len + others.into_iter().flatten().map(|n| code(n)).sum::<usize>()
        }
        let words: usize = self.all_words().filter_map(|w| w.code.borrow().code.as_ref().map(|n| code(n))).sum();
        self.native.borrow().as_ref().map_or(0, |n| code(n))
            + words
            + self.feedback_table_bytes()
            + [&self.callees, &self.plain].iter().filter_map(|c| c.get()).map(|c| size_of_val(&**c)).sum::<usize>()
    }

    /// The JIT state of a prototype of `words` code words.
    pub(super) fn new(words: usize) -> ProtoJit {
        ProtoJit {
            words: words as u32,
            ..ProtoJit::default()
        }
    }

    /// Recording a sample is the only operation that needs the table.
    #[inline(always)]
    fn feedback_cell(&self, last: usize) -> Option<&Cell<Sample>> {
        self.fb.get_or_init(|| vec![Cell::new(0); self.words as usize].into()).get(last)
    }

    /// Record that the fast way of the instruction whose last word is at `last` declined.
    #[inline]
    pub(super) fn note_slow(&self, last: usize) {
        let table = self.declined.get_or_init(|| vec![Cell::new(0); self.words as usize].into());
        if let Some(c) = table.get(last) {
            c.set(c.get().saturating_add(1));
        }
    }

    /// Record that the instruction whose last word is at `last` produced `v`.
    #[inline(always)]
    pub(super) fn note_kind<L: Lang>(&self, last: usize, v: &L::Value) {
        if let Some(c) = self.feedback_cell(last) {
            profile::note_kind::<L>(c, v);
        }
    }

    /// Record the container of the element access whose last word is at `last`.
    #[inline(always)]
    pub(super) fn note_elem(&self, last: usize, class: ElemClass) {
        if let Some(c) = self.feedback_cell(last) {
            profile::note_elem(c, class);
        }
    }

    /// Record that the element store whose last word is at `last` adds an element.
    #[inline(always)]
    pub(super) fn note_grown(&self, last: usize) {
        if let Some(c) = self.feedback_cell(last).filter(|c| c.get() & FB_ELEM_VIEW == 0) {
            c.set(c.get() | FB_ELEM_GREW);
        }
    }

    /// Record that the key of the element access whose last word is at `last` is no number.
    #[inline(always)]
    pub(super) fn note_named(&self, last: usize) {
        if let Some(c) = self.feedback_cell(last) {
            profile::note_named(c);
        }
    }

    /// Record that the instruction ending at `last` compared `x` and `y` for equality.
    #[inline(always)]
    pub(super) fn note_compared<L: Lang>(&self, last: usize, x: &L::Value, y: &L::Value) {
        if let Some(c) = self.feedback_cell(last) {
            profile::note_compared::<L>(c, x, y);
        }
    }

    /// Record that the field read ending at `last` was one of `of`.
    #[inline(always)]
    pub(super) fn note_receiver<L: Lang>(&self, last: usize, lang: &L, of: &L::Value) {
        if let Some(c) = self.feedback_cell(last) {
            profile::note_receiver(c, lang, of);
        }
    }

    /// Record that the call instruction whose last word is at `last` entered `callee`.
    #[inline(always)]
    pub(super) fn note_callee<L: Lang>(&self, last: usize, callee: &Rc<super::Proto<L>>) {
        let key = callee_key(Rc::as_ptr(callee) as usize);
        if self.callees.get().and_then(|t| t.get(last)).is_some_and(|c| c.get() == key) {
            return;
        }
        self.note_callee_slow(last, key, Rc::downgrade(callee) as std::rc::Weak<dyn std::any::Any>);
    }

    #[cold]
    #[inline(never)]
    fn note_callee_slow(&self, last: usize, key: u32, weak: std::rc::Weak<dyn std::any::Any>) {
        let table = self.callees.get_or_init(|| vec![Cell::new(0); self.words as usize].into());
        let Some(c) = table.get(last) else { return };
        self.note_key(c, if c.get() == 0 { key } else { CALLEE_MANY });
        let mut keep = self.callee_keep.borrow_mut();
        let (mut count, mut known) = (0, false);
        for (_, of) in keep.iter().filter(|k| k.0 as usize == last) {
            count += 1;
            known |= std::ptr::addr_eq(of.as_ptr(), weak.as_ptr());
        }
        if !known && count <= MOST_CALLEES {
            keep.push((last as u32, weak));
            self.note();
        }
    }

    /// What the calls were seen to do changed.
    fn note(&self) {
        self.noted.set(self.noted.get().wrapping_add(1));
    }

    /// Have `site` of `callees` hold `key`.
    fn note_key(&self, site: &Cell<u32>, key: u32) {
        if site.replace(key) != key {
            self.note();
        }
    }

    /// The call instruction whose last word is at `last` called something that is no prototype's, too.
    fn note_other(&self, last: usize) {
        let mut keep = self.callee_keep.borrow_mut();
        if !keep.iter().any(|k| k.0 as usize == last && k.1.strong_count() == 0) {
            keep.push((last as u32, std::rc::Weak::<()>::new()));
            self.note();
        }
    }

    /// Record that the call instruction whose last word is at `last` called `f` with `args`, which
    /// is math function `call`.
    #[inline]
    pub(super) fn note_math<L: Lang>(&self, last: usize, call: &super::MathCall, f: &L::Value, args: &[L::Value]) {
        let at = if call.at == 0 { f } else { &args[call.at as usize - 1] };
        let word = callee_key(words_of(at).1 as usize);
        if self.callees.get().and_then(|t| t.get(last)).is_some_and(|c| c.get() == word) {
            return;
        }
        self.note_math_slow::<L>(last, call, f, at, word);
    }

    #[cold]
    #[inline(never)]
    fn note_math_slow<L: Lang>(&self, last: usize, call: &super::MathCall, f: &L::Value, at: &L::Value, word: u32) {
        let table = self.callees.get_or_init(|| vec![Cell::new(0); self.words as usize].into());
        let Some(c) = table.get(last) else { return };
        if c.get() != 0 {
            self.note_key(c, CALLEE_MANY);
            self.note_other(last);
            return;
        }
        self.note_key(c, word);
        self.math.borrow_mut().push(MathSite {
            last: last as u32,
            call: *call,
            words: [words_of(f), words_of(at)],
            pin: caches::pin::<L>(vec![f.clone(), at.clone()]),
        });
    }

    /// Whether [`ProtoJit::note_use`] of the native `f` would find nothing new.
    #[inline(always)]
    pub(super) fn use_known<L: Lang>(&self, last: usize, f: &L::Value) -> bool {
        let key = callee_key(words_of(f).1 as usize);
        self.callees.get().and_then(|t| t.get(last)).is_some_and(|c| [key, CALLEE_NATIVE, CALLEE_MANY].contains(&c.get()))
    }

    /// Whether the call whose last word is at `last` was seen to call the native `f`, of which nothing more is
    /// known. Another function can have come to be where it was, so what `f` is has to be looked at.
    #[inline(always)]
    pub(super) fn is_plain<L: Lang>(&self, last: usize, f: &L::Value) -> bool {
        self.is_plain_at(last, words_of(f).1 as usize)
    }

    /// [`ProtoJit::is_plain`] of the native at the address `f`.
    #[inline(always)]
    fn is_plain_at(&self, last: usize, f: usize) -> bool {
        self.plain.get().is_some_and(|t| t[last].get() == callee_key(f))
    }

    /// Record that the instruction whose last word is at `last` called the native `f`.
    #[inline]
    pub(super) fn note_use<L: Lang>(&self, last: usize, lang: &L, f: &L::Value, by: Option<&L::Value>) {
        if !self.use_known::<L>(last, f) {
            self.note_use_slow::<L>(last, lang, f, by);
        }
    }

    #[cold]
    #[inline(never)]
    fn note_use_slow<L: Lang>(&self, last: usize, lang: &L, f: &L::Value, by: Option<&L::Value>) {
        let table = self.callees.get_or_init(|| vec![Cell::new(0); self.words as usize].into());
        let Some(c) = table.get(last) else { return };
        let what = lang.each_call(f).map(NativeUse::Each).or_else(|| lang.word_call(f).map(NativeUse::Word));
        let what = what.or_else(|| lang.body_call(f).map(NativeUse::Body));
        let what = what.or_else(|| lang.raw_entry(f).map(NativeUse::Raw));
        if what.is_none() && by.is_none() {
            let plain = self.plain.get_or_init(|| vec![Cell::new(0); self.words as usize].into());
            if plain[last].get() == 0 {
                plain[last].set(callee_key(words_of(f).1 as usize));
            }
        }
        let Some(what) = what.filter(|_| c.get() == 0) else {
            self.note_key(c, if c.get() == 0 { CALLEE_NATIVE } else { CALLEE_MANY });
            self.note_other(last);
            return;
        };
        self.set_native::<L>(last, c, what, f, by);
    }

    fn set_native<L: Lang>(&self, last: usize, site: &Cell<u32>, what: NativeUse, f: &L::Value, by: Option<&L::Value>) {
        let word = words_of(f);
        site.set(callee_key(word.1 as usize));
        let pin = caches::pin::<L>(by.into_iter().chain([f]).cloned().collect());
        self.natives.borrow_mut().push(NativeSite { last: last as u32, what, word, by: by.map(words_of), pin });
        self.note();
    }

    /// Record that `f` passed on the call of the instruction whose last word is at `last`, with `count`
    /// arguments.
    pub(super) fn note_passed<L: Lang>(&self, last: usize, call: super::PassedCall, (f, lang): (&L::Value, &L), count: usize) {
        let word = words_of(f);
        let mut all = self.passes.borrow_mut();
        match all.iter_mut().find(|p| p.last as usize == last) {
            Some(p) if p.word == word && p.count.is_none_or(|n| n == count) => return,
            Some(p) if p.word == word => p.count = None,
            Some(p) if p.call.is_none() => return,
            Some(p) if L::JIT_HELD.is_some() && p.call == Some(call) && call.how == super::PassedArgs::Held => {
                let alike = p.held.as_ref().is_some_and(|all| frozen::held_words(lang, call, f).is_some_and(|now| now.len() == all.len()));
                match alike {
                    true if p.several => return,
                    true => p.several = true,
                    false => p.call = None,
                }
            }
            Some(p) => p.call = None,
            None => all.push(PassSite { last: last as u32, call: Some(call), word, pin: caches::pin::<L>(vec![f.clone()]), count: Some(count), held: frozen::held_words(lang, call, f), several: false }),
        }
        self.note();
    }

    /// Record that `f` did the work of the native that the instruction whose last word is at `last`
    /// called, for a callback of `of`.
    pub(super) fn note_stand_in<L: Lang>(&self, last: usize, f: Option<&L::Value>, of: &Rc<super::Proto<L>>) {
        let mut all = self.stand_ins.borrow_mut();
        if let Some(s) = all.iter_mut().find(|s| s.last as usize == last) {
            if !std::ptr::addr_eq(s.of.as_ptr(), Rc::as_ptr(of)) && s.of.strong_count() != 0 {
                s.of = std::rc::Weak::<()>::new();
                self.note();
            }
            return;
        }
        if f.is_none() || matches!(self.native_at(last), Some(NativeSite { what: NativeUse::Each(_) | NativeUse::Body(_), .. })) {
            let of = Rc::downgrade(of) as std::rc::Weak<dyn std::any::Any>;
            all.push(StandIn { last: last as u32, function: f.map(|f| caches::pin::<L>(vec![f.clone()])), of });
            self.note();
        }
    }

    /// The functions that did the work of natives so far, by the last word of the call: each with what
    /// keeps it and the prototype of its callback.
    fn stand_ins<L: Lang>(&self) -> Vec<(u32, Option<Pin>, Rc<super::Proto<L>>)> {
        let one = |s: &StandIn| Some((s.last, s.function.clone(), s.of.upgrade()?.downcast::<super::Proto<L>>().ok()?));
        self.stand_ins.borrow().iter().filter(|s| s.function.is_none() || self.one_callee(s.last)).filter_map(one).collect()
    }

    /// Record that the math function `f` got something else than numbers at the instruction whose last
    /// word is at `last`: where it works on words too, it is called for that.
    #[cold]
    pub(super) fn note_no_math<L: Lang>(&self, last: usize, lang: &L, f: &L::Value) {
        let table = self.callees.get_or_init(|| vec![Cell::new(0); self.words as usize].into());
        let Some(c) = table.get(last).filter(|c| c.get() != CALLEE_MANY) else { return };
        if self.native_at(last).is_some() {
            return;
        }
        if let Some(word) = lang.word_call(f) {
            self.math.borrow_mut().retain(|m| m.last as usize != last);
            self.set_native::<L>(last, c, NativeUse::Word(word), f, None);
        }
    }

    /// Record that the instruction whose last word is at `last` took `n` elements.
    pub fn note_count(&self, last: usize, n: usize) {
        if let Some(cell) = self.feedback_cell(last) {
            profile::note_count(cell, n);
        }
    }

    /// Record what the extension instruction whose last word is at `last` made its object by: `by`,
    /// or nothing when an earlier object was by another function, `key` being its address. Whether it is
    /// the first.
    pub fn note_maker(&self, last: usize, key: usize, by: impl FnOnce() -> Option<Pin>) -> bool {
        let table = self.callees.get_or_init(|| vec![Cell::new(0); self.words as usize].into());
        let Some(c) = table.get(last) else { return false };
        let key = callee_key(key);
        if c.get() == key {
            return false;
        }
        let by = if c.get() == 0 { by() } else { None };
        let first = by.is_some();
        self.note_key(c, if first { key } else { CALLEE_MANY });
        self.makers.borrow_mut().extend(by.map(|by| (last as u32, by)));
        first
    }

    /// Record that the first maker of the instruction whose last word is at `last` is `f`
    /// ([`Lang::word_make`]).
    pub fn note_native_maker<L: Lang>(&self, last: usize, lang: &L, f: &L::Value) {
        let Some(make) = lang.word_make(f) else { return };
        let pin = caches::pin::<L>(vec![f.clone()]);
        self.natives.borrow_mut().push(NativeSite { last: last as u32, what: NativeUse::Word(make), word: words_of(f), by: None, pin });
        self.note();
    }

    /// The native that the first call of the instruction whose last word is at `last` ran.
    pub(super) fn native_at(&self, last: usize) -> Option<NativeSite> {
        self.natives.borrow().iter().find(|m| m.last as usize == last).cloned()
    }

    /// Whether every call so far of the instruction whose last word is at `last` had the same callee.
    fn one_callee(&self, last: u32) -> bool {
        self.callees.get().and_then(|t| t.get(last as usize)).is_some_and(|c| c.get() > CALLEE_MANY)
    }

    /// The call instructions, by their last word, that entered one prototype so far, and that.
    fn callees<L: Lang>(&self) -> Vec<(u32, Rc<super::Proto<L>>)> {
        let keep = self.callee_keep.borrow();
        let one = |(last, weak): &(u32, std::rc::Weak<dyn std::any::Any>)| {
            let q = weak.upgrade().filter(|_| self.one_callee(*last))?.downcast::<super::Proto<L>>().ok()?;
            Some((*last, q))
        };
        keep.iter().filter_map(one).collect()
    }

    /// The call instructions, by their last word, that entered a few prototypes so far and nothing else,
    /// and those.
    fn several<L: Lang>(&self) -> Vec<(u32, Vec<Rc<super::Proto<L>>>)> {
        let keep = self.callee_keep.borrow();
        let mut all: Vec<(u32, Vec<&std::rc::Weak<dyn std::any::Any>>)> = Vec::new();
        for (last, weak) in keep.iter().filter(|k| !self.one_callee(k.0)) {
            match all.iter_mut().find(|a| a.0 == *last) {
                Some(a) => a.1.push(weak),
                None => all.push((*last, vec![weak])),
            }
        }
        let native = |last: u32| self.natives.borrow().iter().any(|n| n.last == last) || self.math.borrow().iter().any(|m| m.last == last);
        let known = |(last, of): (u32, Vec<&std::rc::Weak<dyn std::any::Any>>)| {
            if of.len() > MOST_CALLEES || native(last) {
                return None;
            }
            let of = of.into_iter().map(|w| w.upgrade()?.downcast::<super::Proto<L>>().ok()).collect::<Option<Vec<_>>>()?;
            Some((last, of))
        };
        all.into_iter().filter_map(known).collect()
    }

    /// What the calls did so far.
    fn notes<L: Lang>(&self) -> frozen::Notes<L> {
        let known = |last: &u32| self.one_callee(*last);
        frozen::Notes {
            noted: self.noted.get(),
            natives: self.natives.borrow().iter().filter(|m| known(&m.last)).cloned().collect(),
            math: self.math.borrow().iter().filter(|m| known(&m.last)).cloned().collect(),
            passes: self.passes.borrow().clone(),
            only_natives: {
                let only = |c: &(usize, &Cell<u32>)| c.1.get() == CALLEE_NATIVE;
                self.callees.get().map_or_else(Vec::new, |t| t.iter().enumerate().filter(only).map(|c| c.0 as u32).collect())
            },
            makers: self.makers.borrow().iter().filter(|m| known(&m.0)).cloned().collect(),
            callees: self.callees().iter().map(|(last, q)| (*last, Rc::downgrade(q))).collect(),
            several: self.several().iter().map(|(last, of)| (*last, of.iter().map(Rc::downgrade).collect())).collect(),
            stand_ins: self.stand_ins().into_iter().map(|(last, f, of)| (last, f, Rc::downgrade(&of))).collect(),
        }
    }

    /// The counts of the feedback table and of how often fast ways declined, and where the first ones are.
    fn counts(&self) -> (Box<[Sample]>, *const Cell<Sample>, Box<[u8]>) {
        let of = self.fb.get();
        (
            of.map_or_else(Box::default, |t| t.iter().map(Cell::get).collect()),
            of.map_or(std::ptr::null(), |t| t.as_ptr()),
            self.declined.get().map_or_else(Box::default, |t| t.iter().map(Cell::get).collect()),
        )
    }

    /// Heap bytes used for branch counters and read kinds, excluding call targets.
    pub fn feedback_table_bytes(&self) -> usize {
        self.fb.get().map_or(0, |fb| size_of_val(&**fb))
    }

    /// Whether native code is installed.
    pub fn has_code(&self) -> bool {
        self.native.borrow().is_some()
    }

    /// Whether there is an OSR-only trace at this loop header.
    pub fn has_trace(&self, pc: usize) -> bool {
        self.native.borrow().as_ref().is_some_and(|n| n.trace && n.osr_entry(pc) != 0)
    }

    /// Compiles so far.
    pub fn compiles(&self) -> u32 {
        self.compiles.get()
    }
}

/// `LUMEN_VM_JIT_LOG`: the ordinary log, where code goes (`units` for that alone), or only
/// counts of exits and interpreter helpers by instruction (`exits`).
fn log_wanted() -> (bool, bool, bool) {
    static ON: OnceLock<(bool, bool, bool)> = OnceLock::new();
    *ON.get_or_init(|| match std::env::var_os("LUMEN_VM_JIT_LOG") {
        None => (false, false, false),
        Some(v) if v == "exits" => (false, false, true),
        Some(v) => (v != "units", true, false),
    })
}

fn log_enabled() -> bool {
    LOG_SINK.get().is_some() || log_wanted().0
}

static LOG_SINK: OnceLock<fn(&str)> = OnceLock::new();

/// Send the JIT's log (what `LUMEN_VM_JIT_LOG` prints to stderr) to `f` instead, and turn it on
/// (first call wins). For embedders without a process environment or stderr (wasm32).
pub fn set_log_sink(f: fn(&str)) {
    let _ = LOG_SINK.set(f);
}

/// Log `msg` when the log is on.
pub(super) fn log_with(msg: impl FnOnce() -> String) {
    if log_enabled() {
        log(format_args!("{}", msg()));
    }
}

fn log(msg: std::fmt::Arguments<'_>) {
    match LOG_SINK.get() {
        Some(f) => f(&format!("[vm-jit] {msg}")),
        None => eprintln!("[vm-jit] {msg}"),
    }
}

#[inline(always)]
pub(super) fn backend_available<L: Lang>() -> bool {
    if !L::JIT.is_some_and(|s| !L::HAS_INT || s.int_tag.is_some()) {
        return false;
    }
    native::has_backend()
}

#[inline(always)]
fn enabled<L: Lang>(lang: &L) -> bool {
    backend_available::<L>() && lang.jit_mode() != JitMode::Off
}

/// The frame entry counter of `p` fired (the frame is pushed, at pc 0): whether to run its
/// native code now, compiling it first when it is due.
#[cold]
#[inline(never)]
pub(super) fn on_entry<L: Lang>(lang: &mut L, th: &mut Thread<L>, p: &Proto<L>) -> bool {
    let st = p.tier.fstate.get();
    if st != FS_CODE {
        lang.hot_entry(p);
        if L::INLINE_CALLS && p.inlined.is_none() {
            // Every call looks again while its calls are counted.
            match inline_calls(lang, th, p) {
                Calls::Wait => {
                    p.tier.fstate.set(FS_PENDING);
                    return false;
                }
                Calls::Counted => p.tier.fstate.set(FS_COLD),
                Calls::Known => {}
            }
        }
    }
    let st = p.tier.fstate.get();
    if !enabled(lang) {
        return false;
    }
    match st {
        FS_DEAD => return false,
        FS_COMPILING | FS_CODE => {
            poll(p);
            return p.tier.fstate.get() == FS_CODE;
        }
        _ => {}
    }
    let mode = lang.jit_mode();
    let calls = p.tier.calls.get();
    // A direct call may already have requested the entry on words. Keep
    // interpreting until it arrives. Loop entries, explicit requests and
    // sites that cannot use that entry can still get ordinary code.
    if mode == JitMode::Background && st == FS_COLD && !p.native_requested() && p.jit.waiting_for_words() {
        install_finished();
        return false;
    }
    let hot = calls_enough(calls, p.code.len(), mode == JitMode::Background && native::worker::idle());
    let due = match mode {
        JitMode::Traces => calls >= METHOD_CALLS
            && (!p.tier.has_code.get() || p.inlined.is_some())
            && (th.frames.len() > 1 || p.code.len() > super::run::SHORT_ENTRY)
            && *p.jit.hot_method.get_or_init(|| method_candidate(p)),
        JitMode::LeafLoops => false,
        JitMode::Eager => true,
        _ => st == FS_PENDING || hot,
    };
    if due || p.native_requested() {
        compile(lang, th, p, None);
    }
    p.tier.fstate.get() == FS_CODE
}

/// What is known about the calls a prototype makes.
#[derive(PartialEq, Eq)]
enum Calls {
    /// They are being counted: it is too early to compile it.
    Wait,
    /// That ended now.
    Counted,
    Known,
}

/// The innermost frame entered the hot prototype `p`: later calls of its function run the version
/// with its warm callees in place, if there is one.
fn inline_calls<L: Lang>(lang: &mut L, th: &mut Thread<L>, p: &Proto<L>) -> Calls {
    let eager = lang.jit_mode() == JitMode::Eager || p.native_requested();
    if !eager && p.wait_for_calls() {
        return Calls::Wait;
    }
    let calls = if p.tried_inlining() || p.tier.fstate.get() != FS_PENDING { Calls::Known } else { Calls::Counted };
    let Some(f) = th.frames.last() else { return calls };
    // SAFETY: the closure lives while its frame does.
    let c = unsafe { &*f.closure };
    let Some(proto) = c.proto.better(lang) else { return calls };
    if log_enabled() && proto.tier.calls.get() == c.proto.tier.calls.get() {
        log(format_args!("{}: {} words with its callees in place, {} before", proto.label(), proto.code.len(), c.proto.code.len()));
    }
    let better = super::Closure::over(proto, c.upvals.clone());
    lang.set_better(&th.stack[f.func as usize].clone(), better);
    calls
}

/// A shorter spliced prototype runs in the interpreter for less than entering native code costs.
const SPLICED_WORDS: usize = 128;

/// Whether a spliced prototype compiles as a whole: its callees are part of it, so what is left
/// of its calls and helpers no longer outweighs the work between them. An exception handler's
/// code runs in the interpreter, so what it does is no obstacle.
fn spliced_candidate<L: Lang>(p: &Proto<L>) -> bool {
    if p.inlined.is_none() || p.vararg || p.bind {
        return false;
    }
    let mut seen = vec![false; p.code.len()];
    let mut work = vec![0];
    while let Some(pc) = work.pop() {
        if pc >= seen.len() || std::mem::replace(&mut seen[pc], true) {
            continue;
        }
        let i = insn_at(p, pc);
        if i.is_ext() && matches!(L::jit_ext(&i), ExtJit::Deopt) {
            return false;
        }
        work.extend(analyze::flow(p, pc, &i).0);
    }
    true
}

// Crossing a module boundary on every call is more expensive than entering
// once for many loop iterations. Require several independent call-counter
// periods. Long, computation-heavy methods can repay compilation earlier
// than the generic per-word call threshold would allow.
const METHOD_CALLS: u32 = 4_096;

/// Estimate useful inline work separately from expensive runtime crossings.
/// Cheap accessors stay interpreted. Loops use their own OSR policy, even
/// when their containing function is called frequently.
fn method_candidate<L: Lang>(p: &Proto<L>) -> bool {
    if log_enabled() {
        let mut targets = Vec::new();
        // Diagnostic hints only. Track constants across argument setup,
        // never across an arbitrary operation that could replace the callee.
        let mut constants = [None::<usize>; 256];
        for (pc, i) in p.insns() {
            match i.op() {
                Some(Op::LoadK) => constants[i.a()] = Some(i.du()),
                Some(Op::LoadKX) => constants[i.a()] = Some(i.aux as usize),
                Some(Op::Move | Op::LoadInt) => constants[i.a()] = None,
                Some(Op::Call) => {
                    let name = match constants[i.a()].and_then(|k| p.consts.get(k)).map(L::callee) {
                        Some(super::Callee::Closure(c)) => c.proto.name.as_ref(),
                        Some(super::Callee::Native) => "<native>",
                        Some(super::Callee::Shell | super::Callee::Other) => "<unresolved>",
                        None => "<dynamic>",
                    };
                    targets.push(format!("{pc}={name}"));
                    constants.fill(None);
                }
                _ => constants.fill(None),
            }
        }
        log(format_args!("{}: {} words, predicted call targets [{}]", p.label(), p.code.len(), targets.join(", ")));
    }
    if p.inlined.is_some() {
        return p.code.len() >= SPLICED_WORDS && spliced_candidate(p);
    }
    if p.vararg || p.bind || p.code.len() > 512 {
        return false;
    }
    let mut work = 0;
    let mut helpers = 0;
    let mut memory = 0;
    let mut calls = 0;
    for (pc, i) in p.insns() {
        // Front ends can also encode a cycle with a conditional or long jump.
        if i.target(pc).is_some_and(|target| target <= pc) {
            return false;
        }
        match i.op() {
            Some(Op::Call) if i.b() != 0 && i.c() != 0 && L::jit_helper(Op::Call) => calls += 1,
            Some(op) if ArithOp::of(op).is_some() || CmpOp::of(op).is_some() || op == Op::Neg => work += 1,
            Some(Op::Nop | Op::Move | Op::LoadNil | Op::LoadBool | Op::LoadInt | Op::LoadK | Op::LoadKX
                | Op::GetUpval | Op::Running | Op::Not | Op::IsKind | Op::Jump | Op::JumpX | Op::JumpIf | Op::JumpIfNot | Op::JumpIfNil | Op::Return) => {}
            Some(_) => return false,
            None if L::jit_memory(&i).is_some() => memory += 1,
            None => match L::jit_ext(&i) {
                ExtJit::I32 { .. } | ExtJit::Int32 { .. } | ExtJit::Int64 { .. } | ExtJit::Int64K { .. }
                | ExtJit::Equal { .. } | ExtJit::ToNum { .. } => work += 1,
                ExtJit::Pass { .. } | ExtJit::Clear { .. } | ExtJit::Move { .. } => {}
                ExtJit::Leaf { .. } | ExtJit::State { .. } | ExtJit::LeafRead { .. } | ExtJit::Store { .. }
                | ExtJit::Own { .. } | ExtJit::Known { .. } => helpers += 1,
                ExtJit::Call { branch: None, .. } => helpers += 2,
                ExtJit::LeafBranch { .. } | ExtJit::Call { .. } | ExtJit::Deopt => return false,
            },
        }
    }
    // Entering an interpreted callee requires a nested dispatch loop. Only
    // expand the compilation budget when there is enough local computation
    // to pay for these transitions. Helper-heavy glue stays interpreted.
    let budget = if calls == 0 {
        if p.code.len() > 128 {
            return false;
        }
        5
    } else {
        16 + 3 * calls
    };
    // Even a leaf helper crosses the module boundary. A full runtime
    // helper also synchronizes the frame and is counted twice above.
    work + memory >= budget + 3 * helpers
}

/// A yield can park the frame without needing a callee frame. The leaf-loop policy
/// still excludes it, even when the coroutine can enter without a slab.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Leaf {
    Plain,
    Yielding,
    No,
}

/// The compiler emits the whole prototype, including code outside the hot
/// loop. Reject calls (including generic iterators), interpreter exits and
/// extensions that always need a VM helper. Inlined operations with a guarded
/// slow path are eligible. Use decoded instructions, not auxiliary words.
fn leaf<L: Lang>(p: &Proto<L>) -> Leaf {
    *p.jit.leaf.get_or_init(|| {
        let mut kind = Leaf::Plain;
        for (_, i) in p.insns() {
            if i.op() == Some(Op::Yield) {
                kind = Leaf::Yielding;
            } else if !leaf_op::<L>(&i) {
                return Leaf::No;
            }
        }
        kind
    })
}

fn leaf_op<L: Lang>(i: &Insn) -> bool {
    match i.op() {
        Some(op) => !op.has(flags::CALL)
            && !matches!(op, Op::Varargs | Op::Yield | Op::MoveFrom | Op::MoveTo | Op::Raise | Op::Lower),
        None => !matches!(L::jit_ext(i), ExtJit::Call { .. } | ExtJit::Deopt),
    }
}

/// Count a resume like a call. Give the pc to enter, leaving entry selection to
/// the same lookup that keeps the code alive across the call.
#[inline]
pub(super) fn on_resume<L: Lang>(lang: &mut L, th: &mut Thread<L>) -> Option<u32> {
    let f = *th.frames.last()?;
    let p = f.proto();
    if th.attention.get() != 0 || p.debug.trapped() || !p.tier.entry_due(|| super::run::eager(lang)) {
        return None;
    }
    let mode = lang.jit_mode();
    if !backend_available::<L>() || matches!(mode, JitMode::Off | JitMode::Traces | JitMode::LeafLoops) {
        return None;
    }
    if p.tier.fstate.get() != FS_CODE {
        prepare_resume(lang, th, p, f.pc as usize, mode);
    }
    (p.tier.fstate.get() == FS_CODE).then_some(f.pc)
}

#[inline(never)]
fn prepare_resume<L: Lang>(lang: &mut L, th: &mut Thread<L>, p: &Proto<L>, pc: usize, mode: JitMode) {
    match p.tier.fstate.get() {
        FS_DEAD | FS_CODE => {}
        FS_COMPILING => _ = poll(p),
        st => {
            if st == FS_PENDING || mode == JitMode::Eager || calls_enough(p.tier.calls.get(), p.code.len(), false) {
                compile(lang, th, p, Some(pc).filter(|&pc| pc != 0));
            }
        }
    }
}

/// A backedge counter of `p` fired with the frame at loop header `pc`: the native entry to take
/// there (0: keep interpreting), compiling first when due.
#[cold]
#[inline(never)]
pub(super) fn on_backedge<L: Lang>(lang: &mut L, th: &mut Thread<L>, p: &Proto<L>, pc: usize) -> u32 {
    install_finished();
    p.jit.place.set(pc as u32);
    if !p.tier.has_code.get() {
        lang.hot_backedge(p, pc);
        if L::INLINE_CALLS && p.inlined.is_none() && inline_calls(lang, th, p) == Calls::Wait {
            return 0;
        }
    }
    if !enabled(lang) {
        return 0;
    }
    match p.tier.fstate.get() {
        FS_DEAD => {
            p.tier.pass(pc, CLOSED_TURNS);
            return 0;
        }
        FS_COMPILING | FS_CODE => _ = poll(p),
        // A trace has loop code but leaves the function tier cold.
        FS_COLD if p.tier.has_code.get() && lang.jit_mode() == JitMode::Traces => {
            let entry = p.jit.native.borrow().as_ref().map_or(0, |n| n.osr_entry(pc));
            // An installed trace requests a lookup on *every* backedge. Only
            // promote another region on a normal hotness tick, and reserve
            // one compilation for guard widening or a whole-function upgrade.
            if entry != 0 || p.jit.compiles.get() + 1 >= MAX_COMPILES
                || !crate::exec::tier::TierCounters::tick_boundary(p.tier.ticks.get())
            {
                return entry;
            }
            compile(lang, th, p, Some(pc));
        }
        _ => compile(lang, th, p, Some(pc)),
    }
    let (entry, idle, inner) = match &*p.jit.native.borrow() {
        Some(n) => (n.osr_entry(pc), n.idle.contains(&(pc as u32)), n.inner.contains(&(pc as u32))),
        None => return 0,
    };
    if entry != 0 {
        return entry;
    }
    if !idle && !inner {
        p.tier.pass(pc, CLOSED_TURNS);
        return 0;
    }
    p.tier.pass(pc, COUNTED_TURNS);
    if idle {
        wake(lang, th, p, pc);
    } else {
        linger(lang, th, p, pc);
    }
    p.jit.native.borrow().as_ref().map_or(0, |n| n.osr_entry(pc))
}

/// The turns in a row that the interpreter makes of a loop that native code has no entry for before it
/// asks again ([`TierCounters::pass`](crate::exec::tier::TierCounters::pass)), and those of one that they
/// are counted for ([`wake`], [`linger`]).
const CLOSED_TURNS: u32 = 63;
const COUNTED_TURNS: u32 = 7;

/// How a run of native code ended.
pub(super) enum Outcome<V> {
    /// Continue interpreting the innermost frame at its pc (a callee native code called
    /// directly may be innermost now).
    Resume,
    /// Return `n` values from slot `src` out of the frame.
    Return(usize, usize),
    /// The frame returned in native code: its frame is popped and its caller's `count` values are
    /// at slot `func`.
    Returned(usize, usize),
    /// Throw at instruction `pc` of the innermost frame; `raised` unless it came out of a
    /// bytecode callee.
    Throw(V, usize, bool),
    /// A native called from native code yielded: suspend the thread with this value.
    Suspend(V),
}

/// Run the innermost frame's native code from entry `entry` (0: pc 0, `k`: the `k`-th loop
/// header, with the frame's pc saved there).
///
/// A return is always that of this frame. When a frame that it called returns to it here, as the code
/// that called the frame is left, the outcome is to resume this one.
#[inline]
pub(super) fn run<L: Lang>(lang: &mut L, th: &mut Thread<L>, entry: u32) -> Outcome<L::Value> {
    let depth = th.frames.len();
    run_at_depth(lang, th, depth, entry)
}

#[inline(never)]
fn run_at_depth<L: Lang>(lang: &mut L, th: &mut Thread<L>, depth: usize, mut entry: u32) -> Outcome<L::Value> {
    loop {
        let mut again = 0;
        let out = run_from(lang, th, entry, &mut again);
        if again != 0 {
            entry = again;
            continue;
        }
        return at_depth(lang, th, depth, out);
    }
}

#[inline]
fn at_depth<L: Lang>(lang: &mut L, th: &mut Thread<L>, depth: usize, out: Outcome<L::Value>) -> Outcome<L::Value> {
    match out {
        Outcome::Return(src, n) if th.frames.len() > depth => {
            // SAFETY: the frame that returns is innermost; its results are in the stack.
            unsafe { super::run::pop_return(lang, th, src, n) };
            Outcome::Resume
        }
        Outcome::Returned(..) if th.frames.len() >= depth => Outcome::Resume,
        // Made anew: a copy of `out` as a whole waits for the stores of its parts.
        Outcome::Return(src, n) => Outcome::Return(src, n),
        Outcome::Returned(func, count) => Outcome::Returned(func, count),
        out => out,
    }
}

/// Enter the current code behind a suspension. Keep neither code nor stack
/// addresses while parked: both can change between two turns.
#[inline]
pub(super) fn run_parked<L: Lang>(lang: &mut L, th: &mut Thread<L>, pc: u32) -> Option<Outcome<L::Value>> {
    if pc == 0 { return Some(run(lang, th, 0)); }
    let f = *th.frames.last()?;
    let p = f.proto();
    let native = p.jit.native.borrow().clone()?;
    let at = th.jit.resumed_at;
    let entry = if !native.trace && native.osr.get(at as usize) == Some(&pc) {
        at + 1
    } else {
        let entry = native.osr_entry(pc as usize);
        if entry == 0 { return None; }
        if native.trace || entry & QUICK_ENTRY != 0 { return Some(run(lang, th, entry)); }
        th.jit.resumed_at = entry - 1;
        entry
    };
    let depth = th.frames.len();
    let mut again = 0;
    let out = run_body(lang, th, f, native, entry, &mut again);
    if again == 0 { return Some(at_depth(lang, th, depth, out)); }
    Some(run_at_depth(lang, th, depth, again))
}

/// [`run`]; `again`: the entry to go on at, when the code left to poll.
fn run_from<L: Lang>(lang: &mut L, th: &mut Thread<L>, entry: u32, again: &mut u32) -> Outcome<L::Value> {
    // SAFETY: called with a frame on the stack.
    let f = unsafe { *th.frames.last().unwrap_unchecked() };
    let p: &Proto<L> = f.proto();
    if entry == 0 {
        let n = FINISHED.load(Ordering::Relaxed);
        if th.jit.looked.replace(n) != n {
            install_finished();
        }
    }
    let Some(mut native) = p.jit.native.borrow().clone() else {
        return Outcome::Resume;
    };
    // Trace indices select a payload. Each payload has exactly one local
    // entry, with its own register guards, exits and widening metadata.
    let entry = if native.trace {
        if entry == 0 {
            return Outcome::Resume;
        }
        for _ in 1..entry {
            let Some(next) = native.next_trace.get() else { return Outcome::Resume };
            native = next.clone();
        }
        1
    } else if entry & QUICK_ENTRY != 0 {
        let Some(quick) = native.quick.clone() else { return Outcome::Resume };
        native = quick;
        entry & !QUICK_ENTRY
    } else {
        if entry == 0 && native.start.is_some() {
            native = native.at_start().clone();
        }
        entry
    };
    run_body(lang, th, f, native, entry, again)
}

#[inline]
fn run_body<L: Lang>(
    lang: &mut L, th: &mut Thread<L>, f: super::thread::Frame<L>, native: Rc<Native>, entry: u32, again: &mut u32,
) -> Outcome<L::Value> {
    let depth = th.frames.len();
    let p = f.proto();
    if L::SAFEPOINTS && entry == 0 {
        // The code counts the call as well.
        th.poll_in += 1;
    }
    th.jit.arrive(th.nest);
    let ctx = Ctx {
        lang: lang as *mut L,
        th: th as *mut Thread<L>,
    };
    // A coroutine often never calls another function. Defer the first SLAB_FRAMES
    // allocation and skip the native call headroom computation even on a reused thread.
    let alone = th.yieldable && leaf(p) != Leaf::No;
    let last = if alone && th.jit.top.is_null() {
        th.jit.bind(ctx)
    } else {
        th.jit.enter(ctx, !alone && !(L::YIELD_ANYWHERE && th.yieldable))
    };
    let mut jf: Frame<L> = blank_frame::<L>();
    jf.interp = &mut th.jit.space.ctx;
    // SAFETY: the innermost frame selected this body and its guards.
    let (word, replaced) = caches::entered::<L, _>(th, || unsafe {
        let w = invoke::<L>(&mut jf, &native, entry);
        if L::JIT_TAIL_CALLS && exit_kind(w) == EXIT_RESUME {
            helpers::follow_tails::<L>(&mut jf, w)
        } else {
            (w, false)
        }
    });
    th.jit.left(last);
    if exit_kind(word) == EXIT_DONE {
        return Outcome::Returned(f.func as usize, f.want as usize);
    }
    th.jit.above = 0;
    if exit_kind(word) == EXIT_YIELD {
        th.jit.rebuilt = false;
        return park(th, exit_pc(word));
    }
    if exit_kind(word) == EXIT_RETURN && !replaced && th.frames.len() == depth && !th.jit.rebuilt && th.jit.exits.is_none() {
        return returned(th, exit_pc(word));
    }
    let own = (!replaced && th.frames.len() == depth).then_some((&native, entry));
    left(lang, th, &mut jf, word, (own, depth - 1), again)
}

/// The innermost frame is at its `Return` at `pc`.
#[inline]
fn returned<L: Lang>(th: &Thread<L>, pc: usize) -> Outcome<L::Value> {
    let f = th.frames.last().expect("the frame that returns");
    let w = f.proto().code[pc];
    let src = f.base as usize + a_of(w);
    let n = match b_of(w) {
        0 => th.top.saturating_sub(src),
        b => b - 1,
    };
    Outcome::Return(src, n)
}

#[inline]
fn park<L: Lang>(th: &mut Thread<L>, pc: usize) -> Outcome<L::Value> {
    let suspends = th.may_suspend() && !th.yield_pending();
    let f = th.frames.last_mut().expect("the frame that yields");
    f.pc = pc as u32 + u32::from(suspends);
    let w = f.proto().code[pc];
    if suspends { Outcome::Suspend(super::run::yielded(th, w)) } else { Outcome::Resume }
}

/// Native code left with `word`, `jf` its frame: what is learned of that, and how the innermost frame
/// goes on. A callee called directly from native code may be innermost, `own` is what the code was and
/// the entry it was entered at when it is not. The code was entered with `first` frames below its own.
/// `again`: the entry to go on at, when it left to poll.
pub(super) fn left<L: Lang>(
    lang: &mut L,
    th: &mut Thread<L>,
    jf: &mut Frame<L>,
    word: u64,
    (own, first): (Option<(&Rc<Native>, u32)>, usize),
    again: &mut u32,
) -> Outcome<L::Value> {
    let pc = exit_pc(word);
    let kind = exit_kind(word);
    // A rebuilt frame was counted at the instruction that left, which may be in an inlined callee.
    if let Some(counts) = &mut th.jit.exits {
        if !th.jit.rebuilt || kind != EXIT_RESUME {
            counts.left(th.frames.last().expect("native frame").proto(), pc, kind);
        }
    }
    if std::mem::take(&mut th.jit.rebuilt) && kind == EXIT_RESUME {
        th.frames.last_mut().expect("the frames made last").pc = pc as u32;
        if L::BRANCH_FEEDBACK {
            for f in th.frames.iter().skip(first) {
                f.proto().left_loops(f.pc as usize);
            }
        }
        return Outcome::Resume;
    }
    if kind == EXIT_YIELD {
        return park(th, pc);
    }
    if kind == EXIT_POLL {
        let f = th.frames.last_mut().expect("the frame that polls");
        f.pc = pc as u32;
        let p: *const Proto<L> = f.proto();
        if super::debug::wanted(lang, th) {
            return Outcome::Resume;
        }
        if let Err(e) = super::run::safepoint(lang, th, pc) {
            return Outcome::Throw(e, pc, true);
        }
        if th.yield_pending() {
            return Outcome::Resume;
        }
        // SAFETY: the frame, which the poll leaves as it is, holds its function.
        let p = unsafe { &*p };
        polled(lang, th, p, pc);
        *again = on_backedge(lang, th, p, pc);
        return Outcome::Resume;
    }
    if kind == EXIT_RESUME && th.yield_pending() {
        // A poll requested a scheduling turn. The innermost frame and
        // PC are valid, and no guard failed. Recording this as an OSR
        // miss can retire an otherwise healthy hot loop.
        th.frames.last_mut().expect("suspended native frame").pc = pc as u32;
        return Outcome::Resume;
    }
    if kind == EXIT_SUSPEND {
        return Outcome::Suspend(std::mem::take(&mut jf.exception));
    }
    // A callee called directly from native code that did not return is innermost now: it
    // exited and the interpreter continues it (its callers continue after it returns).
    // SAFETY: native code returns with at least its own frame on the stack.
    let inner = unsafe { *th.frames.last().unwrap_unchecked() };
    let ip: &Proto<L> = inner.proto();
    ip.jit.place.set(pc as u32);
    // A tail call can change both the compiled body and the entry
    // guards at the same depth (including an OSR exit to itself).
    let code = own.map_or_else(|| ip.jit.native.borrow().as_ref().map(|n| n.that_left(pc).clone()), |(native, _)| Some(native.clone()));
    match kind {
        EXIT_SKIP => {
            if ip.jit.pending.borrow().is_some() {
                poll(ip);
            }
            // SAFETY: as above.
            unsafe { th.frames.last_mut().unwrap_unchecked().pc = pc as u32 };
            if let Some(n) = &code {
                skip(lang, th, ip, n, pc);
            }
            Outcome::Resume
        }
        EXIT_RESUME => {
            // Code that is being replaced keeps running, and leaving, until its successor is in.
            if ip.jit.pending.borrow().is_some() {
                poll(ip);
            }
            // SAFETY: as above.
            unsafe { th.frames.last_mut().unwrap_unchecked().pc = pc as u32 };
            if L::BRANCH_FEEDBACK {
                ip.left_loops(pc);
            }
            if code.as_ref().is_some_and(|n| n.untaken.binary_search(&(pc as u32)).is_ok()) {
                take(lang, th, ip, pc);
                return Outcome::Resume;
            }
            if code.as_ref().is_some_and(|n| n.left.binary_search(&(pc as u32)).is_ok()) {
                return Outcome::Resume;
            }
            let at = code.as_ref().and_then(|n| {
                if n.guarded.binary_search(&(pc as u32)).is_ok() {
                    return Some((pc, pc));
                }
                let k = n.read_guards.partition_point(|&(e, ..)| (e as usize) < pc);
                n.read_guards.get(k).filter(|&&(e, ..)| e as usize == pc).map(|&(_, r, u)| (r as usize, u as usize))
            });
            // A typed read that saw a non-number also widens its reader, whose guards would fail next.
            if let Some((at, reader)) = at {
                if worn(ip, at) {
                    let base = inner.base as usize;
                    if log_enabled() {
                        let op = ip.insn(at).and_then(|i| i.op());
                        log(format_args!("{}: guard at pc {at} ({op:?}, read by pc {reader}) keeps failing", ip.label()));
                    }
                    if at == reader && left_ints(ip, th, base, at) {
                        // One recompile for all that were seen.
                        let guarded = |pc: u32| code.as_ref().is_some_and(|n| n.guarded.binary_search(&pc).is_ok());
                        let seen = ip.jit.deopts.borrow().iter().map(|&(pc, _)| pc)
                            .filter(|&pc| pc as usize != at && guarded(pc) && left_ints(ip, th, base, pc as usize)).collect::<Vec<_>>();
                        ip.jit.num_pcs.borrow_mut().extend(seen);
                        ip.jit.num_pcs.borrow_mut().push(at as u32);
                        recompile(lang, th, ip, "integer range");
                    } else if saw_ints(ip, th, base, at, reader) {
                        ip.jit.int_pcs.borrow_mut().extend(int_pcs_of(ip, at, reader));
                        recompile(lang, th, ip, "integer operands");
                    } else {
                        let mut widen = ip.jit.widen_pcs.borrow_mut();
                        widen.extend([at as u32, reader as u32]);
                        if let Some(n) = &code {
                            widen.extend(vector_readers(ip, th, inner.base as usize, &n.guarded));
                        }
                        drop(widen);
                        recompile(lang, th, ip, "deopts");
                    }
                }
            } else if let Some(n) = code.as_ref().filter(|n| n.fact_exits.binary_search(&(pc as u32)).is_ok()) {
                if worn(ip, pc) {
                    if log_enabled() {
                        log(format_args!("{}: the slow path before pc {pc} keeps surprising native code", ip.label()));
                    }
                    // One recompile for all that were seen.
                    let seen = ip.jit.deopts.borrow().iter().map(|&(at, _)| at).filter(|at| n.fact_exits.binary_search(at).is_ok()).collect::<Vec<_>>();
                    ip.jit.loose_pcs.borrow_mut().extend(seen);
                    recompile(lang, th, ip, "surprises");
                }
            } else if code.as_ref().is_some_and(|n| n.osr_covers(pc)) && !awaits_callee(lang, th, ip, inner.base as usize, pc) && worn(ip, pc) {
                if log_enabled() {
                    let op = ip.insn(pc).and_then(|i| i.op());
                    log(format_args!("{}: native code keeps leaving its loop at pc {pc} ({op:?})", ip.label()));
                }
                ip.jit.exit_pcs.borrow_mut().push(pc as u32);
                recompile(lang, th, ip, "exits in a loop");
            }
            Outcome::Resume
        }
        EXIT_RETURN => returned(th, pc),
        EXIT_THROW => {
            let e = std::mem::take(&mut jf.exception);
            // SAFETY: as above.
            unsafe { th.frames.last_mut().unwrap_unchecked().pc = pc as u32 };
            Outcome::Throw(e, pc, jf.tail.raised != 0)
        }
        _ => {
            debug_assert_eq!(kind, EXIT_ENTRY_FAIL);
            let e = own.map_or(0, |(_, entry)| entry as usize);
            if L::SAFEPOINTS && e == 0 {
                // It left before it counted the call.
                th.poll_in -= 1;
            }
            if let Some(n) = code {
                entry_failed::<L>(th, ip, &n, e, inner.base as usize);
            }
            Outcome::Resume
        }
    }
}

/// Whether a number guard at `at` (feeding arithmetic `reader`) failed on integers that integer
/// speculation would take, and has not tried that yet: the read's result or the arithmetic's
/// register operands are integers or numbers, at least one an integer.
/// Speculating arithmetic guards (among `guarded`) with an operand that holds an inline vector
/// ([`JitSpec::vector`]) now. Vectors flow through a loop's registers, so every such guard would
/// fail next; widening them together keeps the prototype from running out of recompiles one
/// guard at a time.
fn vector_readers<L: Lang>(p: &Proto<L>, th: &Thread<L>, base: usize, guarded: &[u32]) -> Vec<u32> {
    let Some(vs) = L::JIT.and_then(|s| s.vector) else { return Vec::new() };
    let is_vec = |r: usize| {
        th.stack.get(base + r).is_some_and(|v| {
            // SAFETY: values keep their tag byte at VALUE_TAG_OFFSET (the layout contract).
            unsafe { *(v as *const L::Value as *const u8).add(crate::value::VALUE_TAG_OFFSET) == vs.tag }
        })
    };
    guarded
        .iter()
        .copied()
        .filter(|&pc| {
            let Some(i) = p.insn(pc as usize) else { return false };
            let Some(op) = i.op() else { return false };
            if ArithOp::of(op).is_none() && op != Op::Neg {
                return false;
            }
            is_vec(i.b()) || (!analyze::is_k(op) && op != Op::Neg && is_vec(i.c()))
        })
        .collect()
}

/// The pcs that speculate on integers once the guard at `at` (feeding `reader`) saw them: both,
/// and every numeric `for` instruction of the same loop.
fn int_pcs_of<L: Lang>(p: &Proto<L>, at: usize, reader: usize) -> Vec<u32> {
    let mut v = vec![at as u32, reader as u32];
    let is_for = |i: &Insn| matches!(i.op(), Some(Op::ForNPrep | Op::ForNLoop));
    if let Some(i) = p.insn(reader).filter(is_for) {
        v.extend(p.insns().filter(|(_, j)| is_for(j) && j.a() == i.a()).map(|(pc, _)| pc as u32));
    }
    v
}

fn saw_ints<L: Lang>(p: &Proto<L>, th: &Thread<L>, base: usize, at: usize, reader: usize) -> bool {
    let Some(spec) = L::JIT else { return false };
    if !L::HAS_INT || spec.int_tag.is_none() || p.jit.int_pcs.borrow().contains(&(reader as u32)) {
        return false;
    }
    let Some(i) = p.insn(reader) else { return false };
    let reg = |r: usize| th.stack.get(base + r);
    if matches!(i.op(), Some(Op::ForNPrep | Op::ForNLoop)) {
        let int = |r: usize| reg(r).is_some_and(|v| L::int(v).is_some());
        return int(i.a()) && int(i.a() + 1);
    }
    let Some(op) = i.op().map(Op::untyped).filter(|&op| spec.int_op(op)) else { return false };
    let mut regs = vec![i.b()];
    if !analyze::is_k(op) {
        regs.push(i.c());
    }
    if at != reader {
        if let Some(r) = p.insn(at) {
            regs.push(r.a());
        }
    }
    let mut any = false;
    for r in regs {
        match reg(r) {
            Some(v) if L::int(v).is_some() => any = true,
            Some(v) if L::num(v).is_some() => {}
            // Not read yet (the typed read's reader): its other operand decides.
            Some(v) if at != reader && L::is_nil(v) => {}
            _ => return false,
        }
    }
    any
}

/// Whether the guard of arithmetic `at` failed on integers kept as such ([`JitSpec::num_ints`])
/// whose result is not one: its operands are numbers, and it has not computed in numbers yet.
fn left_ints<L: Lang>(p: &Proto<L>, th: &Thread<L>, base: usize, at: usize) -> bool {
    if !L::JIT.is_some_and(|s| s.num_ints) || p.jit.num_pcs.borrow().contains(&(at as u32)) {
        return false;
    }
    let Some(i) = p.insn(at) else { return false };
    let Some(op) = i.op() else { return false };
    if !matches!(op, Op::Add | Op::Sub | Op::Mul | Op::AddK | Op::SubK | Op::MulK | Op::ModK | Op::Neg) {
        return false;
    }
    let num = |r: usize| th.stack.get(base + r).is_some_and(|v| L::num(v).is_some());
    num(i.b()) && (op == Op::Neg || analyze::is_k(op) || num(i.c()))
}

/// An entry guard failed: widen the registers whose values did not match, and recompile once
/// it keeps happening.
#[cold]
fn entry_failed<L: Lang>(th: &Thread<L>, p: &Proto<L>, native: &Native, entry: usize, base: usize) {
    if !native.valid_for(p) {
        // No guess of the code was wrong.
        p.jit.compiles.set(p.jit.compiles.get().saturating_sub(1));
        retire(p, "what it took for given changed");
        return;
    }
    let spec = L::JIT.expect("jit spec");
    let widened = if entry == 0 { &p.jit.widen_params } else { &p.jit.widen_regs };
    let mut wide = widened.get();
    let mut nums = p.jit.num_regs.get();
    let list = native.entries.get(entry).map_or(&[][..], |v| &v[..]);
    let mut any = false;
    for &(r, kind) in list {
        let v = &th.stack[base + r as usize];
        if !analyze::holds::<L>(&spec, v, kind) {
            if log_enabled() {
                log(format_args!("{}: entry {entry}: R{r} is not {kind:?}", p.label()));
            }
            // A number that is no integer stays unboxed, as a number.
            let set = if kind == analyze::Kind::Int && spec.num_ints && L::num(v).is_some() { &mut nums } else { &mut wide };
            set[r as usize / 64] |= 1 << (r % 64);
            any = true;
        }
    }
    if !any {
        let mut holes = p.jit.hole_regs.get();
        for (r, deny) in analyze::checked_regs(p) {
            if th.stack.get(base + r as usize).is_some_and(|v| analyze::denied::<L>(v, deny)) {
                holes[r as usize / 64] |= 1 << (r % 64);
                any = true;
            }
        }
        p.jit.hole_regs.set(holes);
    }
    if !any {
        // An integer outside the bounds its guard checks.
        for &(r, kind) in list {
            if kind == analyze::Kind::Int {
                nums[r as usize / 64] |= 1 << (r % 64);
            }
        }
    }
    widened.set(wide);
    p.jit.num_regs.set(nums);
    let n = p.jit.entry_fails.get() + 1;
    p.jit.entry_fails.set(n);
    let last = p.jit.compiles.get() >= MAX_COMPILES;
    let most = if last { MAX_ENTRY_FAILS << (1 + p.jit.widened.get().min(8)) } else { MAX_ENTRY_FAILS };
    if n >= most && (!last || wider(p)) {
        retire(p, "entry guards");
    }
}

/// Whether the native code of `p`, which left at `pc` for a wrong guess again, is to be compiled
/// without it. The first guesses are when they failed often; after [`MAX_COMPILES`] of them, code
/// that is right and leaves now and then still beats none, and the next compile has to be worth it.
fn worn<L: Lang>(p: &Proto<L>, pc: usize) -> bool {
    let often = note_deopt(&mut p.jit.deopts.borrow_mut(), pc);
    if p.jit.compiles.get() < MAX_COMPILES {
        return often;
    }
    lose(p, leaving(p), p.jit.widened.get()) && wider(p)
}

/// Whether native code of `p` left at `pc` to call a function that has no native code yet, and will
/// have: on a thread that may yield, native code only calls other native code. That is no wrong guess.
/// The callee compiles as soon as enough of what it does was seen, as its calls cost its caller too.
fn awaits_callee<L: Lang>(lang: &L, th: &Thread<L>, p: &Proto<L>, base: usize, pc: usize) -> bool {
    if !matches!(lang.jit_mode(), JitMode::On | JitMode::Background) {
        return false;
    }
    let Some(i) = p.insn(pc).filter(|i| i.op() == Some(Op::Call)) else { return false };
    let Some(super::Callee::Closure(c)) = th.stack.get(base + i.a()).map(L::callee) else { return false };
    let q: &Proto<L> = &c.proto;
    if q.debug.locked() || q.jit.compiles.get() >= MAX_COMPILES || q.jit.starved.get().is_starved() {
        return false;
    }
    let tier = &q.tier;
    if tier.fstate.get() == FS_COLD && tier.calls.get() >= FN_CALLS {
        tier.fstate.set(FS_PENDING);
    }
    matches!(tier.fstate.get(), FS_COLD | FS_PENDING | FS_COMPILING)
}

/// Drop `p`'s native code (running activations keep their `Rc`) and let the tier state decide
/// whether it compiles again.
fn retire<L: Lang>(p: &Proto<L>, why: &str) {
    if log_enabled() {
        log(format_args!("retire {} ({why})", p.label()));
    }
    p.jit.dentry.set(0);
    if let Some(old) = p.jit.native.replace(None) {
        caches::retire(old);
    }
    retire_words(p, None);
    (0..p.jit.listed.get().map_or(0, |all| all.len())).for_each(|n| retire_words(p, Some(n as u8)));
    p.jit.entry_fails.set(0);
    p.jit.deopts.borrow_mut().clear();
    p.tier.has_code.set(false);
    p.tier.retired(p.jit.compiles.get(), false);
}

/// Native code of `p` keeps leaving where its compile guessed wrong: compile again with what was
/// learned. Its exits are correct, only slower, so a compile in the background leaves it running
/// until the new code is installed rather than interpreting the function meanwhile.
fn recompile<L: Lang>(lang: &mut L, th: &mut Thread<L>, p: &Proto<L>, why: &str) {
    recompile_at(lang, th, p, why, None);
}

/// [`recompile`] for code that would only be faster: what runs stays until the best code is there.
fn improve<L: Lang>(lang: &mut L, th: &mut Thread<L>, p: &Proto<L>, why: &str) {
    p.jit.patient.set(true);
    recompile_at(lang, th, p, why, None);
    p.jit.patient.set(false);
}

/// [`recompile`] at the backedge to `header`.
fn recompile_at<L: Lang>(lang: &mut L, th: &mut Thread<L>, p: &Proto<L>, why: &str, header: Option<usize>) {
    if !give_up(p) {
        return;
    }
    learn(p);
    let background = lang.jit_mode() == JitMode::Background && native::worker::available();
    if !background || p.tier.fstate.get() != FS_CODE || p.jit.compiles.get() >= MAX_COMPILES || p.native_requested() {
        retire(p, why);
        return;
    }
    // A quick body without saved IR will build again at its own warm
    // poll. Fold feedback from its first refunded attempt into that build
    // while calls move to the entry on words. Never put off an actual loop
    // request, a stale entry or the warm poll itself.
    let j = &p.jit;
    if header.is_none() && !j.patient.get() && j.compiles.get() == 0
        && j.covered_by_words(p.tier.calls.get().saturating_add(p.tier.ticks.get()), p.code.len())
        && j.native.borrow().as_ref().is_some_and(|n| !n.onward && n.misses.rebuild.get() && n.valid_for(p))
    {
        // Keep the charge for the running body. The warm poll refunds it.
        j.compiles.set(1);
        j.lost.set(0);
        return;
    }
    if log_enabled() {
        log(format_args!("recompile {} ({why})", p.label()));
    }
    p.jit.entry_fails.set(0);
    p.jit.deopts.borrow_mut().clear();
    p.jit.lost.set(0);
    compile(lang, th, p, header);
    if p.jit.native.borrow().is_some() {
        p.tier.fstate.set(FS_CODE);
    }
}

/// The compile in flight for `p` is of no use, as the code that runs guessed wrong: whether
/// another one can be asked for.
fn give_up<L: Lang>(p: &Proto<L>) -> bool {
    let j = &p.jit;
    match &*j.pending.borrow() {
        None => return true,
        Some(q) if !q.in_flight() => {}
        Some(q) if q.rest.is_none() || q.quick || j.given_up.get() >= GIVEN_UP_MAX => return false,
        Some(_) => {}
    }
    if j.pending.replace(None).is_some_and(|q| !q.in_flight()) {
        return true;
    }
    j.given_up.set(j.given_up.get() + 1);
    j.compiles.set(j.compiles.get().saturating_sub(1));
    true
}

/// Compiles for the sake of guards that failed, which do not count as those of wrong guesses.
/// The last one has code of its own for where the guards fail.
const LEFT_OUT_MAX: u32 = 10;

/// Whether `p` can be compiled for the sake of what its running code met, which then does not
/// count as a wrong guess.
fn once_more<L: Lang>(p: &Proto<L>) -> bool {
    if p.jit.left_out.get() >= LEFT_OUT_MAX || !give_up(p) {
        return false;
    }
    p.jit.left_out.set(p.jit.left_out.get() + 1);
    p.jit.compiles.set(p.jit.compiles.get().saturating_sub(1));
    true
}

/// [`once_more`] for code that is right, and slower than it could be: any number of times, as each
/// takes twice the loss of the last one.
fn wider<L: Lang>(p: &Proto<L>) -> bool {
    if !give_up(p) {
        return false;
    }
    p.jit.widened.set(p.jit.widened.get() + 1);
    p.jit.compiles.set(p.jit.compiles.get().saturating_sub(1));
    true
}

/// The guards of the instructions `pcs` of `p`, whose native code runs, fail much of the time:
/// compile it again with them recorded.
fn leave_out<L: Lang>(lang: &mut L, th: &mut Thread<L>, p: &Proto<L>, misses: &translate::Misses) {
    let words = p.code.len();
    let as_good = if unsteady(p, None) { Some("a steady value changed") } else { misses.new_ways(words).then_some("a way never taken before") };
    if let Some(why) = as_good {
        // The instructions are as good as they were.
        if give_up(p) {
            misses.learn(words, true, false);
            p.jit.compiles.set(p.jit.compiles.get().saturating_sub(1));
            recompile(lang, th, p, why);
        }
        return;
    }
    if !once_more(p) {
        return;
    }
    let failing = misses.learn(words, true, true);
    log_with(|| format!("{}: guards of {failing} keep failing", p.label()));
    recompile(lang, th, p, "failing guards");
}

/// The code of `p` that runs is about to be replaced: what it met so far counts for the next one,
/// whatever that is compiled for.
fn learn<L: Lang>(p: &Proto<L>) {
    p.jit.slow_pcs.borrow_mut().append(&mut p.jit.skips.borrow_mut());
    if let Some(n) = &*p.jit.native.borrow() {
        for n in [Some(n), n.start.as_ref()].into_iter().flatten() {
            n.misses.learn(p.code.len(), false, true);
        }
    }
}

/// Whether something the native code of `p`, or that of it `on_words`, took a value from has changed since.
fn unsteady<L: Lang>(p: &Proto<L>, on_words: Option<PerCount>) -> bool {
    let changed = |n: &Rc<Native>| !n.is_steady();
    match on_words {
        Some(given) => p.jit.words_code(given).borrow().code.as_ref().is_some_and(changed),
        None => p.jit.native.borrow().as_ref().is_some_and(changed),
    }
}

/// What it takes to compile a function again, in nanoseconds of the thread that runs it per code
/// word.
const AGAIN_WORD: u64 = 1500;

/// The code of `p` that runs lost `ns` nanoseconds by something it was not compiled for: whether such
/// losses add up to what it takes to compile `p` again. One counts for less each time that was done
/// for the same reason, `times` so far, and did not help.
fn lose<L: Lang>(p: &Proto<L>, ns: u64, times: u32) -> bool {
    let lost = p.jit.lost.get() + (ns >> times.min(8));
    p.jit.lost.set(lost);
    lost >= p.code.len() as u64 * AGAIN_WORD
}

/// What it takes to leave the native code of `p`, run what is left of an iteration in the interpreter
/// and enter it again, in nanoseconds.
fn leaving<L: Lang>(p: &Proto<L>) -> u64 {
    1000 + 10 * p.code.len() as u64
}

/// The code `n` of `p` left the slow path of the instruction at `pc` to the interpreter: when that
/// costs too much, compile it again with all such paths in it that were needed, and the next time
/// with all there are.
fn skip<L: Lang>(lang: &mut L, th: &mut Thread<L>, p: &Proto<L>, n: &Native, pc: usize) {
    if n.skips_told.get() {
        return;
    }
    if !p.jit.skips.borrow().contains(&(pc as u32)) {
        p.jit.skips.borrow_mut().push(pc as u32);
    }
    if !lose(p, leaving(p), p.jit.skipped.get()) || !once_more(p) {
        return;
    }
    n.skips_told.set(true);
    p.jit.skipped.set(p.jit.skipped.get() + 1);
    if log_enabled() {
        let ops = p.jit.skips.borrow().iter().map(|&pc| (pc, p.insn(pc as usize).and_then(|i| i.op()))).collect::<Vec<_>>();
        log(format_args!("{}: slow paths of {ops:?} keep running", p.label()));
    }
    recompile(lang, th, p, "slow paths");
}

/// Times the fast way of an instruction declines, beyond those it takes to fill a cache.
const OFTEN_SLOW: u8 = 16;

/// Compiles for the sake of [`ProtoJit::taken_pcs`], which do not count as those of wrong guesses.
/// The last one leaves out nothing.
const TAKEN_MAX: u32 = 8;

/// The native code of `p` left at `pc` for a way that was never taken before it was compiled.
fn take<L: Lang>(lang: &mut L, th: &mut Thread<L>, p: &Proto<L>, pc: usize) {
    let mut taken = p.jit.taken_pcs.borrow_mut();
    let k = taken.iter().position(|t| t.0 as usize == pc).unwrap_or(taken.len());
    if k == taken.len() {
        taken.push((pc as u32, 0));
    }
    taken[k].1 += 1;
    drop(taken);
    // Code for the rest of what seemed to be the only call leaves at its start.
    let called = pc == 0;
    // The compile in flight may have the way.
    let has = |r: &translate::Rest| r.untaken.binary_search(&(pc as u32)).is_err();
    if p.jit.pending.borrow().as_ref().is_some_and(|q| q.in_flight() && q.rest.as_ref().is_none_or(has)) {
        return;
    }
    if (called || lose(p, leaving(p), 0)) && give_up(p) {
        p.jit.called.set(p.jit.called.get() || called);
        p.jit.took.set(p.jit.took.get() + u32::from(!called));
        p.jit.compiles.set(p.jit.compiles.get().saturating_sub(1));
        recompile(lang, th, p, "a way never taken before");
    }
}

/// The first call of a function that still goes on so long after the first compile gets code just for
/// what is left of it. Others are likely to come again before they are worth that.
const LONG_CALL: Duration = Duration::from_millis(5);

/// Compiles for the sake of [`Native::idle`], which do not count as those of wrong guesses. The
/// last one has entries for all loops.
const WOKEN_MAX: u32 = 8;
/// The turns of such loops that are worth one.
const WAKING_TURNS: u32 = 2 * LOOP_HEAT;

/// The interpreter turned a loop of `p` that its native code has no entry for as it never ran.
fn wake<L: Lang>(lang: &mut L, th: &mut Thread<L>, p: &Proto<L>, header: usize) {
    let turns = p.jit.idle_turns.get() + 1 + COUNTED_TURNS;
    p.jit.idle_turns.set(turns);
    if turns < WAKING_TURNS {
        return;
    }
    p.jit.idle_turns.set(0);
    // The compile in flight may have the loop.
    let has = |r: &translate::Rest| !r.idle.contains(&(header as u32));
    let comes = p.jit.pending.borrow().as_ref().is_some_and(|q| q.in_flight() && q.rest.as_ref().is_none_or(has));
    if !comes && give_up(p) {
        p.jit.woken.set(p.jit.woken.get() + 1);
        p.jit.compiles.set(p.jit.compiles.get().saturating_sub(1));
        recompile_at(lang, th, p, "a loop that had not run", Some(header));
    }
}

/// The most loops of a function that get entries by [`linger`]; the last compile has them for all.
const INNER_MAX: usize = 4;
/// So many turns of such loops, one after the other in less than so much time each, are worth a
/// compile.
const LINGER_TURNS: u32 = 4096;
const LINGER_TURN: Duration = Duration::from_micros(5);

/// The interpreter turned a loop of `p` that native code only enters by way of the loop around it.
fn linger<L: Lang>(lang: &mut L, th: &mut Thread<L>, p: &Proto<L>, header: usize) {
    if waits(p) {
        // What comes may stay in native code.
        p.jit.inner_turns.set((0, None));
        return;
    }
    let (turns, since) = p.jit.inner_turns.get();
    if turns < LINGER_TURNS {
        p.jit.inner_turns.set((turns + 1 + COUNTED_TURNS, since.or_else(|| Some(Instant::now()))));
        return;
    }
    p.jit.inner_turns.set((0, None));
    if since.is_none_or(|t| t.elapsed() <= LINGER_TURN * LINGER_TURNS) {
        stay(lang, th, p, header);
    }
}

/// `p` stays long in its loop at `header`, which optimized code only enters by way of the loop around
/// it: compile it with that entry.
fn stay<L: Lang>(lang: &mut L, th: &mut Thread<L>, p: &Proto<L>, header: usize) {
    if waits(p) || p.jit.inner_pcs.borrow().contains(&(header as u32)) {
        return;
    }
    p.jit.inner_pcs.borrow_mut().push(header as u32);
    p.jit.compiles.set(p.jit.compiles.get().saturating_sub(1));
    recompile_at(lang, th, p, "a loop inside of another", Some(header));
}

/// Whether the compile asked for last is done, its code installed.
fn settled<L: Lang>(p: &Proto<L>) -> bool {
    poll(p);
    !waits(p)
}

/// What a call that the runtime makes costs more than one that native code makes, and each turn of a loop over
/// a callback in it, in nanoseconds.
const SLOW_CALL: u64 = 60;
const SLOW_TURN: u64 = 40;

/// The code of the innermost function, that which is entered `on_words` if it is, had the runtime make a call though
/// more is known of the calls there than when it was compiled: have it compiled again when that adds up.
fn slow_call<L: Lang>(lang: &mut L, th: &mut Thread<L>, on_words: Option<PerCount>) {
    let own = th.frames.last().expect("the frame that called");
    // SAFETY: the frame keeps it.
    let p: &Proto<L> = unsafe { &*std::ptr::from_ref(own.proto()) };
    let func = own.func as usize;
    let lost = SLOW_CALL + u64::from(th.jit.turns.get()) * SLOW_TURN;
    if !lose(p, lost, p.jit.widened.get()) {
        return;
    }
    let Some(given) = on_words else {
        if settled(p) && wider(p) {
            improve(lang, th, p, "more is known of its calls");
        }
        return;
    };
    let ready = {
        let w = p.jit.words_code(given).borrow();
        w.code.is_some() && w.pending.is_none() && w.compiles + 1 < WORDS_MAX
    };
    let func = th.stack[func].clone();
    if let (true, super::Callee::Closure(c)) = (ready, L::callee(&func)) {
        if log_enabled() {
            log(format_args!("{} on words: more is known of its calls", p.label()));
        }
        p.jit.widened.set(p.jit.widened.get() + 1);
        p.jit.lost.set(0);
        send_words(lang, c, &func, given);
    }
}

/// Whether a compile of `p` is in flight.
fn waits<L: Lang>(p: &Proto<L>) -> bool {
    p.jit.pending.borrow().as_ref().is_some_and(Pending::in_flight)
}

/// Discard native entries and in-flight work before the debugging
/// layer redirects calls to an instrumented version of this function.
pub(super) fn retire_for_debugger<L: Lang>(p: &Proto<L>) {
    // retire() also invalidates the generation captured by pending work.
    retire(p, "debugger");
    p.jit.pending.replace(None);
}

/// Long loops must run often enough to justify their code size. Moving
/// compilation off the interpreter thread reduces that wait.
const LARGE_WORDS: usize = 256;
const LARGE_HEAT: usize = if cfg!(target_family = "wasm") { 16 } else { 8 };
const LARGE_HEAT_THERE: usize = 2;

/// A call or loop exit from code on words can run a short stretch in the
/// interpreter. Count that work before compiling another body for stack
/// entry. Cap the wait so a long loop in a large function can still enter
/// native code without waiting for the whole call to finish.
const STACK_HEAT: usize = 32;
const STACK_WAIT: usize = 1 << 15;

fn first_stack_heat(words: usize, background: bool, in_loop: bool) -> usize {
    let extra = words.saturating_sub(LARGE_WORDS);
    if !background {
        return if in_loop { extra.saturating_mul(LARGE_HEAT) } else { 0 };
    }
    // A native caller may soon ask for a packed entry. Avoid generating
    // both bodies immediately. Backedges need a shorter grace period:
    // a single long-running call cannot switch to a new call entry.
    let wait = words.saturating_mul(LARGE_HEAT);
    if in_loop {
        wait.min(FIRST_LOOP_HEAT as usize).max(extra.saturating_mul(LARGE_HEAT_THERE))
    } else {
        wait.min(STACK_WAIT)
    }
}

#[test]
fn first_stack_budget_tracks_body_size_and_bounds_the_background_wait() {
    assert_eq!(first_stack_heat(15, true, false), 15 * LARGE_HEAT);
    assert_eq!(first_stack_heat(15, true, true), 15 * LARGE_HEAT);
    assert_eq!(first_stack_heat(usize::MAX, true, false), STACK_WAIT);
    assert_eq!(first_stack_heat(FIRST_LOOP_HEAT as usize / LARGE_HEAT + 1, true, true), FIRST_LOOP_HEAT as usize);
    assert_eq!(first_stack_heat(usize::MAX, true, true), usize::MAX);
    assert_eq!(first_stack_heat(LARGE_WORDS + 2, false, false), 0);
    assert_eq!(first_stack_heat(LARGE_WORDS, false, true), 0);
    assert_eq!(first_stack_heat(LARGE_WORDS + 2, false, true), 2 * LARGE_HEAT);
}

impl ProtoJit {
    fn defer_stack_entry(&self, now: u32, words: usize) -> bool {
        // Feedback-driven retries refund the attempt before asking for a
        // replacement. A zero count alone does not mean this is a first entry.
        self.since.get().is_none() && self.compiles.get() == 0 && self.covered_by_words(now, words)
    }

    // A loop may still be running in the interpreter after its first stack
    // body retired. Give a live packed entry the rest of the same heat
    // window before building yet another stack body. Refunded guard retries
    // and ordinary calls must still be able to request their replacements.
    fn defer_loop_rebuild(&self, now: u32, words: usize) -> bool {
        self.compiles.get() != 0 && self.on_words.entry.get() != 0 && self.covered_by_words(now, words)
    }

    fn covered_by_words(&self, now: u32, words: usize) -> bool {
        (now as usize) < words.saturating_mul(STACK_HEAT).min(STACK_WAIT)
            && (self.on_words.entry.get() != 0 || self.waiting_for_words())
    }
}

/// Translate `p` and compile it (here, or on the background thread). `header`: the loop header
/// whose backedge asked (its live registers' current values pick their kinds).
fn compile<L: Lang>(lang: &mut L, th: &mut Thread<L>, p: &Proto<L>, header: Option<usize>) {
    // SAFETY: called with `p`'s frame innermost.
    let f = unsafe { *th.frames.last().unwrap_unchecked() };
    // SAFETY: the frame keeps its closure.
    let closure = unsafe { &*f.closure };
    let keep = Some(&closure.proto).filter(|q| std::ptr::eq(&***q, p)).cloned();
    compile_from(lang, p, keep, &th.stack[f.base as usize..f.extent as usize], header, &th.stack[f.func as usize]);
}

thread_local! {
    /// When the [`Pause`] after the last compile ends.
    static PAUSED_UNTIL: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// In the browser a compile holds up the thread that draws. The next one waits as long as this one
/// took, so units that become hot at once do not compile in one frame.
struct Pause(Option<Instant>);

impl Pause {
    fn active() -> bool {
        PAUSED_UNTIL.get().is_some_and(|t| Instant::now() < t)
    }

    /// The pause after the compile that starts now, which ends when this drops.
    fn after_this() -> Pause {
        Pause(cfg!(target_family = "wasm").then(Instant::now))
    }
}

impl Drop for Pause {
    fn drop(&mut self) {
        if let Some(start) = self.0 {
            let now = Instant::now();
            PAUSED_UNTIL.set(Some(now + (now - start)));
        }
    }
}

/// [`compile`] with the registers' current values given, and `p` itself (`keep`) if another thread may
/// do it.
///
/// `func`: the function it runs for.
fn compile_from<L: Lang>(lang: &mut L, p: &Proto<L>, keep: Option<Rc<Proto<L>>>, regs: &[L::Value], header: Option<usize>, func: &L::Value) {
    if p.debug.locked() || lang.jit_mode() == JitMode::AotOnly {
        return;
    }
    let j = &p.jit;
    if j.compiles.get() >= MAX_COMPILES {
        p.tier.fstate.set(FS_DEAD);
        return;
    }
    let now = p.tier.calls.get().wrapping_add(p.tier.ticks.get());
    let there = lang.jit_mode() == JitMode::Background && native::worker::available();
    if there && !p.native_requested() && (j.defer_stack_entry(now, p.code.len())
        || header.is_some() && j.defer_loop_rebuild(now, p.code.len()))
    {
        install_finished();
        return;
    }
    if !p.native_requested() && j.since.get().is_none() && p.inlined.is_none()
        && (now as usize) < first_stack_heat(p.code.len(), there, header.is_some())
    {
        return;
    }
    // The browser compiles the compiler too, the first time it runs: one loop has to be worth that.
    static USED: AtomicBool = AtomicBool::new(!cfg!(target_family = "wasm"));
    if !p.native_requested() {
        let heat = if USED.load(Ordering::Relaxed) { LOOP_HEAT } else { FIRST_LOOP_HEAT };
        if header.is_some() && (now < heat || p.superseded()) || Pause::active() {
            return;
        }
    }
    let starved = j.starved.get();
    if starved.waits(now, lumen_os::jitmem::exec_freed_generation) {
        return;
    }
    let mode = lang.jit_mode();
    let region = 'region: {
        match mode {
            _ if p.native_requested() => None,
            JitMode::LeafLoops if header.is_none() || leaf(p) != Leaf::Plain => return,
            JitMode::Traces if header.is_none() => {
                // Automatic function entries were filtered by on_entry.
                if log_enabled() {
                    log(format_args!("{}: hot method, {} calls, {} words", p.label(), p.tier.calls.get(), p.code.len()));
                }
                None
            }
            JitMode::Traces => {
                let Some(pc) = header else { return };
                if j.trace_miss.get() == Some(pc as u32) {
                    return;
                }
                let region = trace::Region::select(p, pc, &j.exit_pcs.borrow());
                // A cycle that leaves out a part of the loop is a guess: take the whole loop. With a
                // second such loop the function is worth it, and what the first one left out counts
                // when the function is called often enough.
                let partial = region.as_ref().is_none_or(trace::Region::partial);
                let region = if partial && spliced_candidate(p) {
                    let whole = trace::Region::whole(p, pc, &j.exit_pcs.borrow());
                    if whole.is_none() || p.tier.has_code.get() {
                        if log_enabled() {
                            log(format_args!("{}: hot loop at pc {pc}, {} words", p.label(), p.code.len()));
                        }
                        break 'region None;
                    }
                    whole
                } else {
                    region
                };
                let Some(region) = region else {
                    if log_enabled() {
                        log(format_args!("{}: no supported cycle at pc {pc}, {} words", p.label(), p.code.len()));
                    }
                    j.trace_miss.set(Some(pc as u32));
                    return;
                };
                if log_enabled() {
                    let body = region.actions.iter().filter(|&&a| a == trace::Action::Emit).count();
                    let exits = region.actions.iter().filter(|&&a| a == trace::Action::Exit).count();
                    log(format_args!("{}: trace at pc {pc}, {body} instructions, {exits} side exits", p.label()));
                }
                Some(region)
            }
            _ => None,
        }
    };
    let _pause = Pause::after_this();
    if !native::has_backend() {
        p.tier.fstate.set(FS_DEAD);
        return;
    }
    j.compiles.set(j.compiles.get() + 1);
    // Code that was asked for is there from the first call on. What replaces it later is no reason to wait.
    let waits = p.native_requested() && j.since.get().is_none();
    let since = j.since.get().unwrap_or_else(Instant::now);
    j.since.set(Some(since));
    let called = j.called_again(&p.tier);
    j.called.set(called);
    let once = since.elapsed() >= LONG_CALL;
    USED.store(true, Ordering::Relaxed);
    let spec = L::JIT.expect("a language with native code");
    let regs = regs.iter().map(|v| analyze::Held::of::<L>(&spec, v)).collect();
    let mut hints = j.hints(regs, header, lang.jit_call_epoch() as usize, p.native_requested(), once);
    hints.slots = p.insns().filter(|(_, i)| i.is_ext()).filter_map(|(pc, i)| Some((pc, lang.jit_slot(&i)?))).collect();
    hints.plain = translate::plain_regs(lang, p);
    hints.metered = lang.tick_budget().is_some();
    let cfg = native::config(16, None, native::wasm_host());
    let background = mode == JitMode::Background && !waits && native::worker::available();
    let keep = keep.filter(|_| background);
    j.told.set(j.noted.get());
    let unit = frozen::Unit::new(lang, p, keep.clone(), func);
    if let Some(keep) = keep {
        send(p, keep, unit, hints, cfg);
        return;
    }
    let start = log_enabled().then(Instant::now);
    let built = match translate::build_region(&unit, &hints, region.as_ref()) {
        Ok(b) => b,
        Err(e) => {
            refused(p, &e);
            p.tier.fstate.set(FS_DEAD);
            return;
        }
    };
    let translate::Built { mut func, classes, mut rest, uses } = built;
    // SAFETY: it was built from `unit`.
    rest.cells = unsafe { uses.keep(&unit) };
    drop(unit);
    if let Some(start) = start {
        log(format_args!("{}: {} instructions built in {} us", p.label(), func.insts.len(), start.elapsed().as_micros()));
    }
    let slot = CompileSlot::default();
    let name = if dump_target().is_some() { p.label().into_owned() } else { String::new() };
    classes.apply(&mut func);
    match rest.cut.take().filter(|_| func.insts.len() >= QUICK_INSTS) {
        Some(cut) => {
            cut.apply(&mut func);
            rest.leave_out_inner();
        }
        None => rest.inner.clear(),
    }
    slot.publish(generate(func, &cfg, &name, OptLevel::Balanced, false, &|| true));
    let generated = slot.take().unwrap_or_else(|| Err("compile lost its result".into()));
    install(p, generated, rest, &cfg);
}

/// Report that there is no IR for `p`.
fn refused<L: Lang>(p: &Proto<L>, why: &str) {
    if log_enabled() {
        log(format_args!("{}: not compiled: {why}", p.label()));
        if let Some(dir) = dump_target().filter(|d| d.is_dir()) {
            let _ = std::fs::write(dir.join(format!("{}.failed.txt", p.label())), p.disassemble());
        }
    }
}

/// The compile of the first function of `unit` to what `build` makes of it, and the job for another
/// thread that does it, `(patient, hot)` as [`compile_there`] takes them.
#[allow(clippy::type_complexity)]
fn under_way<L: Lang>(
    keep: Rc<Proto<L>>, unit: frozen::Unit<L>, hints: translate::Hints, cfg: native::Config,
    build: fn(&frozen::Unit<L>, &translate::Hints) -> Result<translate::Built<L>, String>, (patient, hot): (bool, bool),
) -> (Arc<Underway>, native::worker::Job) {
    let name = if dump_target().is_some() || log_enabled() { keep.label().into_owned() } else { String::new() };
    let asked = log_enabled().then(Instant::now);
    let background_words = hints.background_version != 0;
    let start = move || {
        let build = std::panic::AssertUnwindSafe(|| build(&unit, &hints));
        match std::panic::catch_unwind(build).unwrap_or_else(|_| Err("building the IR panicked".into())) {
            Ok(translate::Built { func, classes, mut rest, uses }) => {
                let cut = rest.cut.clone().filter(|_| func.insts.len() >= QUICK_INSTS);
                if cut.is_none() {
                    rest.inner.clear();
                }
                let counts = rest.counts;
                let settle = move || {
                    // SAFETY: it was built from `unit`.
                    rest.cells = unsafe { uses.keep(&unit) };
                    drop(unit);
                    (Ok(rest), keep as Rc<dyn std::any::Any>)
                };
                Start { func: Some((func, classes)), counts, cut, settle: Box::new(settle) }
            }
            Err(e) => {
                let settle = move || {
                    drop(unit);
                    (Err(e), keep as Rc<dyn std::any::Any>)
                };
                Start { func: None, counts: None, cut: None, settle: Box::new(settle) }
            }
        }
    };
    let at = Arc::new(Underway { start: Mutex::new(Some(Handed(Box::new(start)))), ..Underway::default() });
    let there = at.clone();
    (at, Box::new(move || compile_there(there, cfg, name, asked, patient, hot, background_words)))
}

/// Have `p`, the first function of `unit`, compiled on another thread.
fn send<L: Lang>(p: &Proto<L>, keep: Rc<Proto<L>>, unit: frozen::Unit<L>, hints: translate::Hints, cfg: native::Config) {
    let j = &p.jit;
    let patient = j.patient.get();
    let build = |unit: &frozen::Unit<L>, hints: &translate::Hints| translate::build_region(unit, hints, None);
    // A replacement for a failing guard is not necessarily hot at this entry.
    // Once direct calls switch to words the ordinary entry may hardly run.
    let hot = j.hot.get() && !takes_words(p);
    let owner: std::rc::Weak<dyn Waiter> = Rc::<Proto<L>>::downgrade(&keep);
    let (at, job) = under_way(keep, unit, hints, cfg, build, (patient, hot));
    let sent = if patient { native::worker::send_later(job, p.code.len()) } else { native::worker::send(job, p.code.len()) };
    if let Err(job) = sent {
        job();
    }
    WAITING.with_borrow_mut(|w| w.0.push((at.clone(), owner, PendingEntry::Body)));
    j.pending.replace(Some(Pending { at, rest: None, quick: false, patient, held: None, generation: p.tier.generation.get() }));
    p.tier.fstate.set(FS_COMPILING);
}

/// The part of a compile that another thread does: the IR, quickly compiled code when that is worth
/// it, and the optimized code, which waits when the function has not shown to be worth that.
fn compile_there(
    at: Arc<Underway>, cfg: native::Config, name: String, asked: Option<Instant>,
    patient: bool, hot: bool, background_words: bool,
) {
    let Some(start) = lock(&at.start).take() else { return };
    let from = asked.map(|t| t.elapsed());
    let Start { func, counts, cut, settle } = start.take()();
    let Some((mut func, classes)) = func else {
        at.built.publish(Handed(Built { settle, quick: false, held: None }));
        FINISHED.fetch_add(1, Ordering::Release);
        return;
    };
    let work = func.insts.len();
    if let (Some(asked), Some(from)) = (asked, from) {
        let took = asked.elapsed() - from;
        log(format_args!("{name}: {work} instructions built in {} us, waited {} us", took.as_micros(), from.as_micros()));
    }
    let quick = work >= QUICK_INSTS && !patient || cut.is_some();
    let defer = quick && !patient;
    let held = if defer {
        // Several workers may finish building at once. Reserve space for speculative
        // jobs in one operation. Hot jobs go straight on the queue.
        #[allow(deprecated)] // Rust 1.88 has fetch_update but not try_update.
        let kept = !hot && HELD
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(work).filter(|&total| total <= HELD_MAX))
            .is_ok();
        (hot || kept).then(|| Held { job: Arc::default(), insts: if kept { work } else { 0 }, queued: hot })
    } else {
        None
    };
    let keep_ir = !defer || held.is_some();
    let hold = held.as_ref().map(|h| h.job.clone());
    at.built.publish(Handed(Built { settle, quick, held }));
    // Tiny bodies often reduce to a few operations in the last range
    // analysis. Bound repeated cleanup on speculative packed entries
    // at the same size where stack entries use the quick compiler.
    let brief = background_words && work >= QUICK_INSTS;
    let asker = at.clone();
    let publish = move |to: &Compiled, func: lumen_codegen::Function, level| {
        let (from, size) = (asked.map(|t| t.elapsed()), func.insts.len());
        let made = std::panic::AssertUnwindSafe(|| generate(func, &cfg, &name, level, brief, &|| !asker.dropped.load(Ordering::Relaxed)));
        to.publish(std::panic::catch_unwind(made).unwrap_or_else(|_| Err("background compile panicked".into())));
        FINISHED.fetch_add(1, Ordering::Release);
        if let (Some(asked), Some(from)) = (asked, from) {
            let took = asked.elapsed() - from;
            log(format_args!("{name}: {level:?} of {size} waited {} us, took {} us", from.as_micros(), took.as_micros()));
        }
    };
    classes.apply(&mut func);
    if !quick {
        publish(&at.best, func, OptLevel::Balanced);
        return;
    }
    // Compile in the original buffers. Only a job that can actually run needs a
    // copy, sized to its contents before the quick version starts counting.
    let mut first = func;
    let best = keep_ir.then(|| first.clone());
    if let Some(lumen_codegen::InstData::Iconst { imm, .. }) = counts.map(|at| &mut first.insts[at]) {
        *imm = 1;
    }
    let Some(mut func) = best else {
        publish(&at.quick, first, OptLevel::Fast);
        return;
    };
    if let Some(cut) = cut {
        cut.apply(&mut func);
    }
    let func = Loan(Some(func));
    let publish = Arc::new(publish);
    let (there, publish_best) = (at.clone(), publish.clone());
    let optimize: native::worker::Job = Box::new(move || {
        if !there.dropped.load(Ordering::Relaxed) {
            publish_best(&there.best, func.take(), OptLevel::Balanced);
        }
    });
    let later: native::worker::Job = match hold {
        None => optimize,
        Some(job) => {
            *lock(&job) = Some(optimize);
            Box::new(move || {
                let job = lock(&job).take();
                if let Some(job) = job {
                    job();
                }
            })
        }
    };
    publish(&at.quick, first, OptLevel::Fast);
    if patient || hot {
        if let Err(job) = native::worker::send_later(later, work) {
            job();
        }
    }
}

/// `LUMEN_VM_JIT_DUMP`: `1` prints each optimized function's IR to stderr; a directory path
/// writes `<n>.ir`, `<n>.bin` (host machine code, before linking) and `<n>.wasm` (the same IR
/// through the wasm backend) there, for `cargo run -p lumen-codegen --example jitdis`.
fn dump_target() -> Option<&'static std::path::Path> {
    static DIR: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| std::env::var_os("LUMEN_VM_JIT_DUMP").map(std::path::PathBuf::from))
        .as_deref()
}

/// The pure half of a compile, given up once its result is not `wanted`.
fn generate(
    mut func: lumen_codegen::Function,
    cfg: &native::Config,
    name: &str,
    level: OptLevel,
    brief: bool,
    wanted: &dyn Fn() -> bool,
) -> Result<native::Payload, String> {
    let simd128 = cfg!(any(target_arch = "x86_64", target_arch = "aarch64", target_feature = "simd128"));
    func.quick = level == OptLevel::Fast;
    let built = dump_target().filter(|d| d.as_os_str() != "1").map(|_| func.to_string());
    let level = OptLevel::configured_or(level);
    let stats = if brief && level == OptLevel::Balanced {
        lumen_codegen::opt::optimize_in_background(&mut func, simd128, wanted)?
    } else if cfg!(debug_assertions) {
        lumen_codegen::opt::optimize_verified(&mut func, level, simd128)?
    } else {
        lumen_codegen::opt::optimize_while(&mut func, level, simd128, wanted).ok_or("not wanted any more")?
    };
    let emit = |func| {
        let payload = native::generate(func, cfg)?;
        stats.code_bytes(native::code_bytes(&payload).len());
        Ok::<_, String>(payload)
    };
    let Some(dir) = dump_target().filter(|d| d.as_os_str() != "1") else {
        if dump_target().is_some() {
            eprintln!("; {name}\n{func}");
        }
        return emit(func);
    };
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::write(dir.join(format!("{n}.ir")), format!("; {name}\n{func}"));
    let _ = std::fs::write(dir.join(format!("{n}.built")), format!("; {name}\n{}", built.unwrap_or_default()));
    let wcfg = lumen_codegen::wasm::Config { ptr32: cfg!(target_pointer_width = "32") };
    if let Ok(w) = lumen_codegen::wasm::compile_module(std::slice::from_ref(&func), &wcfg, Some) {
        let _ = std::fs::write(dir.join(format!("{n}.wasm")), w);
    }
    if std::env::var_os("LUMEN_VM_JIT_COUNT").is_some() {
        count_blocks(&mut func, dir.join(format!("{n}.count")));
    }
    let payload = emit(func)?;
    let _ = std::fs::write(dir.join(format!("{n}.bin")), native::code_bytes(&payload));
    Ok(payload)
}

/// `LUMEN_VM_JIT_COUNT` (with a dump directory): each block of a dumped function counts its
/// runs, kept as lines `block runs` in `file` and brought up to date a few times a second.
fn count_blocks(func: &mut lumen_codegen::Function, file: std::path::PathBuf) {
    use lumen_codegen::{BinaryOp, InstData, MemKind, Type};
    use std::sync::atomic::AtomicU64;
    type Counted = (std::path::PathBuf, Vec<(u32, &'static AtomicU64)>);
    static ALL: std::sync::Mutex<Vec<Counted>> = std::sync::Mutex::new(Vec::new());
    static WRITER: OnceLock<()> = OnceLock::new();
    let ptr = if cfg!(target_pointer_width = "32") { Type::I32 } else { Type::I64 };
    let mut cells = Vec::new();
    for b in func.layout.clone() {
        let cell: &'static AtomicU64 = Box::leak(Box::default());
        cells.push((b.0, cell));
        let addr = func.make_inst(InstData::Iconst { ty: ptr, imm: cell.as_ptr() as i64 });
        let at = func.results(addr)[0];
        let load = func.make_inst(InstData::Load { kind: MemKind::I64, addr: at, offset: 0 });
        let one = func.make_inst(InstData::Iconst { ty: Type::I64, imm: 1 });
        let args = [func.results(load)[0], func.results(one)[0]];
        let add = func.make_inst(InstData::Binary { op: BinaryOp::Iadd, args });
        let value = func.results(add)[0];
        let store = func.make_inst(InstData::Store { kind: MemKind::I64, addr: at, value, offset: 0 });
        func.blocks[b.index()].insts.splice(0..0, [addr, load, one, add, store]);
    }
    ALL.lock().unwrap().push((file, cells));
    WRITER.get_or_init(|| {
        std::thread::spawn(|| loop {
            std::thread::sleep(std::time::Duration::from_millis(300));
            for (file, cells) in ALL.lock().unwrap().iter() {
                let runs = cells.iter().map(|(b, c)| (b, c.load(Ordering::Relaxed))).filter(|(_, n)| *n != 0);
                let text: String = runs.map(|(b, n)| format!("{b} {n}\n")).collect();
                let _ = std::fs::write(file, text);
            }
        });
    });
}

/// Install what a background compile finished (when `p` was not reset meanwhile): whether there is
/// new code.
fn poll<L: Lang>(p: &Proto<L>) -> bool {
    // Dropped after all that looks at `p`.
    let mut _keep = None;
    let mut pending = p.jit.pending.borrow_mut();
    let Some(q) = pending.as_mut() else { return false };
    if q.generation != p.tier.generation.get() {
        let old = pending.take();
        drop(pending);
        p.tier.fstate.set(if p.jit.native.borrow().is_some() { FS_CODE } else { FS_COLD });
        // It may be all that keeps `p`.
        drop(old);
        return false;
    }
    if q.rest.is_none() {
        let Some(built) = Some(&q.at.built).filter(|b| b.is_done()).and_then(CompileSlot::take) else { return false };
        let built = built.take();
        (q.quick, q.held) = (built.quick, built.held);
        drop(pending);
        let (rest, keep) = (built.settle)();
        _keep = Some(keep);
        pending = p.jit.pending.borrow_mut();
        match rest {
            Ok(rest) => pending.as_mut().expect("still waited for").rest = Some(rest),
            Err(e) => {
                let old = pending.take();
                drop(pending);
                refused(p, &e);
                p.tier.fstate.set(if p.jit.native.borrow().is_some() { FS_CODE } else { FS_DEAD });
                drop(old);
                return false;
            }
        }
    }
    let q = pending.as_mut().expect("still waited for");
    let best = q.at.best.is_done();
    if !best && (q.patient || !q.quick || !q.at.quick.is_done()) {
        return false;
    }
    let quick = if std::mem::take(&mut q.quick) { q.at.quick.take() } else { None };
    let code = best.then(|| q.at.best.take().unwrap_or_else(|| Err("compile lost its result".into())));
    // With no saved IR, there is nothing more to wait for. Transfer
    // the metadata once and let the quick body request its own upgrade.
    let rebuild = !best && q.held.is_none();
    let mut rest = if best || rebuild {
        let rest = q.rest.take();
        *pending = None;
        rest
    } else {
        q.rest.clone()
    }.expect("built before it is compiled");
    rest.misses.rebuild.set(rebuild);
    drop(pending);
    let cfg = native::config(16, None, native::wasm_host());
    if let Some(code) = code {
        if let Some(quick) = quick.filter(|_| !rest.inner.is_empty()) {
            install(p, quick, translate::Rest { inner: Vec::new(), ..rest.clone() }, &cfg);
        }
        rest.leave_out_inner();
        install(p, code, rest, &cfg);
    } else if let Some(quick) = quick {
        rest.inner.clear();
        install(p, quick, rest, &cfg);
    }
    true
}

/// Native code of `p` polls at `pc`, the head of a loop or the call of a function with one that runs in
/// place.
pub(super) fn polled<L: Lang>(lang: &mut L, th: &mut Thread<L>, p: &Proto<L>, pc: usize) {
    let within = |n: &Rc<Native>| {
        let loops = &n.quick.as_ref().unwrap_or(n).loops;
        let around = loops.iter().filter(|(h, back)| n.inner.contains(h) && (*h as usize..=*back as usize).contains(&pc));
        around.map(|l| l.0).max().or_else(|| Some(pc as u32).filter(|h| n.inner.contains(h)))
    };
    let around = p.jit.native.borrow().as_ref().and_then(within);
    if let Some(h) = around {
        stay(lang, th, p, h as usize);
    }
    warm(lang, th, p);
}

/// IR of at most so many instructions is optimized before other functions get their first code: more of it
/// would keep all threads from them.
const SHORT_INSTS: usize = 1000;

/// The first warm interval makes the interpreter try direct calls on words.
/// Give those calls a chance to take over before optimizing the same body
/// again for the register stack. A loop or other persistent user of the
/// ordinary entry can still pay for that optimization on its own.
const ENTRY_WORK: i64 = 48 * WARM_WORK;

impl ProtoJit {
    fn warm_on_words(&self, first: bool) -> bool {
        let w = self.on_words.code.borrow();
        !w.refused && (first || w.code.is_some() || w.pending.is_some())
    }
}

#[test]
fn a_warm_poll_waits_for_the_replacement_quick_body() {
    // The worker has published the translation. A poll took it while
    // the old body was running, before the worker published quick code.
    let rest = translate::Rest {
        externs: vec![], syms: vec![], sites: 0, osr: vec![], trace: false, loops: vec![],
        read_guards: vec![], guarded: vec![], fact_exits: vec![], untaken: vec![], only: false,
        steady: vec![], idle: vec![], inner: vec![], cut: None, left: vec![], misses: Rc::default(),
        counts: None, onward: false, catches: false, entries: vec![], cells: Rc::new(()),
    };
    let mut pending = Pending {
        at: Arc::default(), rest: Some(rest), quick: true, patient: false,
        held: Some(Held { job: Arc::default(), insts: 0, queued: true }), generation: 0,
    };
    assert!(pending.warm_job().is_none());
    pending.quick = false;
    assert!(pending.warm_job().unwrap().queued);
    pending.held.as_mut().unwrap().queued = false;
    assert!(!pending.warm_job().unwrap().queued);
}

#[test]
fn a_refused_word_entry_does_not_hold_up_ordinary_code() {
    let j = ProtoJit::default();
    assert!(j.warm_on_words(true));
    assert!(!j.warm_on_words(false));
    j.on_words.code.borrow_mut().refused = true;
    assert!(!j.warm_on_words(true));
}

/// Native code of `p` polls: when that is quick code and it ran for [`WARM_WORK`], have it optimized.
pub(super) fn warm<L: Lang>(lang: &mut L, th: &mut Thread<L>, p: &Proto<L>) {
    let j = &p.jit;
    let again = j.native.borrow().as_ref().is_some_and(|n| n.onward && n.started());
    if again && !waits(p) {
        j.called.set(true);
        j.compiles.set(j.compiles.get().saturating_sub(1));
        recompile(lang, th, p, "called again");
        return;
    }
    let native = j.native.borrow();
    let Some(misses) = native.as_ref().map(|n| &n.misses).filter(|m| m.spent.get() != 0) else { return };
    let mut pending = j.pending.borrow_mut();
    let queued = match pending.as_ref() {
        Some(q) => match q.warm_job() {
            Some(held) => held.queued,
            None => return,
        },
        None if misses.rebuild.get() => false,
        None => return,
    };
    let first = !j.hot.replace(true);
    if !queued && takes_words(p) && !makes_lists(p) && j.warm_on_words(first) && !misses.deferred.replace(true) {
        misses.spent.set(0);
        misses.work.set(ENTRY_WORK);
        return;
    }
    // Release the borrows before the host's log sink or the compiler runs.
    let held = pending.as_mut().and_then(|q| q.held.take());
    misses.rebuild.set(false);
    drop(pending);
    drop(native);
    if log_enabled() {
        log(format_args!("{}: runs a lot", p.label()));
    }
    let Some(held) = held else {
        j.compiles.set(j.compiles.get().saturating_sub(1));
        improve(lang, th, p, "runs a lot");
        return;
    };
    let Some(job) = lock(&held.job).take() else { return };
    let insts = held.insts;
    let sent = if insts <= SHORT_INSTS {
        native::worker::send(job, insts / translate::INSTS_PER_WORD)
    } else {
        native::worker::send_soon(job, insts)
    };
    if let Err(job) = sent {
        job();
    }
}

/// Whether what is installed now, at a safepoint of the native code of `p`, replaces that code.
pub(super) fn replaced<L: Lang>(p: &Proto<L>) -> bool {
    let code = || p.jit.native.borrow().as_ref().map(Rc::as_ptr);
    let before = code();
    install_finished();
    before != code() && p.tier.fstate.get() == FS_CODE
}

fn install<L: Lang>(
    p: &Proto<L>,
    generated: Result<native::Payload, String>,
    rest: translate::Rest,
    cfg: &native::Config,
) {
    let loaded = generated.and_then(|payload| {
        let externs = &rest.externs;
        native::load(
            payload,
            cfg,
            &|id, _| externs.get(id as usize).copied(),
            &mut |_| false,
        )
    });
    match loaded {
        Ok(l) => {
            if log_enabled() || log_wanted().1 {
                #[cfg(target_arch = "wasm32")]
                log(format_args!("{}: compiled at Wasm table slot {}, {} loop entries, {} words, heat {}", p.label(), l.entry, rest.osr.len(), p.code.len(), p.tier.calls.get().wrapping_add(p.tier.ticks.get())));
                #[cfg(not(target_arch = "wasm32"))]
                log(format_args!("{}: {} bytes at {:p}, {} loop entries, {} words, heat {}, {} rare at {:p}", p.label(), l.len, l.start, rest.osr.len(), p.code.len(), p.tier.calls.get().wrapping_add(p.tier.ticks.get()), l.rare.1, l.rare.0));
            }
            let mut s = p.jit.starved.get();
            s.clear();
            p.jit.starved.set(s);
            place_translated(p, rest, l.len + l.rare.1, l.entry, l.keep);
            for w in p.jit.all_words() {
                let mut w = w.code.borrow_mut();
                if std::mem::take(&mut w.unseen) {
                    w.refused = false;
                }
            }
        }
        Err(e) if e == lumen_os::jitmem::EXEC_EXHAUSTED => {
            let mut s = p.jit.starved.get();
            let now = p.tier.calls.get().wrapping_add(p.tier.ticks.get());
            s.fail(now, STARVED_BACKOFF, lumen_os::jitmem::exec_freed_generation());
            p.jit.starved.set(s);
            p.jit.compiles.set(p.jit.compiles.get().saturating_sub(1));
            p.tier.fstate.set(if p.jit.native.borrow().is_some() { FS_CODE } else { FS_COLD });
        }
        Err(e) => {
            if log_enabled() {
                log(format_args!("{}: compile failed: {e}", p.label()));
            }
            p.tier.fstate.set(if p.jit.native.borrow().is_some() { FS_CODE } else { FS_DEAD });
        }
    }
}

/// Make `code` the native code of `p`.
fn place_translated<L: Lang>(p: &Proto<L>, rest: translate::Rest, len: usize, entry: usize, keep: Box<dyn std::any::Any>) {
    p.jit.catches.set(p.jit.catches.get() || rest.catches);
    crate::footprint::count(len);
    place(p, Native::of(rest, len, entry, keep));
}

/// How often code that is entered on words is made to take less of the stack.
const LARGE_MAX: u8 = 4;

/// Compiles of the code of a function that is entered on words, at most.
const WORDS_MAX: u32 = 12;

/// A threaded call can try the shared entry without making a stack frame.
#[inline(always)]
pub(super) fn has_words<L: Lang>(p: &Proto<L>) -> bool {
    L::JIT_LATE.is_some() && p.jit.on_words.entry.get() != 0
}

impl ProtoJit {
    fn waiting_for_words(&self) -> bool {
        self.on_words.entry.get() == 0 && self.on_words.code.borrow().pending.is_some()
    }
}

#[test]
fn first_entry_waits_only_for_a_missing_word_body() {
    let j = ProtoJit::default();
    assert!(!j.waiting_for_words());
    assert!(!j.defer_stack_entry(0, 100));
    let at = Arc::new(Underway::default());
    *lock(&at.start) = Some(Handed(Box::new(|| unreachable!("not queued"))));
    j.on_words.code.borrow_mut().pending = Some(Pending {
        at, rest: None, quick: false, patient: true, held: None, generation: 0,
    });
    assert!(j.waiting_for_words());
    assert!(j.defer_stack_entry(64, 100));
    assert!(!j.defer_stack_entry(STACK_WAIT as u32, usize::MAX));
    j.on_words.entry.set(1);
    assert!(!j.waiting_for_words(), "a replacement is not a missing entry");
    j.on_words.entry.set(0);
    j.on_words.code.borrow_mut().pending = None;
    assert!(!j.waiting_for_words());
}

#[test]
fn an_entry_on_words_only_delays_the_first_stack_compile() {
    let j = ProtoJit::default();
    j.on_words.entry.set(1);
    assert!(j.defer_stack_entry(250, 100));
    assert!(!j.defer_stack_entry(100 * STACK_HEAT as u32, 100));
    assert!(!j.defer_stack_entry(STACK_WAIT as u32, usize::MAX));
    j.compiles.set(1);
    assert!(!j.defer_stack_entry(250, 100));
    assert!(j.defer_loop_rebuild(250, 100));
    assert!(!j.defer_loop_rebuild(STACK_WAIT as u32, usize::MAX));
    j.on_words.entry.set(0);
    assert!(!j.defer_loop_rebuild(250, 100));
    j.on_words.entry.set(1);
    j.since.set(Some(Instant::now()));
    j.compiles.set(0);
    assert!(j.covered_by_words(250, 100));
    assert!(!j.defer_loop_rebuild(250, 100));
    assert!(!j.defer_stack_entry(250, 100), "a refunded retry still needs its loop entry");
}

/// Whether `p` can have code that is entered on words.
fn takes_words<L: Lang>(p: &Proto<L>) -> bool {
    let late = L::JIT_LATE.is_some_and(|late| (late.callee)(p).is_some());
    late && L::JIT_FUNCTION.is_some() && !p.vararg && !p.bind && !p.debug.locked() && p.nparams as usize <= words::MOST_ARGS
}

/// Whether a call of `p` makes lists of its arguments.
fn makes_lists<L: Lang>(p: &Proto<L>) -> bool {
    p.jit.listed.get().is_some() || (0..p.max_stack as usize).any(|r| matches!(L::jit_entry_reg(p, r, 0), EntryReg::List { .. }))
}

/// The code of `p` for a call on words with `nargs` arguments, if it can have some.
fn given_for<L: Lang>(p: &Proto<L>, nargs: usize) -> Option<PerCount> {
    if !makes_lists(p) {
        return Some(None);
    }
    (nargs < MOST_LISTED).then_some(Some(nargs as u8))
}

/// The numbers of arguments, as a set of bits, that `p` can be entered on words with, as far as that was not
/// tried in vain, and whether it makes lists of them.
fn may_take_words<L: Lang>(p: &Proto<L>) -> (u32, bool) {
    if !takes_words(p) {
        return (0, false);
    }
    if !makes_lists(p) {
        return (if p.jit.on_words.code.borrow().refused { 0 } else { u32::MAX }, false);
    }
    let refused = |n: usize| p.jit.listed.get().is_some_and(|all| all[n].code.borrow().refused);
    ((0..MOST_LISTED).filter(|&n| !refused(n)).fold(0, |set, n| set | 1 << n), true)
}

/// Ask for the code of the function `func`, whose closure is `c`, that is entered on words with `nargs`
/// arguments, unless there is some: whether there may be.
fn ask_words<L: Lang>(lang: &mut L, c: &super::Closure<L>, func: &L::Value, nargs: usize) -> bool {
    let j = &c.proto.jit;
    let Some(given) = given_for(&c.proto, nargs) else { return false };
    let ask = {
        let mut w = j.words_code(given).borrow_mut();
        let none = w.code.is_none() && w.pending.is_none() && !w.refused;
        w.refused |= none && !takes_words(&c.proto);
        let p = &c.proto;
        none && !w.refused
            && !(lang.jit_mode() == JitMode::Background
                && native::worker::available()
                && !p.native_requested()
                && w.gathering(p.tier.calls.get().saturating_add(p.tier.ticks.get())))
    };
    if ask {
        send_words(lang, c, func, given);
    }
    !j.words_code(given).borrow().refused
}

/// Have the code of the function `func`, whose closure is `c`, compiled that is entered on words.
fn send_words<L: Lang>(lang: &mut L, c: &super::Closure<L>, func: &L::Value, given: PerCount) {
    let (p, j) = (&c.proto, &c.proto.jit);
    {
        let mut w = j.words_code(given).borrow_mut();
        if w.pending.is_some() {
            return;
        }
        if w.compiles >= WORDS_MAX {
            w.refused = true;
        }
        if w.refused {
            drop(w);
            retire_words(p, given);
            return;
        }
        w.compiles += 1;
    }
    let mut hints = j.hints(Vec::new(), None, lang.jit_call_epoch() as usize, false, false);
    hints.first = false;
    hints.given = given;
    hints.metered = lang.tick_budget().is_some();
    hints.large = j.words_code(given).borrow().large;
    let background = lang.jit_mode() == JitMode::Background && native::worker::available();
    if background && !p.native_requested() {
        hints.background_version = j.words_code(given).borrow().compiles;
    }
    let cfg = native::config(16, None, native::wasm_host());
    let unit = frozen::Unit::new(lang, p, Some(p.clone()), func);
    let (at, job) = under_way(p.clone(), unit, hints, cfg, translate::build_words, (true, false));
    let owner: std::rc::Weak<dyn Waiter> = Rc::<Proto<L>>::downgrade(p);
    WAITING.with_borrow_mut(|w| w.0.push((at.clone(), owner, PendingEntry::Words)));
    let pending = Pending { at, rest: None, quick: false, patient: true, held: None, generation: p.tier.generation.get() };
    j.words_code(given).borrow_mut().pending = Some(pending);
    // A replacement is serving calls that already failed enough guards
    // to pay for a rebuild. Give them the priority of a first entry.
    let left = if !background {
        Some(job)
    } else if j.word_code(given).entry.get() != 0 {
        native::worker::send(job, p.code.len()).err()
    } else {
        native::worker::send_later(job, p.code.len()).err()
    };
    if let Some(job) = left {
        job();
        poll_words(p);
    }
}

/// Install the code of `p` that is entered on words, once it is there.
fn poll_words<L: Lang>(p: &Proto<L>) {
    // Dropped after all that looks at `p`.
    let mut keep = Vec::new();
    for k in 0..p.jit.all_words().count() {
        poll_words_for(p, k.checked_sub(1).map(|n| n as u8), &mut keep);
    }
}

fn poll_words_for<L: Lang>(p: &Proto<L>, given: PerCount, keeps: &mut Vec<Rc<dyn std::any::Any>>) {
    let code_of = p.jit.words_code(given);
    let Some(mut q) = code_of.borrow_mut().pending.take() else { return };
    if q.generation != p.tier.generation.get() {
        return;
    }
    if q.rest.is_none() {
        let Some(built) = Some(&q.at.built).filter(|b| b.is_done()).and_then(CompileSlot::take) else {
            code_of.borrow_mut().pending = Some(q);
            return;
        };
        let (rest, keep) = (built.take().settle)();
        keeps.push(keep);
        match rest {
            Ok(rest) => q.rest = Some(rest),
            Err(e) => {
                if log_enabled() {
                    log(format_args!("{} on words: not compiled: {e}", p.label()));
                }
                let mut w = code_of.borrow_mut();
                (w.refused, w.unseen) = (true, true);
                drop(w);
                retire_words(p, given);
                return;
            }
        }
    }
    if !q.at.best.is_done() {
        code_of.borrow_mut().pending = Some(q);
        return;
    }
    let code = q.at.best.take().unwrap_or_else(|| Err("compile lost its result".into()));
    let rest = q.rest.take().expect("built before it is compiled");
    drop(q);
    let cfg = native::config(16, None, native::wasm_host());
    let large = Cell::new(false);
    let fits = |payload: native::Payload| {
        let stack = native::stack_bytes(&payload);
        large.set(stack > WORDS_STACK);
        if large.get() { Err(format!("it takes {stack} bytes of the stack")) } else { Ok(payload) }
    };
    let load = |payload| native::load(payload, &cfg, &|id, _| rest.externs.get(id as usize).copied(), &mut |_| false);
    match code.and_then(fits).and_then(load) {
        Ok(l) => {
            if log_enabled() {
                log(format_args!("{} on words: {} bytes at {:p}, {} rare at {:p}", p.label(), l.len, l.start, l.rare.1, l.rare.0));
            }
            caches::installed(p, &rest.cells);
            let code = Rc::new(Native::of(rest, l.len + l.rare.1, l.entry, l.keep));
            retire_words(p, given);
            if !code.is_steady() {
                // It is asked for again.
                let mut w = code_of.borrow_mut();
                w.compiles = w.compiles.saturating_sub(1);
                return;
            }
            p.jit.word_code(given).entry.set(l.entry);
            code_of.borrow_mut().code = Some(code);
        }
        Err(e) => {
            if log_enabled() {
                log(format_args!("{} on words: compile failed: {e}", p.label()));
            }
            let mut w = code_of.borrow_mut();
            w.large += u8::from(large.get());
            // It is asked for again, to be smaller.
            w.refused = !large.get() || w.large > LARGE_MAX;
            drop(w);
            // What there is was to be replaced as it leaves too often.
            retire_words(p, given);
        }
    }
}

/// Drop the code of `p` that is entered on words (its running activations go on in it).
fn retire_words<L: Lang>(p: &Proto<L>, given: PerCount) {
    let w = p.jit.word_code(given);
    w.entry.set(0);
    let old = w.code.borrow_mut().code.take();
    if let Some(old) = old {
        caches::retire(old);
    }
}

/// The code of the function `func` that is entered on words left at once: have it compiled again if
/// something it took for given changed.
fn entry_on_words_failed<L: Lang>(lang: &mut L, func: &L::Value, nargs: usize) {
    let super::Callee::Closure(c) = L::callee(func) else { return };
    let Some(given) = given_for(&c.proto, nargs) else { return };
    if unsteady(&c.proto, Some(given)) {
        retire_words(&c.proto, given);
        free_compile(&c.proto, given);
        send_words(lang, c, func, given);
    }
}

/// The next compile of the code of `p` that is entered on words does not count: no guess was wrong.
fn free_compile<L: Lang>(p: &Proto<L>, given: PerCount) {
    let mut w = p.jit.words_code(given).borrow_mut();
    w.compiles = w.compiles.saturating_sub(1);
}

/// [`leave_out`] for the code that is entered on words of the function `func`, whose closure is `c`.
fn leave_out_on_words<L: Lang>(lang: &mut L, c: &super::Closure<L>, func: &L::Value, misses: &translate::Misses) {
    let (p, given) = (&c.proto, misses.given.get());
    if p.jit.words_code(given).borrow().pending.is_some() {
        return;
    }
    let changed = unsteady(p, Some(given));
    let failing = misses.learn(p.code.len(), true, !changed);
    if changed {
        free_compile(p, given);
    }
    log_with(|| format!("{} on words: {}, guards of {failing} fail", p.label(), if changed { "a steady value changed" } else { "again" }));
    p.jit.lost.set(0);
    send_words(lang, c, func, given);
}

fn place<L: Lang>(p: &Proto<L>, mut code: Native) {
    // It may have entries for other loops.
    p.tier.pass(0, 0);
    let entry = code.entry;
    let trace = code.trace;
    caches::installed(p, &code._cells);
    if trace {
        let installed = p.jit.native.borrow();
        if let Some(mut node) = installed.as_ref().filter(|n| n.trace) {
            while let Some(next) = node.next_trace.get() {
                node = next;
            }
            let _ = node.next_trace.set(Rc::new(code));
            return;
        }
    }
    let loops = code.osr.iter().any(|&h| h != u32::MAX);
    if !code.inner.is_empty() {
        code.quick = p.jit.native.borrow().clone().filter(|n| Rc::ptr_eq(&n._cells, &code._cells));
    }
    if code.onward {
        code.start = p.jit.native.borrow().as_ref().map(|n| if n.onward { n.start.clone() } else { Some(n.clone()) }).unwrap_or_default().filter(|n| !n.trace);
    }
    let entry = if code.onward { code.start.as_ref().map_or(0, |s| s.entry) } else { entry };
    let old = p.jit.native.replace(Some(Rc::new(code)));
    if !trace && !p.vararg && !p.bind {
        p.jit.dconsts.set(p.consts.as_ptr() as usize);
        p.jit.revision.set(p.jit.revision.get().saturating_add(1));
        p.jit.dentry.set(entry);
    } else {
        p.jit.dentry.set(0);
    }
    if let Some(old) = old {
        caches::retire(old);
    }
    p.jit.entry_fails.set(0);
    // Exits the code it replaces counted are not this code's.
    p.jit.deopts.borrow_mut().clear();
    p.jit.lost.set(0);
    // OSR code cannot run from pc 0. Keep counting function calls so a later
    // request for eager compilation can upgrade it to a whole-function entry.
    p.tier.fstate.set(if trace { FS_COLD } else { FS_CODE });
    // Backward jumps look for a loop entry only when some loop has one.
    p.tier.has_code.set(loops);
}

/// The instruction at `pc` of `p` (verified code).
fn insn_at<L: Lang>(p: &Proto<L>, pc: usize) -> Insn {
    p.insn(pc).expect("verified instruction")
}
