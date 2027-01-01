//! The `Lang` trait: everything the shared dispatch loop asks of a language.
//!
//! Hooks come in two kinds. **Fast hooks** (`*_fast`, the number accessors, `truthy`) take
//! borrowed operands and no thread: they cannot call back into the VM, and the loop calls them
//! inline (implement them `#[inline]`). **Slow hooks** (`*_slow`, `concat`, the call and
//! iteration hooks) take the thread and owned operands: they may run language code
//! (metamethods, dunders) through [`call`](super::call). The loop calls slow hooks from
//! `#[cold]` paths and reloads its register view after each.
//!
//! A hook that gets the thread may push values and make reentrant calls above the running frame.
//! Extension ops and the iteration hooks may also write the frame's registers
//! ([`Thread::set_slot`] at or above `base`); nothing may write below them.

use std::cell::Cell;
use std::rc::Rc;

#[cfg(feature = "jit")]
use super::jit::{ElemClass, ElemSpec, EntryReg, EqSpec, ExtJit, FrameLeaves, IcFieldSpec, JitMode, JitSpec, SlotSpec, TableSpec, CALL_WORDS};
use super::op::{ArithOp, CmpOp};
#[cfg(feature = "jit")]
use super::op::Op;
use super::{BodyCall, Captured, Closure, EachOp, FoldUses, Insn, MathCall, Moved, Operand, Proto, Storage, Thread};
use crate::exec::{IcSlot, Suspend};
use crate::value::VmValue;

/// A call into a native (or a not-directly-callable value): the callee is at slot `func` of the
/// thread, its `nargs` arguments follow it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeCall {
    pub func: usize,
    pub nargs: usize,
}

impl NativeCall {
    /// The slot of argument 0.
    #[inline]
    pub fn first(&self) -> usize {
        self.func + 1
    }
}

/// How a native call ended. Its values are the top `n` slots of the thread (pushed with
/// [`Thread::push`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeRet {
    /// Returned `n` values.
    Return(usize),
    /// Suspend the coroutine yielding `n` values (Luau's `coroutine.yield`). The resume values
    /// become the call's results.
    Yield(usize),
}

/// [`Lang::call_other`]: how a call to a value that is neither a closure nor a native went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallOther {
    /// Handled like a native: `n` values on top of the thread.
    Return(usize),
    /// The language rewrote the call window (e.g. `__call`: the metamethod into `func`, the
    /// object inserted as argument 0); call again with `nargs` arguments.
    Retry { nargs: usize },
}

/// A call that is one of another value it has: what is called passes it on, as a method that calls its
/// receiver does. Places count the values of a call from the receiver, 0, and the first argument, 1; one
/// that is not there has the empty value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PassedCall {
    /// What is called, and what becomes its receiver.
    pub callee: u8,
    pub receiver: u8,
    /// Where its arguments are.
    pub args: u8,
    pub how: PassedArgs,
    /// What it calls fills its receiver, an object, for the value here, which the language gets before the
    /// call is made ([`Lang::passes_fill`]).
    pub fills: Option<u8>,
}

/// What a [`PassedCall`] finds at the place of its arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PassedArgs {
    /// The first of them, and the others behind it.
    Each,
    /// A list of them. None is an empty one if it is `optional`.
    List { optional: bool },
    /// The first of them, and the others behind it, all behind those that what passes the call on has. It
    /// has what is called and the receiver as well ([`Lang::held_call`]).
    Held,
}

/// [`Lang::frame_enter`]: the call a frame was pushed for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameEntry {
    /// The slot of the function value.
    pub func: usize,
    /// The frame's register 0.
    pub base: usize,
    /// Arguments passed (at `base..`; missing parameters already hold the empty value).
    pub nargs: usize,
}

/// [`Lang::callee`]: what kind of function a value is.
pub enum Callee<'a, L: Lang> {
    /// A bytecode function: the loop pushes a frame and keeps running in it.
    Closure(&'a Closure<L>),
    /// A native: [`Lang::call_native`].
    Native,
    /// A bytecode function whose prototype is a [shell](Proto::shell): after [`Lang::write_callee`]
    /// it is a [`Callee::Closure`] or a [`Callee::Other`].
    Shell,
    /// Anything else: [`Lang::call_other`].
    Other,
}

/// [`Lang::iter_next`]: one step of a generic `for`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IterStep {
    /// The loop variables were written.
    Values,
    /// The iteration is over.
    Done,
    /// No fast path: call the generator `R(A)(R(A+1), R(A+2))`.
    Call,
}

/// [`Lang::ext`]: how an extension op continues.
pub enum ExtFlow<V> {
    /// The next instruction.
    Next,
    /// The instruction at this pc of the same prototype (must start an instruction).
    /// A non-branching op may return its own pc after a successful
    /// [`Thread::yield_at_poll`]. It must leave its inputs intact, with no
    /// partial effect. Resuming the coroutine retries just this instruction.
    Jump(usize),
    /// Suspend the coroutine (`Yield` / `Await`); the resume values land in registers
    /// `dst..` (`want` of them, or all with `want < 0`).
    Suspend { s: Suspend<V>, dst: u8, want: i32 },
}

/// Where an extension op runs.
pub struct ExtCtx<'a, L: Lang> {
    pub proto: &'a Proto<L>,
    pub closure: &'a Closure<L>,
    /// The frame's register 0 (absolute slot).
    pub base: usize,
    /// The instruction's pc.
    pub pc: usize,
    pub insn: Insn,
}

/// Which numeric `for` operand was not a number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForPart {
    Initial,
    Limit,
    Step,
}

/// An error the loop itself raises; [`Lang::vm_error`] turns it into a thrown value.
pub enum VmError<'a, V> {
    /// Past the depth limit, or the native stack is exhausted.
    StackOverflow,
    /// Calling a value that is not callable ([`Lang::call_other`]'s default).
    NotCallable(&'a V),
    /// A numeric `for` operand is not a number.
    ForLoop(ForPart, &'a V),
    /// A yield outside a coroutine, or across a native call.
    YieldOutside,
    /// An extension opcode the language does not handle, or one that jumped out of its code.
    BadOp(u8),
    /// The host has the script fail as it ran for too long, with this message. It can be caught.
    OutOfTicks(&'a str),
}

/// Where a thrown value passes ([`Lang::throw_at`]).
pub struct Site<'a, L: Lang> {
    pub proto: &'a Proto<L>,
    /// The function the frame runs.
    pub closure: &'a Closure<L>,
    /// The instruction (for a caller: its call instruction).
    pub pc: usize,
    /// The frame's own instruction raised it (as opposed to a callee frame it passed up from).
    pub raised: bool,
}

impl<L: Lang> Site<'_, L> {
    pub fn line(&self) -> u32 {
        self.proto.line_at(self.pc)
    }
}

/// `a` to the power `b`. A square is a product, as compiled code computes it.
#[inline]
pub fn power(a: f64, b: f64) -> f64 {
    if b == 2.0 { a * a } else { a.powf(b) }
}

/// A language running on the shared loop. See the module docs for fast and slow hooks.
pub trait Lang: Sized + 'static {
    /// The value type. `Default` is the empty value (nil / None / undefined) the loop fills
    /// fresh registers and missing arguments with.
    type Value: VmValue + Clone + Default;
    /// Per-site inline-cache state.
    type Ic: IcSlot;
    /// What the emitters of native code read of the language's state, as it was when a compile was
    /// asked for ([`Lang::jit_view`]): they run on another thread. `()` when they read none. All
    /// its counted references are its own, or counted atomically: what it shares with the language it
    /// holds behind them.
    type JitView: Default + 'static;
    /// What there was to find for them in one function ([`Lang::jit_look`]). Compiles of all functions
    /// that call it share that, on several threads.
    type JitLook: Default + 'static;
    /// Language data on each prototype.
    type ProtoData;

    /// Integers are a number kind of their own (Python): arithmetic and compares try
    /// [`Lang::int`] after [`Lang::num`].
    const HAS_INT: bool = false;

    // ---- numbers and truthiness ---------------------------------------------------------

    /// The float a value holds, if it is one.
    fn num(v: &Self::Value) -> Option<f64>;
    fn from_num(n: f64) -> Self::Value;
    /// The integer a value holds, if it is one (only read when [`Lang::HAS_INT`]).
    #[inline]
    fn int(v: &Self::Value) -> Option<i64> {
        let _ = v;
        None
    }
    /// `LoadInt` and integer results.
    #[inline]
    fn from_int(i: i64) -> Self::Value {
        Self::from_num(i as f64)
    }
    /// Enable specialized numeric instructions. The integer hooks must represent
    /// signed wrapping add/sub/mul and truncating division/remainder. Division by
    /// zero and MIN / -1 still go through normal arithmetic. Float32 operations
    /// round at each instruction. A boxed result must round-trip through its
    /// corresponding accessor. Unused 32-bit representations can return None.
    const TYPED_ARITH: bool = false;

    #[inline]
    fn int32(_v: &Self::Value) -> Option<i32> {
        None
    }
    #[inline]
    fn from_int32(i: i32) -> Self::Value {
        Self::from_int(i as i64)
    }
    #[inline]
    fn float32(_v: &Self::Value) -> Option<f32> {
        None
    }
    #[inline]
    fn from_float32(f: f32) -> Self::Value {
        Self::from_num(f as f64)
    }

    fn from_bool(b: bool) -> Self::Value;
    /// `v` has no drop glue and clones as a bit copy (nil, booleans, numbers): the loop then
    /// overwrites and copies it without the per-tag drop and clone code.
    #[inline(always)]
    fn trivial(v: &Self::Value) -> bool {
        let _ = v;
        false
    }
    /// Whether overwriting `v` takes no more than [`Lang::give_back`].
    #[inline(always)]
    fn loose(v: &Self::Value) -> bool {
        Self::trivial(v)
    }
    /// Give back the count of `v`, if it holds one: it is [loose](Lang::loose), and forgotten after.
    #[inline(always)]
    fn give_back(v: &Self::Value) {
        let _ = v;
    }
    /// Count `v` once more, for a copy of its bits. False, with nothing changed, for a value that is
    /// not copied that way.
    #[inline(always)]
    fn share(v: &Self::Value) -> bool {
        Self::trivial(v)
    }
    /// The value that ends a generic `for`.
    fn is_nil(v: &Self::Value) -> bool;
    /// A second "no value" that a nil test may include ([`NIL_NULL`](super::NIL_NULL)): the
    /// language's null where it tells null apart from nil.
    #[inline(always)]
    fn is_null(v: &Self::Value) -> bool {
        let _ = v;
        false
    }

    /// Float arithmetic; `None` defers to [`Lang::arith_slow`]. The default is Lua's (floor
    /// division and floored modulo).
    #[inline(always)]
    fn arith_num(op: ArithOp, a: f64, b: f64) -> Option<f64> {
        Some(match op {
            ArithOp::Add | ArithOp::Sub | ArithOp::Mul | ArithOp::Div => return op.ieee(a, b),
            ArithOp::IDiv => (a / b).floor(),
            ArithOp::Mod => {
                if b.is_infinite() && a.is_finite() {
                    if (a >= 0.0) == (b > 0.0) {
                        a
                    } else {
                        b
                    }
                } else {
                    a - (a / b).floor() * b
                }
            }
            ArithOp::Pow => power(a, b),
        })
    }
    /// Integer arithmetic (only with [`Lang::HAS_INT`]); `None` defers to the slow path.
    #[inline(always)]
    fn arith_int(op: ArithOp, a: i64, b: i64) -> Option<Self::Value> {
        let _ = (op, a, b);
        None
    }
    /// Optional pure addition for borrowed, non-numeric operands. The
    /// result must be independent of operand ownership. No calls, stack
    /// access, collection or exceptions are allowed. Check site-specific
    /// semantics (such as an update) before accepting. A miss runs the
    /// ordinary owned operation with a published frame and program counter.
    #[inline]
    fn add_borrowed(
        proto: &Proto<Self>,
        pc_after: usize,
        a: &Self::Value,
        b: &Self::Value,
    ) -> Option<Self::Value> {
        let _ = (proto, pc_after, a, b);
        None
    }
    /// Whether native code asks [`Lang::add_quick`] first where an addition is not one of numbers.
    #[cfg(feature = "jit")]
    const JIT_ADD_QUICK: bool = false;
    /// [`Lang::add_borrowed`] with what the language keeps to be quick, of any operands.
    #[cfg(feature = "jit")]
    fn add_quick(&mut self, proto: &Proto<Self>, pc_after: usize, a: &Self::Value, b: &Self::Value) -> Option<Self::Value> {
        Self::add_borrowed(proto, pc_after, a, b)
    }
    /// Arithmetic on anything else (coercion, metamethods, dunders, errors).
    fn arith_slow(
        &mut self,
        th: &mut Thread<Self>,
        op: ArithOp,
        a: Self::Value,
        b: Self::Value,
    ) -> Result<Self::Value, Self::Value>;
    /// Whether there are values that [`Lang::counts_as`] gives a number for.
    const COUNTS: bool = false;
    /// The number that `v`, which is none, counts as for arithmetic, where that runs no code and throws
    /// nothing. `adds`: for an addition, which may do something else with it.
    #[inline(always)]
    fn counts_as(&self, v: &Self::Value, adds: bool) -> Option<f64> {
        let _ = (v, adds);
        None
    }
    /// Unary minus on a non-number.
    fn neg_slow(&mut self, th: &mut Thread<Self>, a: Self::Value) -> Result<Self::Value, Self::Value>;

    /// Whether two values that are not both numbers are equal, where that takes no look at what they
    /// refer to.
    #[inline(always)]
    fn same_quick(a: &Self::Value, b: &Self::Value) -> Option<bool> {
        let _ = (a, b);
        None
    }
    /// A comparison of two non-numbers without calling back (e.g. identity, nil == nil);
    /// `None` defers to the slow path.
    #[inline]
    fn compare_fast(op: CmpOp, a: &Self::Value, b: &Self::Value) -> Option<bool> {
        let _ = (op, a, b);
        None
    }
    /// A comparison producing a value (Python's rich compare may return any object).
    fn compare_slow(
        &mut self,
        th: &mut Thread<Self>,
        op: CmpOp,
        a: Self::Value,
        b: Self::Value,
    ) -> Result<Self::Value, Self::Value>;
    /// A comparison as a branch condition.
    fn compare_truth_slow(
        &mut self,
        th: &mut Thread<Self>,
        op: CmpOp,
        a: Self::Value,
        b: Self::Value,
    ) -> Result<bool, Self::Value> {
        let v = self.compare_slow(th, op, a, b)?;
        match Self::truthy(&v) {
            Some(t) => Ok(t),
            None => self.truthy_slow(th, v),
        }
    }

    /// The kind of a value, an `ON_*` number of [`crate::kind`]: the one by which the library of the
    /// language names it ([`Op::IsKind`](super::Op::IsKind)).
    fn kind_of(&self, v: &Self::Value) -> u8;

    /// Truthiness without calling back; `None` defers to [`Lang::truthy_slow`] (`__bool__`).
    fn truthy(v: &Self::Value) -> Option<bool>;
    fn truthy_slow(&mut self, th: &mut Thread<Self>, v: Self::Value) -> Result<bool, Self::Value> {
        let _ = th;
        Ok(Self::truthy(&v).unwrap_or(true))
    }

    /// `#v` without calling back.
    #[inline]
    fn len_fast(&mut self, v: &Self::Value) -> Option<Self::Value> {
        let _ = v;
        None
    }
    fn len_slow(&mut self, th: &mut Thread<Self>, v: Self::Value) -> Result<Self::Value, Self::Value>;
    /// Concatenate the `n` values at slots `first..first + n` of the thread.
    fn concat(&mut self, th: &mut Thread<Self>, first: usize, n: usize) -> Result<Self::Value, Self::Value>;

    /// A collection point, after `Concat` and `NewClosure` have stored their result (so a
    /// collector the language runs here sees the overwritten register, as Lua's
    /// `luaC_checkGC` does). Must not touch the thread.
    #[inline(always)]
    fn gc_step(&mut self) {}

    /// A numeric `for` operand that is not a number, as the number the language converts it to
    /// (Lua and Luau read numeric strings); `None` raises [`VmError::ForLoop`].
    fn for_coerce(&mut self, v: &Self::Value) -> Option<f64> {
        let _ = v;
        None
    }

    // ---- tables -------------------------------------------------------------------------

    /// The commonest way of [`Lang::get_index_fast`], of a container that is no view, compiled into the
    /// op of the loop: it calls nothing.
    #[inline(always)]
    fn index_quick(&self, obj: &Self::Value, key: &Self::Value) -> Option<Self::Value> {
        let _ = (obj, key);
        None
    }
    /// The same for a container that is a view, with the kind of its elements (as in
    /// [`ElemClass::View`](super::jit::ElemClass::View)).
    #[inline(always)]
    fn view_quick(&self, obj: &Self::Value, key: &Self::Value) -> Option<(Self::Value, u8)> {
        let _ = (obj, key);
        None
    }
    #[inline]
    fn get_index_fast(&mut self, obj: &Self::Value, key: &Self::Value) -> Option<Self::Value> {
        let _ = (obj, key);
        None
    }
    fn get_index_slow(
        &mut self,
        th: &mut Thread<Self>,
        obj: Self::Value,
        key: Self::Value,
    ) -> Result<Self::Value, Self::Value>;
    /// Whether the store was done.
    #[inline]
    fn set_index_fast(&mut self, obj: &Self::Value, key: &Self::Value, val: &Self::Value) -> bool {
        let _ = (obj, key, val);
        false
    }
    fn set_index_slow(
        &mut self,
        th: &mut Thread<Self>,
        obj: Self::Value,
        key: Self::Value,
        val: Self::Value,
    ) -> Result<(), Self::Value>;

    /// The commonest way of [`Lang::set_index_fast`], as [`Lang::index_quick`] is of the read.
    #[inline(always)]
    fn set_index_quick(&self, obj: &Self::Value, key: &Self::Value, val: &Self::Value) -> bool {
        let _ = (obj, key, val);
        false
    }

    /// The commonest way of [`Lang::get_field_fast`], of a container that is no view, compiled into the
    /// op of the loop: it calls nothing.
    #[inline(always)]
    fn field_quick(obj: &Self::Value, name: &Self::Value, ic: &Cell<Self::Ic>) -> Option<Self::Value> {
        let _ = (obj, name, ic);
        None
    }
    /// The same of [`Lang::set_field_fast`].
    #[inline(always)]
    fn set_field_quick(obj: &Self::Value, name: &Self::Value, val: &Self::Value, ic: &Cell<Self::Ic>) -> bool {
        let _ = (obj, name, val, ic);
        false
    }
    /// The same of [`Lang::get_global_fast_in`].
    #[inline(always)]
    fn global_quick(cl: &Closure<Self>, name: &Self::Value, ic: &Cell<Self::Ic>) -> Option<Self::Value> {
        let _ = (cl, name, ic);
        None
    }
    /// `obj.name` with the site's IC (its first way; see [`IcSites::ways`](crate::exec::IcSites::ways)).
    #[inline]
    fn get_field_fast(&mut self, obj: &Self::Value, name: &Self::Value, ic: &Cell<Self::Ic>) -> Option<Self::Value> {
        let _ = (obj, name, ic);
        None
    }
    fn get_field_slow(
        &mut self,
        th: &mut Thread<Self>,
        obj: Self::Value,
        name: &Self::Value,
        ic: &Cell<Self::Ic>,
    ) -> Result<Self::Value, Self::Value>;
    #[inline]
    fn set_field_fast(&mut self, obj: &Self::Value, name: &Self::Value, val: &Self::Value, ic: &Cell<Self::Ic>) -> bool {
        let _ = (obj, name, val, ic);
        false
    }
    fn set_field_slow(
        &mut self,
        th: &mut Thread<Self>,
        obj: Self::Value,
        name: &Self::Value,
        val: Self::Value,
        ic: &Cell<Self::Ic>,
    ) -> Result<(), Self::Value>;
    /// [`Lang::set_field_slow`] of a store that defines the field (see `insn::DEFINES`), for a
    /// language in which that differs.
    fn define_field_slow(
        &mut self,
        th: &mut Thread<Self>,
        obj: Self::Value,
        name: &Self::Value,
        val: Self::Value,
        ic: &Cell<Self::Ic>,
    ) -> Result<(), Self::Value> {
        self.set_field_slow(th, obj, name, val, ic)
    }
    /// The method of an `obj:name(...)` call (Luau `NAMECALL`, Python `LOAD_METHOD`).
    #[inline]
    fn get_method_fast(&mut self, obj: &Self::Value, name: &Self::Value, ic: &Cell<Self::Ic>) -> Option<Self::Value> {
        self.get_field_fast(obj, name, ic)
    }
    fn get_method_slow(
        &mut self,
        th: &mut Thread<Self>,
        obj: Self::Value,
        name: &Self::Value,
        ic: &Cell<Self::Ic>,
    ) -> Result<Self::Value, Self::Value> {
        self.get_field_slow(th, obj, name, ic)
    }
    /// The pair a `Method` instruction stores in `R(a)` and `R(a + 1)`; by default the method and
    /// the receiver. A language whose lookup can find a plain attribute instead (Python's
    /// method form of `LOAD_ATTR`) returns its own pair, such as a marker that its
    /// [`Lang::call_other`] drops before calling the attribute in `R(a + 1)`.
    #[inline]
    fn method_pair_fast(
        &mut self,
        obj: &Self::Value,
        name: &Self::Value,
        ic: &Cell<Self::Ic>,
    ) -> Option<(Self::Value, Self::Value)> {
        self.get_method_fast(obj, name, ic).map(|m| (m, obj.clone()))
    }
    /// [`Lang::method_pair_fast`] of `obj` straight into the registers `to` and the one after it: whether
    /// there is one, nothing changed otherwise.
    ///
    /// # Safety
    /// Both registers are valid. `obj` can be one of them.
    #[inline(always)]
    unsafe fn method_into(&mut self, obj: *const Self::Value, name: &Self::Value, ic: &Cell<Self::Ic>, to: *mut Self::Value) -> bool {
        let pair = self.method_pair_fast(&*obj, name, ic);
        let Some((m, recv)) = &pair else { return false };
        super::step::put_from::<Self>(to.add(1), recv);
        super::step::put_from::<Self>(to, m);
        std::mem::forget(pair);
        true
    }
    fn method_pair_slow(
        &mut self,
        th: &mut Thread<Self>,
        obj: Self::Value,
        name: &Self::Value,
        ic: &Cell<Self::Ic>,
    ) -> Result<(Self::Value, Self::Value), Self::Value> {
        let recv = obj.clone();
        self.get_method_slow(th, obj, name, ic).map(|m| (m, recv))
    }
    #[inline]
    fn get_global_fast(&mut self, name: &Self::Value, ic: &Cell<Self::Ic>) -> Option<Self::Value> {
        let _ = (name, ic);
        None
    }
    fn get_global_slow(
        &mut self,
        th: &mut Thread<Self>,
        name: &Self::Value,
        ic: &Cell<Self::Ic>,
    ) -> Result<Self::Value, Self::Value>;
    #[inline]
    fn set_global_fast(&mut self, name: &Self::Value, val: &Self::Value, ic: &Cell<Self::Ic>) -> bool {
        let _ = (name, val, ic);
        false
    }
    fn set_global_slow(
        &mut self,
        th: &mut Thread<Self>,
        name: &Self::Value,
        val: Self::Value,
        ic: &Cell<Self::Ic>,
    ) -> Result<(), Self::Value>;

    /// `GetGlobal` run by closure `cl`, for languages whose globals depend on the function
    /// (Luau `getfenv` / `setfenv`). Defaults to [`Lang::get_global_fast`].
    #[inline(always)]
    fn get_global_fast_in(&mut self, cl: &Closure<Self>, name: &Self::Value, ic: &Cell<Self::Ic>) -> Option<Self::Value> {
        let _ = cl;
        self.get_global_fast(name, ic)
    }
    /// [`Lang::get_global_slow`] run by closure `cl`.
    fn get_global_slow_in(
        &mut self,
        th: &mut Thread<Self>,
        cl: &Closure<Self>,
        name: &Self::Value,
        ic: &Cell<Self::Ic>,
    ) -> Result<Self::Value, Self::Value> {
        let _ = cl;
        self.get_global_slow(th, name, ic)
    }
    /// `SetGlobal` run by closure `cl`. Defaults to [`Lang::set_global_fast`].
    #[inline(always)]
    fn set_global_fast_in(&mut self, cl: &Closure<Self>, name: &Self::Value, val: &Self::Value, ic: &Cell<Self::Ic>) -> bool {
        let _ = cl;
        self.set_global_fast(name, val, ic)
    }
    /// [`Lang::set_global_slow`] run by closure `cl`.
    fn set_global_slow_in(
        &mut self,
        th: &mut Thread<Self>,
        cl: &Closure<Self>,
        name: &Self::Value,
        val: Self::Value,
        ic: &Cell<Self::Ic>,
    ) -> Result<(), Self::Value> {
        let _ = cl;
        self.set_global_slow(th, name, val, ic)
    }

    // ---- cells and closures -------------------------------------------------------------

    fn new_cell(&mut self, v: Self::Value) -> Self::Value;
    fn cell_get(cell: &Self::Value) -> Self::Value;
    /// The common way of [`Lang::cell_get`], compiled into the op of the loop: it calls nothing.
    #[inline(always)]
    fn cell_quick(cell: &Self::Value) -> Option<Self::Value> {
        let _ = cell;
        None
    }
    fn cell_set(cell: &Self::Value, v: Self::Value);
    fn new_closure(&mut self, c: Closure<Self>) -> Self::Value;
    /// `NewClosure` run by closure `parent` (a language whose functions inherit state from their
    /// creator, such as Luau's environment). Defaults to [`Lang::new_closure`].
    #[inline(always)]
    fn new_closure_in(&mut self, parent: &Closure<Self>, c: Closure<Self>) -> Self::Value {
        let _ = parent;
        self.new_closure(c)
    }
    /// [`Lang::new_closure_in`] of a closure of `proto` that captures the values of `captured`, for a
    /// language that has its functions and what they captured in one allocation. `captured` only copies
    /// values.
    #[inline(always)]
    fn new_closure_with(
        &mut self,
        parent: &Closure<Self>,
        proto: &Rc<Proto<Self>>,
        captured: impl ExactSizeIterator<Item: Captured<Self>> + Clone,
    ) -> Self::Value {
        self.new_closure_in(parent, Closure::over(proto.clone(), captured.map(Captured::take).collect()))
    }
    /// [`Lang::new_closure_with`] for the function `maker`, whether or not that runs now.
    fn new_closure_by(
        &mut self,
        maker: &Self::Value,
        proto: &Rc<Proto<Self>>,
        captured: impl ExactSizeIterator<Item: Captured<Self>> + Clone,
    ) -> Self::Value {
        match Self::callee(maker) {
            Callee::Closure(parent) => {
                let parent: *const Closure<Self> = parent;
                // SAFETY: `maker` keeps it.
                self.new_closure_with(unsafe { &*parent }, proto, captured)
            }
            _ => self.new_closure(Closure::over(proto.clone(), captured.map(Captured::take).collect())),
        }
    }

    // ---- calls --------------------------------------------------------------------------

    /// What kind of function `v` is. The closure must live in a heap object `v` keeps alive (the
    /// loop holds the reference while the value sits in a stack slot that may move).
    fn callee(v: &Self::Value) -> Callee<'_, Self>;
    /// Allow a single-result interpreter call to return directly, for
    /// example through a [`super::NumericLeaf`]. A hit must account for
    /// language entry checks and accept the VM consuming the arguments
    /// and receiver. Return the number of entries consumed, including
    /// the first, without exceeding either bound of the supplied budget.
    /// The interpreter may bypass this hook when the prototype has a
    /// cached negative numeric plan. A miss must leave all state unchanged.
    /// This hook cannot re-enter the VM, collect, run user code or relocate the stack.
    const DIRECT_LEAVES: bool = false;

    #[inline]
    fn direct_leaf(
        &mut self,
        closure: &Closure<Self>,
        callee: &Self::Value,
        args: &[Self::Value],
        budget: super::CallBudget,
    ) -> Option<(Self::Value, u32)> {
        let _ = (closure, callee, args, budget);
        None
    }

    /// Call the native at `call.func`: read the arguments with [`Thread::args`], push the
    /// results with [`Thread::push`].
    fn call_native(&mut self, th: &mut Thread<Self>, call: NativeCall) -> Result<NativeRet, Self::Value>;
    /// [`Lang::call_other`] of a native that a call site is known to call and that has no quicker way
    /// ([`Lang::native_leaf`], [`Lang::math_call`], [`Lang::passes_call`]). `None`, nothing having happened:
    /// call it the ordinary way.
    #[cfg(feature = "jit")]
    #[inline(always)]
    fn call_known(&mut self, _: &mut Thread<Self>, _: NativeCall) -> Option<Result<Self::Value, Self::Value>> {
        None
    }

    /// [`Lang::call_known`] on the words `given` of the native, its receiver and its arguments, of which there are
    /// at most [`MOST_WORDS`](super::jit::MOST_WORDS). They stay the caller's. What it gives is a word with a
    /// reference of its own.
    ///
    /// # Safety
    /// They are words of live values, in the encoding of [`Lang::JIT_FIELD`].
    #[cfg(feature = "jit")]
    #[inline(always)]
    unsafe fn call_known_words(&mut self, _: &mut Thread<Self>, _given: &[u64]) -> Option<Result<u64, Self::Value>> {
        None
    }

    /// Call a value of kind [`Callee::Other`] (`__call`, `__call__`); the default throws
    /// [`VmError::NotCallable`].
    fn call_other(&mut self, th: &mut Thread<Self>, call: NativeCall) -> Result<CallOther, Self::Value> {
        let f = th.slot(call.func).clone();
        Err(self.vm_error(VmError::NotCallable(&f)))
    }

    /// How `f`, a value of kind [`Callee::Other`], passes a call of it on, if it does. The answer depends
    /// only on `f`. Such a call is made as the one it stands for, without [`Lang::call_other`], unless its
    /// values do not allow that.
    #[inline]
    fn passes_call(&self, f: &Self::Value) -> Option<PassedCall> {
        let _ = f;
        None
    }
    /// For an `f` that passes calls on as [`PassedArgs::Held`]: add what it calls, the receiver of that and
    /// its first arguments to `to`. `f` always has the same ones.
    fn held_call(&self, f: &Self::Value, to: &mut Vec<Self::Value>) {
        let _ = (f, to);
    }
    /// Whether a passed call of `f`, of kind [`Callee::Other`], is made as any other call of it.
    fn takes_passed(&self, f: &Self::Value) -> bool {
        let _ = f;
        false
    }
    /// The next call is one of `callee` that fills the object `receiver` for `target`
    /// ([`PassedCall::fills`]): whether it is made as any other. Nothing changed if not.
    fn passes_fill(&mut self, callee: &Self::Value, receiver: &Self::Value, target: &Self::Value) -> bool {
        let _ = (callee, receiver, target);
        false
    }
    /// Add the elements of `list` to `to` for a [`PassedArgs::List`], where reading them runs no code:
    /// whether it does.
    fn passed_list(&self, list: &Self::Value, optional: bool, to: &mut Vec<Self::Value>) -> bool {
        let _ = (list, optional, to);
        false
    }

    /// Write the code of `f`, a [`Callee::Shell`], which something calls. An error is thrown at the call.
    fn write_callee(&mut self, f: &Self::Value) -> Result<(), Self::Value> {
        let _ = f;
        Ok(())
    }

    /// The language keeps state per frame ([`Lang::frame_enter`] / [`Lang::frame_leave`]: a
    /// receiver, an activation environment, the engine's own call bookkeeping).
    const FRAME_HOOKS: bool = false;
    /// A frame was pushed for a call of a closure (only with [`Lang::FRAME_HOOKS`]), before
    /// its first instruction runs. The hook may write the frame's registers
    /// ([`Thread::window_mut`]). On an error the frame is popped without
    /// [`Lang::frame_leave`] and the error is thrown at the call.
    fn frame_enter(&mut self, th: &mut Thread<Self>, at: FrameEntry) -> Result<(), Self::Value> {
        let _ = (th, at);
        Ok(())
    }
    /// How many calls in tail position ([marked](super::op::Op::Return)) may wait for each other. Up to
    /// there such a call is one like any other, for native code too; the next one replaces its frame
    /// and those that only wait for it, so that a chain of them takes a bounded stack. 0: the marks
    /// mean nothing.
    const TAIL_NEST: u32 = 0;
    /// How many of [`Lang::TAIL_NEST`] the first frame of a thread starts with: more than none
    /// leaves less room to a thread that may not get deep.
    fn tail_start(&self) -> u32 {
        0
    }
    /// Whether a call in tail position may replace the innermost frame now (only with
    /// [`Lang::TAIL_NEST`]).
    fn tail_call_ok(&mut self, th: &Thread<Self>) -> bool {
        let _ = th;
        true
    }
    /// Whether a call of `callee`, which is no closure ([`Lang::callee`]), in tail position of the
    /// bottom frame of a thread is left to whoever runs the thread (only with [`Lang::TAIL_NEST`]).
    fn tail_leaves(&self, callee: &Self::Value) -> bool {
        let _ = callee;
        false
    }
    /// Leave it, as [`Lang::tail_leaves`] says: `func` is the slot of the callee, `nargs` arguments
    /// follow it. The frame returns nothing.
    fn tail_leave(&mut self, th: &mut Thread<Self>, func: usize, nargs: usize) {
        let _ = (th, func, nargs);
    }
    /// [`Lang::frame_enter`] of a frame that a call in tail position pushed in place of the innermost
    /// one (only with [`Lang::FRAME_HOOKS`]). The replaced frame is already off the thread and gets no
    /// [`Lang::frame_leave`]: the language drops its state for it here, once the new frame's is
    /// in place. On an error the replaced frame comes back and its state must still be there.
    fn frame_tail(&mut self, th: &mut Thread<Self>, at: FrameEntry) -> Result<(), Self::Value> {
        self.frame_enter(th, at)
    }
    /// The frame below the innermost one only waits for it to return and is dropped without
    /// [`Lang::frame_leave`] (only with [`Lang::FRAME_HOOKS`]): the language lets the innermost frame
    /// return in its place. False, with nothing changed, when that frame has to stay.
    fn frame_drop(&mut self) -> bool {
        true
    }
    /// All of [`Lang::frame_enter`] for a frame that is about to be pushed for a call of `c`, held by
    /// `callee`: its register 0 is at `regs`, with `nargs` arguments from there on. `caller` is the
    /// function whose instruction makes the call and where that ends; none when native code does. False, with nothing changed, where the call is not of the common
    /// kind. It runs no code of the language and moves no registers.
    ///
    /// # Safety
    /// The registers of the frame are in the stack.
    #[inline(always)]
    unsafe fn frame_enter_quick(
        &mut self,
        c: &Closure<Self>,
        callee: &Self::Value,
        regs: *mut Self::Value,
        nargs: usize,
        caller: Option<(&Proto<Self>, usize)>,
    ) -> bool {
        let _ = (c, callee, regs, nargs, caller);
        false
    }
    /// All of [`Lang::frame_leave`] for the innermost frame, whose register 0 is at `regs`, returning the
    /// value at `ret` (null: none). False, with nothing changed, where the return is not of the common
    /// kind.
    ///
    /// # Safety
    /// As for [`Lang::frame_enter_quick`].
    #[inline(always)]
    unsafe fn frame_leave_quick(&mut self, regs: *mut Self::Value, ret: *mut Self::Value) -> bool {
        let _ = (regs, ret);
        false
    }
    /// The innermost frame is about to be popped (only with [`Lang::FRAME_HOOKS`]): it
    /// returns the `n` values at slot `src` (`ret`, which the hook may rewrite in place), or it
    /// is unwound (`None`).
    fn frame_leave(&mut self, th: &mut Thread<Self>, ret: Option<(usize, usize)>) {
        let _ = (th, ret);
    }
    /// A fixed-argument tail call retained an extra owner below the callee.
    /// On successful return a language may keep any roots needed by a
    /// borrowed result. The owner itself is dropped with the callee's slots.
    fn tail_return(&mut self, _p: &Proto<Self>, _owner: &Self::Value) {}

    /// The language observes frames left by an exception ([`Lang::frame_unwind`]): tracers'
    /// "return on unwind" events, debuggers' exception stops.
    const UNWIND_HOOK: bool = false;
    /// The innermost frame is about to be popped by the throw of `exc` (only with
    /// [`Lang::UNWIND_HOOK`]); its registers are still intact.
    fn frame_unwind(&mut self, th: &mut Thread<Self>, exc: &Self::Value) {
        let _ = (th, exc);
    }
    /// Calls of bytecode functions may need their arguments bound ([`Lang::bind_args`]).
    const BIND_ARGS: bool = false;
    /// Bind the `call.nargs` arguments of a call of closure `c` (at slots `call.first()..`, the
    /// top just past them) to exactly `c.proto.nparams` parameter values in the same slots:
    /// defaults, packed rest arguments, arity errors (Python). Only called with
    /// [`Lang::BIND_ARGS`], when the prototype asks for it ([`Proto::bind`]) or the argument
    /// count is not `nparams`; the frame is not pushed yet.
    fn bind_args(&mut self, th: &mut Thread<Self>, c: &Closure<Self>, call: NativeCall) -> Result<(), Self::Value> {
        let _ = (th, c, call);
        Ok(())
    }
    /// Callees may fill missing positional parameters from defaults the function value carries
    /// ([`Lang::fill_defaults`]).
    const DEFAULTS: bool = false;
    /// A fast hook (no code runs) for a call of function value `f` passing fewer arguments than
    /// the parameters of a prototype without [`Proto::bind`]: write the values of the missing
    /// parameters to `params` (the slots after the arguments, holding the empty value) and
    /// return `true`, or return `false` having written nothing ([`Lang::bind_args`] runs). Only
    /// called with [`Lang::DEFAULTS`]; the interpreter and native code's direct calls use it.
    #[inline(always)]
    fn fill_defaults(f: &Self::Value, params: &mut [Self::Value]) -> bool {
        let _ = (f, params);
        false
    }

    // ---- generic for --------------------------------------------------------------------

    /// The generic `for` prologue on slots `a..a + 3` (Python: `iter()`, Luau: `__iter` and
    /// table iteration).
    fn iter_prep(&mut self, th: &mut Thread<Self>, a: usize) -> Result<(), Self::Value> {
        let _ = (th, a);
        Ok(())
    }
    /// One iteration step writing slots `a + 3..a + 3 + nvars`, or [`IterStep::Call`].
    #[inline]
    fn iter_next(&mut self, th: &mut Thread<Self>, a: usize, nvars: usize) -> Result<IterStep, Self::Value> {
        let _ = (th, a, nvars);
        Ok(IterStep::Call)
    }
    /// The commonest ways of [`Lang::iter_next`], on the registers `r` of the loop, which call no script
    /// and cannot fail: whether there was a step. `None`, with nothing changed, for another one.
    ///
    /// # Safety
    /// `r` is good for the three slots of the loop and its `nvars` variables.
    #[inline(always)]
    unsafe fn iter_quick(&mut self, r: *mut Self::Value, nvars: usize) -> Option<bool> {
        let _ = (r, nvars);
        None
    }

    /// [`Op::IterNext`] without guest code: the next value of `iterator` (`Some(None)` once it is
    /// done), or `None` for [`Lang::next_value`]. `position` is the index of the next element when
    /// `iterator` is a sequence stepped by index.
    #[inline(always)]
    fn next_value_fast(&mut self, iterator: &Self::Value, position: &mut Self::Value) -> Option<Option<Self::Value>> {
        let _ = (iterator, position);
        None
    }
    /// [`Lang::next_value_fast`] for the words of an iterator and its position, which something else keeps: the
    /// words of the next value and of the position then, each with a reference of its own.
    ///
    /// # Safety
    /// They are such words.
    #[cfg(feature = "jit")]
    unsafe fn next_words(&mut self, iterator: u64, position: u64) -> Option<(Option<u64>, u64)> {
        let _ = (iterator, position);
        None
    }
    /// Whether the loop itself asks the iterator with `position` for its next value: [`Op::IterNext`] then
    /// gives nil for whether there is one.
    #[inline(always)]
    fn asks(position: &Self::Value) -> bool {
        let _ = position;
        false
    }
    /// A step that must enter the language, for example to resume a suspended body.
    /// True implies that both the call-free step and `asks` would decline.
    #[cfg(feature = "jit")]
    fn resumes_body(_position: &Self::Value) -> bool { false }
    /// An ordinary call creates a private suspended frame. The adapter supplies the
    /// guards on starting iteration and the method the loop saves at that point.
    #[cfg(feature = "jit")]
    fn jit_suspension(&self, _p: &Proto<Self>) -> Option<(super::jit::Suspension, Self::Value)> { None }
    /// While rebuilding a suspended call, take the instruction after the yield
    /// (zero for a fresh call) and the register image of its one handler-free frame.
    #[cfg(feature = "jit")]
    fn take_parked(&mut self) -> Option<(usize, Vec<Self::Value>)> { None }
    /// [`Op::IterNext`]: the next value of the iterator that the language put in slots `at` and
    /// `at + 1` for a loop over values, `None` once it is done.
    fn next_value(&mut self, th: &mut Thread<Self>, at: usize) -> Result<Option<Self::Value>, Self::Value> {
        let _ = (th, at);
        Err(self.vm_error(VmError::BadOp(super::op::Op::IterNext as u8)))
    }

    // ---- extension ops ------------------------------------------------------------------

    /// Words of the extension instruction whose first word is `word` (for the decoder).
    fn ext_len(op: u8, word: u32) -> usize {
        let _ = (op, word);
        1
    }
    /// The registers extension instruction `insn` uses, for constant folding
    /// ([`Builder::fold`](super::Builder::fold)): only those from [`Fold::temps`](super::Fold::temps)
    /// on matter. `None` when it may use any of them, or continue anywhere but at the next
    /// instruction and [`Lang::ext_target_aux`].
    fn fold_uses(insn: &Insn) -> Option<FoldUses> {
        let _ = insn;
        None
    }
    /// Whether extension instruction `insn` replaces `R(reg)` on every
    /// non-throwing continuation. A possible write in [`Lang::fold_uses`]
    /// alone is insufficient. Reads and exceptional edges are checked
    /// separately. Return false for partial, conditional or unknown writes.
    fn fold_ext_defines(insn: &Insn, reg: usize) -> bool {
        let _ = (insn, reg);
        false
    }
    /// The value extension instruction `insn` leaves in `R(A)` when that is all it does and the
    /// registers it reads ([`Lang::fold_uses`], known through `reg`) hold constants.
    fn fold_ext<'a>(insn: &Insn, reg: &dyn Fn(usize) -> Option<&'a Self::Value>) -> Option<Self::Value> {
        let _ = (insn, reg);
        None
    }
    /// Does this extension always fall through without effects immediately after
    /// `prev`? The preceding core instruction has a temporary in A. The language
    /// must check that it defines the operand in question. `known` is the current
    /// constant in that register, if any. This is never asked at a branch target.
    fn fold_ext_idle(insn: &Insn, prev: &Insn, known: Option<&Self::Value>) -> bool {
        let _ = (insn, prev, known);
        false
    }
    /// Folding moved the instructions of the prototype being built: correct the pcs in `data`.
    fn fold_moved(data: &mut Self::ProtoData, moved: &Moved) {
        let _ = (data, moved);
    }
    /// The auxiliary word (1 or 2) of extension instruction `insn` that holds an absolute pc it
    /// may continue at (`ExtFlow::Jump`), for [`instrument`](super::instrument) to relocate.
    fn ext_target_aux(insn: &Insn) -> Option<usize> {
        let _ = insn;
        None
    }
    /// The language's one-word trap instruction (an extension op whose [`Lang::ext`] arm calls
    /// [`debug::trap_op`](super::debug::trap_op)): debugging twins carry it before line starts.
    /// `None`: no stepping or tracing (breakpoints and inspection still work).
    const DEBUG_TRAP: Option<u32> = None;
    /// The language data of a debugging twin of `p` (only with [`Lang::DEBUG_TRAP`]); `map` takes
    /// `p`'s pcs to the twin's (see [`instrument`](super::instrument::instrument)).
    fn twin_data(p: &Proto<Self>, map: &[usize]) -> Self::ProtoData {
        let _ = (p, map);
        unreachable!("twin_data without DEBUG_TRAP")
    }
    /// More instructions of `p` to trap in its debugging twin, besides line starts and returns
    /// (a language's own tracer reporting per-instruction events).
    fn debug_trap_at(p: &Proto<Self>, pc: usize) -> bool {
        let _ = (p, pc);
        false
    }
    /// Where the language keeps its debugger (see [`debug`](super::debug)); `None`: never debugged.
    #[inline(always)]
    fn debug_slot(&mut self) -> Option<&mut super::debug::DebugSlot<Self>> {
        None
    }
    /// A value as the language displays it to a debugger.
    fn debug_repr(&mut self, v: &Self::Value) -> String {
        let _ = v;
        String::from("?")
    }
    /// The children of a value a debugger's variables view expands (fields, elements).
    fn debug_children(&mut self, v: &Self::Value) -> Vec<(String, Self::Value)> {
        let _ = v;
        Vec::new()
    }
    /// Run an extension instruction.
    fn ext(&mut self, th: &mut Thread<Self>, cx: ExtCtx<'_, Self>) -> Result<ExtFlow<Self::Value>, Self::Value> {
        let _ = th;
        Err(self.vm_error(VmError::BadOp(cx.insn.opcode())))
    }

    // ---- errors -------------------------------------------------------------------------

    fn vm_error(&mut self, e: VmError<'_, Self::Value>) -> Self::Value;
    /// A thrown value passes a frame: once where it was raised, then once per caller frame it
    /// propagates into (attach a position, extend a traceback).
    #[inline]
    fn throw_at(&mut self, exc: &mut Self::Value, at: Site<'_, Self>) {
        let _ = (exc, at);
    }
    /// The debugger's exception event for a throw raised by an instruction: `Some(uncaught)`
    /// reports it (the default asks whether any handler is active), `None` stays silent (a
    /// language that continues an unwind it already reported).
    fn throw_event(&mut self, th: &Thread<Self>, exc: &Self::Value) -> Option<bool> {
        let _ = exc;
        Some(th.catcher().is_none())
    }
    /// Whether handlers may catch `exc` (an engine termination may not).
    #[inline]
    fn catchable(&self, exc: &Self::Value) -> bool {
        let _ = exc;
        true
    }
    /// Whether the handler at `pc` of `p` lets `exc` by: what a suspended function is closed with
    /// only reaches the handlers whose code runs in any case.
    #[inline]
    fn passes_handler(exc: &Self::Value, p: &Proto<Self>, pc: usize) -> bool {
        let _ = (exc, p, pc);
        false
    }

    /// Tear down what the word `w` refers to, whose count just reached zero. `false`, with nothing done, for
    /// what is to be released as usual, by a handle that counts.
    ///
    /// # Safety
    /// `w` is a word of a field, and what it refers to is there.
    #[inline(always)]
    unsafe fn let_die(w: u64) -> bool {
        let _ = w;
        false
    }

    /// The interpreter offers extension instructions to [`Lang::ext_fast_for`] first.
    const EXT_FAST: bool = false;
    /// Run extension instruction `insn` on the frame's registers without the frame bookkeeping
    /// `Lang::ext` gets: `true` when it did the op (writing only registers, continuing at the
    /// next instruction), `false` to decline having changed nothing (`Lang::ext` runs).
    ///
    /// # Safety
    /// `regs` is the frame's register 0 and `consts` its prototype's constants; the operands
    /// of `insn` index them in bounds only as far as the language's own encoding guarantees.
    #[inline(always)]
    unsafe fn ext_fast(insn: &Insn, regs: *mut Self::Value, consts: *const Self::Value) -> bool {
        let _ = (insn, regs, consts);
        false
    }

    /// Like [`Lang::ext_fast`], with access to runtime state such as a virtual
    /// dispatch cache. A hit may also update runtime-owned storage through
    /// interior mutability. A miss must leave registers and storage unchanged.
    ///
    /// # Safety
    /// The register and constant bounds are the same as for [`Lang::ext_fast`].
    /// Do not reenter the VM or move the stack while the raw registers are live.
    #[inline(always)]
    unsafe fn ext_fast_for(&self, insn: &Insn, regs: *mut Self::Value, consts: *const Self::Value) -> bool {
        Self::ext_fast(insn, regs, consts)
    }

    /// The interpreter offers extension instructions to [`Lang::ext_leaf`] after the fast hooks
    /// above and before [`Lang::ext`].
    const EXT_LEAF: bool = false;
    /// Run extension instruction `insn` (at `pc` of the function `cl`) when that needs no frame bookkeeping:
    /// `true` when it did the op and continues at the next instruction, `false` to decline having
    /// changed nothing (`Lang::ext` runs). It may write registers and language state, but never
    /// throws, runs guest code, moves the stack or suspends.
    ///
    /// # Safety
    /// `regs` is the innermost frame's register 0; the operands of `insn` index it in bounds
    /// only as far as the language's own encoding guarantees.
    #[inline(always)]
    unsafe fn ext_leaf(&mut self, cl: &Closure<Self>, pc: usize, insn: &Insn, regs: *mut Self::Value) -> bool {
        let _ = (cl, pc, insn, regs);
        false
    }

    /// A non-reentrant extension needing mutable language state, e.g. a
    /// thread-local temporary arena. Called on a fast-path miss before the
    /// interpreter or JIT saves the frame for a full extension call.
    ///
    /// # Safety
    /// Same register contract as [`Lang::ext_fast`]. The thread key is
    /// opaque. Do not follow it, reenter the VM, or relocate the stack.
    /// On decline, leave the language state and frame unchanged.
    #[inline(always)]
    unsafe fn ext_fast_state(&mut self, _thread_key: usize, _insn: &Insn, _regs: *mut Self::Value) -> bool {
        false
    }

    /// Frames of some prototypes catch every exception their own handlers leave
    /// ([`Lang::frame_catch`]), with no `PushHandler` run at each entry.
    const FRAME_CATCH: bool = false;
    /// The catch of a frame of `p` that has no handler left (only with [`Lang::FRAME_CATCH`]):
    /// `(catch pc, register)` continues the frame at the pc with the exception in the register,
    /// as a `PushHandler` at entry would; `None` lets the exception leave the frame.
    fn frame_catch(p: &Proto<Self>) -> Option<(usize, u8)> {
        let _ = p;
        None
    }

    // ---- tiering ------------------------------------------------------------------------

    /// Hot prototypes run the functions they call in place ([`Lang::can_inline`] says which).
    const INLINE_CALLS: bool = false;
    /// Whether `callee`'s code may run in its caller's frame: nothing the language does looks
    /// for that frame. Throws still report it ([`Proto::inlined`]).
    fn can_inline(&self, callee: &Proto<Self>) -> bool {
        let _ = callee;
        false
    }
    /// The register operands of extension instruction `insn`; `None` when it uses registers
    /// beyond them or belongs to its own frame.
    fn ext_operands(insn: &Insn) -> Option<[Operand; 3]> {
        let _ = insn;
        None
    }
    /// What extension instruction `insn` of `p` writes to its `A` from now on, when that can no longer
    /// change and the instruction does nothing else: a hot prototype loads it as a constant.
    fn fixed_result(&self, p: &Proto<Self>, insn: &Insn) -> Option<Self::Value> {
        let _ = (p, insn);
        None
    }
    /// What extension instruction `insn` does with the storage of its frame.
    fn storage(&self, insn: &Insn) -> Option<Storage> {
        let _ = insn;
        None
    }
    /// Instead of `open` ([`Storage::Open`]): put the address of byte `at` of the block at
    /// `R(anchor)` in `R(a)`, then clear the bytes there as `open` would have, releasing the
    /// references they hold.
    fn open_part(&self, open: &Insn, a: u8, anchor: u8, at: u32) -> [Insn; 2] {
        let _ = (open, a, anchor, at);
        unreachable!("open_part without storage")
    }
    /// A block of `bytes` with those of the `Open` instructions at their offsets in it.
    fn grown_block(&mut self, bytes: u32, parts: &[(u32, Insn)]) -> u32 {
        let _ = (bytes, parts);
        unreachable!("grown_block without storage")
    }
    /// `insn`, which opens or closes a block, for a block [`Lang::grown_block`] made.
    fn with_block(&self, insn: &Insn, block: u32) -> Insn {
        let _ = (insn, block);
        unreachable!("with_block without storage")
    }
    /// Whether extension instruction `insn` only finds the function to call for the receiver in
    /// `R(B)`, writing it to its `A`.
    fn finds_callee(insn: &Insn) -> bool {
        let _ = insn;
        false
    }
    /// The class of `v` for [`Lang::callee_for`], never 0; `usize::MAX` when it has none.
    fn receiver_class(v: &Self::Value) -> usize {
        let _ = v;
        usize::MAX
    }
    /// The function that `insn` ([`Lang::finds_callee`]) finds for every receiver of `class`, and
    /// an instruction that writes to `R(A)` whether `R(B)` is of that class (the caller fills in
    /// the registers).
    fn callee_for(&self, insn: &Insn, class: usize) -> Option<(Self::Value, Insn)> {
        let _ = (insn, class);
        None
    }
    /// The language data of `p` for a version with its instructions moved: `map[old] = new` for
    /// every instruction start, `map[p.code.len()]` the new length. `None` keeps `p` as it is.
    fn moved_data(&self, p: &Proto<Self>, map: &[usize]) -> Option<Self::ProtoData> {
        let _ = (p, map);
        None
    }
    /// Calls of function value `f` run `better` from now on.
    fn set_better(&mut self, f: &Self::Value, better: Closure<Self>) {
        let _ = (f, better);
    }

    /// A prototype's entry counter asks for a look ([`TierCounters::entry_due`](crate::exec::tier::TierCounters::entry_due)).
    fn hot_entry(&mut self, proto: &Proto<Self>) {
        let _ = proto;
    }
    /// A loop backedge counter asks for a look; `pc` is the loop head.
    fn hot_backedge(&mut self, proto: &Proto<Self>, pc: usize) {
        let _ = (proto, pc);
    }

    /// The language polls at loop backedges ([`Lang::safepoint`]): periodically, in the
    /// interpreter and in native code.
    const SAFEPOINTS: bool = false;
    /// A coroutine can give control back to its scheduler at a safepoint,
    /// without consuming or producing a bytecode value. Languages that
    /// don't schedule threads pay no per-call dispatch cost.
    const YIELD_AT_POLL: bool = false;
    /// What a function called by a coroutine runs may suspend it: native code makes no such call on
    /// the native stack.
    const YIELD_ANYWHERE: bool = true;
    /// The function that the hook for the instruction `of` called with
    /// [`call_operator`](super::call_operator) returned `given`, long after the hook had to give up as the
    /// thread was suspended in there: the value that the hook would have given, for a comparison any that is as
    /// true. What the instruction does with it is not of the language, except that an extension op
    /// and the generic `for` prologue write their registers here. Only with [`Lang::YIELD_AT_POLL`].
    fn finish_operator(&mut self, th: &mut Thread<Self>, of: super::Operator<'_, Self>, given: Vec<Self::Value>) -> Result<Self::Value, Self::Value> {
        let _ = (th, of);
        Ok(given.into_iter().next().unwrap_or_default())
    }
    /// The function that a native called with [`in_operator`](super::in_operator) returned `given`, long after
    /// the native had to give up: go on with what it left in slot `func` ([`Thread::native_left`]), and push
    /// its results. Returns how many. Only with [`Lang::YIELD_AT_POLL`].
    fn finish_native(&mut self, th: &mut Thread<Self>, func: usize, given: Vec<Self::Value>) -> Result<usize, Self::Value> {
        let _ = (th, func, given);
        unreachable!("no native goes on after a call")
    }
    /// A loop backedge whose tier counter is due (about every thousand turns of a loop the
    /// interpreter runs, every `SAFEPOINT_BUDGET` turns of a native loop) with
    /// [`Lang::SAFEPOINTS`], or any backedge while `attn::POLL` is raised in
    /// [`Thread::attention`] (consumed before the call): collect, poll interrupts. The frame's
    /// pc is the loop header, native code has written its registers back, and everything above
    /// the frame is free.
    fn safepoint(&mut self, th: &mut Thread<Self>) -> Result<(), Self::Value> {
        let _ = th;
        Ok(())
    }

    /// How much scripts may run before the host wants the turn back, if it said so: every poll
    /// ([`Lang::SAFEPOINTS`]) charges what ran. Native code that was compiled before there was one
    /// only counts calls and the loops that poll.
    fn tick_budget(&self) -> Option<&lumen_common::limits::TickBudget> {
        None
    }

    /// Where finished threads give their buffers back.
    fn frame_pool(&mut self) -> Option<&mut crate::exec::FramePool<Self::Value>> {
        None
    }

    // ---- JIT ----------------------------------------------------------------------------

    /// How the shared JIT front end reads this language's values (see [`JitSpec`]); `None`
    /// keeps every prototype interpreted (the tier hooks still run).
    #[cfg(feature = "jit")]
    const JIT: Option<JitSpec> = None;
    /// An otherwise unguarded argument can be supplied as a number by a
    /// standalone C caller. Leave this off when a missing guard could mean
    /// a statically typed reference, pointer or other non-numeric parameter.
    const DYNAMIC_NUMBER_PARAMS: bool = false;

    /// A finite, nonzero F64 constant divisor removes the only extra
    /// language check on binary64 division. Dynamic divisors still require
    /// the language's exception path.
    const CONSTANT_FLOAT_DIVISION: bool = false;

    /// Equality tests native code decides inline (see [`EqSpec`]); `None` leaves every test of
    /// values that are not both numbers to the helper.
    #[cfg(feature = "jit")]
    const JIT_EQ: Option<EqSpec> = None;
    /// The tag of the language's 32-bit integers, if it has one besides `JitSpec::int_tag`:
    /// values of it are trivial, with an `i32` at the payload offset (the other payload bytes
    /// mean nothing); `Lang::truthy` of one is whether it is nonzero, and `Lang::compare_fast`
    /// of two compares them as signed integers. Native code then tests and compares such boxed
    /// values inline, converts them in `ExtJit::ToNum`, and runs `ExtJit::I32`.
    #[cfg(feature = "jit")]
    const JIT_I32: Option<u8> = None;
    /// Trivial single-precision values with an f32 at the shared payload
    /// offset. Other payload bytes have no meaning.
    #[cfg(feature = "jit")]
    const JIT_F32: Option<u8> = None;
    /// Only the instruction itself writes to the registers of a frame while native code runs it,
    /// and only those it names as written: native code keeps what it learned about the others.
    #[cfg(feature = "jit")]
    const JIT_FACTS: bool = false;
    /// Follow fixed-arity closure tail transfers in native code with the
    /// interpreter's frame replacement and entry polls. Frame hooks and
    /// tail calls are mutually exclusive.
    #[cfg(feature = "jit")]
    const JIT_TAIL_CALLS: bool = false;
    /// Whether the instruction writes only trivial, uncounted values.
    /// Both bytecode promotion and native lowering use this fact.
    fn jit_plain(&self, insn: &Insn) -> bool {
        let _ = insn;
        false
    }
    /// With [`Lang::JIT_FACTS`]: the registers of `p` the language itself writes to, as it does
    /// when it enters an exception handler.
    #[cfg(feature = "jit")]
    fn jit_outside_writes(&self, p: &Proto<Self>) -> Vec<u8> {
        let _ = p;
        Vec::new()
    }
    /// The tables native code indexes inline (see [`TableSpec`]); `None` runs every table op
    /// through its helper.
    #[cfg(feature = "jit")]
    const JIT_TABLE: Option<TableSpec> = None;
    /// The globals of a function are such a table (with a `field`): where its handle is from the
    /// running closure. It may be null when the operation finds the globals another way.
    #[cfg(feature = "jit")]
    const JIT_GLOBAL_TABLE: Option<fn() -> i32> = None;
    /// Element access the language emits as IR (see [`ElemSpec`]); `None` leaves element ops
    /// to `JIT_TABLE` or their helpers.
    #[cfg(feature = "jit")]
    const JIT_ELEM: Option<ElemSpec> = None;
    /// Loops `IterNext` steps inline with [`Lang::JIT_ELEM`].
    #[cfg(feature = "jit")]
    const JIT_SEQUENCE: Option<super::jit::SequenceSpec<Self>> = None;
    /// How native code evaluates the instructions that copy the fields of an object.
    #[cfg(feature = "jit")]
    const JIT_COPY: Option<super::jit::CopySpec> = None;
    /// Code a call or helper runs may read the calling frame's registers (Python's `locals()`,
    /// `sys._getframe().f_locals`): native code writes the unboxed registers such code can see
    /// ([`Lang::jit_visible`]) back before it, not only the operands.
    #[cfg(feature = "jit")]
    const JIT_FRAME_VISIBLE: bool = false;
    /// With [`Lang::JIT_FRAME_VISIBLE`]: frame introspection reads registers `0..n` of `p` (a
    /// language's named locals; the default, every register). The others hold temporaries
    /// only the instructions themselves read.
    #[cfg(feature = "jit")]
    fn jit_visible(p: &Proto<Self>) -> usize {
        p.max_stack as usize
    }
    /// Native code runs the fast hook of a `GetField`, `SetField`, `Method`, `GetIndex`,
    /// `SetIndex` or `GetGlobal` it does not inline in a leaf first, with only the op's operands
    /// written back (fast hooks run no code), and its helper only when the hook declines: for
    /// languages whose helpers need every register written back ([`Lang::JIT_FRAME_VISIBLE`]).
    #[cfg(feature = "jit")]
    const JIT_FAST_HOOKS: bool = false;
    /// With [`Lang::JIT_FAST_HOOKS`]: so it does for `NewClosure`, as making a function runs no code of the
    /// language and needs nothing of the thread.
    #[cfg(feature = "jit")]
    const JIT_CLOSURE_LEAF: bool = Self::JIT_LATE.is_some();
    /// Field reads the language emits as IR from the site cache (see [`IcFieldSpec`]).
    #[cfg(feature = "jit")]
    const JIT_FIELD: Option<IcFieldSpec<Self::Ic>> = None;
    /// Like `JIT_SLOT_FIELD` for a language whose plain field can also be in
    /// a numeric record. The probe returns both paths after shared guards.
    #[cfg(feature = "jit")]
    const JIT_RECORD_FIELD: Option<super::jit::record::Field<Self::Ic>> = None;
    /// Optional dynamic key probe into a numeric record. Exact int/float
    /// loads and stores are emitted by the VM with the host's value tags.
    #[cfg(feature = "jit")]
    const JIT_RECORD_INDEX: Option<super::jit::record::Index> = None;
    /// Field reads and stores over memory the language finds from the site cache (see
    /// [`SlotSpec`]): reads tried after `JIT_TABLE` and `JIT_FIELD`, stores of any value over an
    /// existing field after `JIT_TABLE` and `FieldSet::num`.
    #[cfg(feature = "jit")]
    const JIT_SLOT_FIELD: Option<SlotSpec<Self::Ic>> = None;
    /// Optional AOT alternative to the compile-time field emitters. Uses
    /// the layout from [`Lang::JIT_SLOT_FIELD`] and a relocated cache
    /// address, so no pointer or shape from the compiler enters the image.
    #[cfg(feature = "jit")]
    const AOT_SLOT_FIELD: Option<super::jit::LiveSlotFn> = None;
    /// `GetGlobal` reads of memory the language finds from the site cache (see [`SlotSpec`];
    /// the emitter's `obj` is the running closure's upvalue array), tried before the fast-hook
    /// leaf.
    #[cfg(feature = "jit")]
    const JIT_SLOT_GLOBAL: Option<SlotSpec<Self::Ic>> = None;
    /// The closure native code calls directly for the value at the address (a function value
    /// of `JitSpec::call`'s tag), or null for "make the call through the interpreter's
    /// semantics": for languages whose closures sit at no fixed offset from the handle. It
    /// must agree with [`Lang::callee`]. `None` uses `CallSpec::closure`.
    #[cfg(feature = "jit")]
    const JIT_RESOLVE: Option<unsafe extern "C" fn(*const u8) -> *const u8> = None;
    /// The value the `GetGlobal` at `pc` of prototype `p` reads, for a callee native code runs
    /// in place (see `FrameLeaves::inline`) whose bound words ([`Lang::jit_bind`]) are at
    /// `words`: its word in the packed layout of [`Lang::JIT_FIELD`], borrowed, or the layout's
    /// hole when the read needs code. Arguments: the `*mut L`, `words`, `p`, `pc`.
    #[cfg(feature = "jit")]
    const JIT_LEAF_GLOBAL: Option<unsafe extern "C" fn(*mut u8, *const u64, *const u8, u32) -> u64> = None;
    /// Native code for the `GetGlobal` at `pc` of prototype `p`, specialized on what its cache
    /// holds now: what it reads, borrowed, a word in the packed layout of [`Lang::JIT_FIELD`],
    /// behind guards that branch to `miss`. Arguments: the builder, `p`, `pc`, the `*mut L`, and
    /// the bound words of a callee native code runs in place (as for [`Lang::JIT_LEAF_GLOBAL`]),
    /// `None` in a function's own body. `None`, emitting nothing, when the cache proves nothing.
    /// It may take the value the language held, with what keeps it added to the pins.
    #[cfg(feature = "jit")]
    const JIT_GLOBAL_GET: Option<super::jit::GlobalGetFn<Self>> = None;
    /// Where the `SetGlobal` at `pc` of prototype `p` stores, by what its cache holds now, behind
    /// guards that branch to `miss`. `None`, the rest of the block unused, when a store there
    /// takes more than replacing the value.
    #[cfg(feature = "jit")]
    const JIT_GLOBAL_SET: Option<super::jit::GlobalSetFn<Self>> = None;
    /// The source line that `p` starts at, for the log.
    fn first_line(p: &Proto<Self>) -> u32 {
        p.lines.first().map_or(0, |l| l.1)
    }
    /// Whether something reads which function runs, as a profile does: native code compiled now runs no
    /// loop of a callee in place, whose safepoints are the callee's.
    #[cfg(feature = "jit")]
    fn jit_apart(&self) -> bool {
        false
    }
    /// The state [`Lang::JitView`] is of, without what single instructions need. What it takes for given
    /// it asks of `given`, which the code keeps.
    #[cfg(feature = "jit")]
    fn jit_view(&mut self, given: std::sync::Arc<super::jit::Given<Self>>) -> Self::JitView {
        let _ = given;
        Self::JitView::default()
    }
    /// The same for the instructions of a function that is looked at now.
    #[cfg(feature = "jit")]
    fn jit_look_at(&mut self, given: std::sync::Arc<super::jit::Given<Self>>) -> Self::JitLook {
        let _ = given;
        Self::JitLook::default()
    }
    /// Whether what `look` has of `p` is still so as far as that shows in what the language itself keeps
    /// with the function: what is taken for given and the caches in [`Proto`] are as they were.
    #[cfg(feature = "jit")]
    fn jit_still(&self, look: &Self::JitLook, p: &Proto<Self>) -> bool {
        let _ = (look, p);
        true
    }
    /// `view` is of a unit that has the function `p`, in which `walk` found what the emitters need.
    #[cfg(feature = "jit")]
    fn jit_saw(&mut self, view: &mut Self::JitView, p: &Proto<Self>, walk: &std::sync::Arc<super::jit::Walk<Self>>) {
        let _ = (view, p, walk);
    }
    /// Add to `look` what the emitters need to know for the instruction `insn` at `pc` of `p`: one of
    /// the language, or a read or write of a global, of a field or of a captured cell. `object`: the
    /// object of the field or the cell, or the first argument of a [`Lang::jit_ext_words`], if code will be
    /// compiled to know it. What code will be compiled to know of what the instruction reads.
    #[cfg(feature = "jit")]
    fn jit_look(&mut self, look: &mut Self::JitLook, p: &Proto<Self>, pc: usize, insn: &Insn, object: Option<u64>) -> Option<super::jit::Known> {
        let _ = (look, p, pc, insn, object);
        None
    }
    /// The object that the extension instruction `insn` at `pc` of `p` makes by calling a function, with the
    /// word of that: `held` gives the words of the values that registers will be known to hold before it,
    /// and `by` is what all objects so far were made by ([`super::jit::ProtoJit::note_maker`]). What
    /// they inherit is looked for when the unit has every function ([`Lang::jit_looked`]).
    #[cfg(feature = "jit")]
    fn jit_look_new(
        &mut self,
        look: &mut Self::JitLook,
        (p, pc): (&Proto<Self>, usize),
        insn: &Insn,
        held: &dyn Fn(usize) -> Option<u64>,
        by: Option<&super::jit::Pin>,
    ) -> Option<(u64, super::jit::RecordMake<Self>)> {
        let _ = (look, p, pc, insn, held, by);
        None
    }
    /// What the extension instruction `insn` of `p` gives, in `R(A)`, for what the registers hold that it
    /// asks `held` for, by their words, when it only finds it and nobody is expected to change it.
    #[cfg(feature = "jit")]
    fn jit_look_gives(
        &mut self, look: &mut Self::JitLook, p: &Proto<Self>, insn: &Insn, held: &dyn Fn(usize) -> Option<u64>,
    ) -> Option<super::jit::Known> {
        let _ = (look, p, insn, held);
        None
    }
    /// The register that the extension instruction `insn` gives what its function fills an object for, or
    /// nil when it fills none.
    #[cfg(feature = "jit")]
    fn jit_fill_target(insn: &Insn) -> Option<usize> {
        let _ = insn;
        None
    }
    /// The next call is that of a function that fills an object for `target`
    /// ([`super::jit::RecordFill::call`], [`PassedCall::fills`]).
    #[cfg(feature = "jit")]
    fn jit_fills(&mut self, target: &Self::Value) {
        let _ = target;
    }
    /// `view` has got every function of the unit.
    #[cfg(feature = "jit")]
    fn jit_looked(&mut self, view: &mut Self::JitView) {
        let _ = view;
    }
    /// The memory of the variables whose address [`Lang::JIT_GLOBAL_GET`] and
    /// [`Lang::JIT_GLOBAL_SET`] give.
    #[cfg(feature = "jit")]
    const JIT_GLOBAL_CLASS: lumen_codegen::ir::AliasClass = lumen_codegen::ir::AliasClass::HEAP;
    /// What a `GetField` of constant `k` of a prototype reads from an object known while
    /// compiling, where the language expects that to stay.
    #[cfg(feature = "jit")]
    const JIT_STEADY_FIELD: Option<super::jit::SteadyFieldFn<Self>> = None;
    /// What a cell known while compiling holds, where the language expects that to stay.
    #[cfg(feature = "jit")]
    const JIT_STEADY_CELL: Option<super::jit::SteadyCellFn<Self>> = None;
    /// [`Lang::held_call`] of any value that has as much for a call.
    #[cfg(feature = "jit")]
    const JIT_HELD: Option<super::jit::HeldFn> = None;
    /// What the `GetField` at a pc of a prototype reads from every value of the one kind its site
    /// saw, where one object holds the fields of all of them (as the methods of texts) and the
    /// language expects that to stay.
    #[cfg(feature = "jit")]
    const JIT_KIND_FIELD: Option<super::jit::KindFieldFn<Self>> = None;
    /// What tells values apart for the reads of their fields.
    #[cfg(feature = "jit")]
    const JIT_SORT: Option<super::jit::SortSpec> = None;
    /// What the `GetField` at `pc` of the prototype that `look` is of gives, by the sorts of all the values it
    /// read from so far, when the language expects that to stay; else nothing.
    #[cfg(feature = "jit")]
    fn jit_sorts(look: &Self::JitLook, pc: usize) -> &[(u32, super::jit::Known)] {
        let _ = (look, pc);
        &[]
    }
    /// The value the `GetField` at `pc` of prototype `p` reads from the value at `obj` when its
    /// cache misses, in a callee native code runs in place (see `FrameLeaves::inline`): its word
    /// in the packed layout of [`Lang::JIT_FIELD`], borrowed, or the layout's hole when the read
    /// needs code. Arguments: the `*mut L`, `obj`, `p`, `pc` and the cells of the site's cache,
    /// which it may fill.
    #[cfg(feature = "jit")]
    const JIT_LEAF_FIELD: Option<unsafe extern "C" fn(*mut u8, *const u8, *const u8, u32, *const u8) -> u64> = None;
    /// What native code calls for an element where the emitters of [`Lang::JIT_ELEM`] miss (an
    /// index past the end, a hole).
    #[cfg(feature = "jit")]
    const JIT_LEAF_ELEM: Option<super::jit::ElemLeaf> = None;
    /// The number the nil value counts as where arithmetic and `<` get it in place of a number,
    /// if they take it.
    const NIL_NUM: Option<f64> = None;
    /// The interpreter records, per `GetIndex` / `GetField`, whether the values read were
    /// numbers; native code then keeps the result of a read that only produced numbers
    /// unboxed, behind a guard that exits to the interpreter (needs [`Lang::JIT`]).
    #[cfg(feature = "jit")]
    const KIND_FEEDBACK: bool = false;
    /// The registers whose values the extension instruction `insn` compares for equality: with
    /// [`Lang::KIND_FEEDBACK`] the interpreter records of these, too, whether they are numbers.
    #[cfg(feature = "jit")]
    #[inline(always)]
    fn compares(insn: &Insn) -> Option<(usize, usize)> {
        let _ = insn;
        None
    }
    /// Record the direction of core conditional jumps to improve native
    /// layout on warm code. Shared by all JIT languages by default, even
    /// without result-kind speculation. The table costs one byte per word
    /// after the first sample. A frontend can opt out to save that space.
    #[cfg(feature = "jit")]
    const BRANCH_FEEDBACK: bool = Self::JIT.is_some();
    /// The fast forms of the frame hooks native code calls at direct calls and returns (see
    /// [`FrameLeaves`]); `None` runs `frame_enter` / `frame_leave` through helpers.
    #[cfg(feature = "jit")]
    const JIT_FRAME: Option<FrameLeaves> = None;
    /// How native code makes calls that the language only hears of when something asks (needs
    /// [`Lang::JIT_FRAME`]); `None`: it is told of each.
    #[cfg(feature = "jit")]
    const JIT_LATE: Option<crate::bytecode::jit::LateFrames<Self>> = None;
    /// Count a call from the interpreter that can enter native code without
    /// announcing its frame ([`Lang::JIT_LATE`]). Decline without counting if
    /// the language needs the ordinary entry hook. Neither path may reenter.
    #[cfg(feature = "jit")]
    fn jit_count_call(&mut self) -> bool {
        Self::JIT_LATE.is_some_and(|late| (late.idle)(self))
    }
    /// How native code enters a function on words, in place of the registers of a frame (needs
    /// [`Lang::JIT_LATE`] and an encoding of eight bytes in [`Lang::JIT_FIELD`]); `None`: it never does.
    /// Frames of functions that an exception leaves before anything asked for them are not shown to
    /// [`Lang::throw_at`].
    #[cfg(feature = "jit")]
    const JIT_FUNCTION: Option<crate::bytecode::jit::FunctionSpec> = None;
    /// How native code makes cells and functions without a call; `None`: it never does.
    #[cfg(feature = "jit")]
    const JIT_MAKE: Option<crate::bytecode::jit::MakeSpec> = None;
    /// Until this is called with `None`, the running function is not the innermost one the language
    /// knows ([`Lang::JIT_LATE`]) but one of this prototype and first word of [`Lang::jit_bind`].
    #[cfg(feature = "jit")]
    #[inline]
    fn jit_unseen(&mut self, running: Option<(&Proto<Self>, u64)>) {
        let _ = running;
    }
    /// The first word of what [`Lang::jit_bind`] would give for the innermost frame's function.
    #[cfg(feature = "jit")]
    fn jit_scope(&self) -> u64 {
        0
    }
    /// A direct call site at `pc` of `caller` binds its cache to `callee` (a value
    /// [`Lang::callee`] resolved to a closure): the words `FrameLeaves::enter` gets for calls
    /// of it from this site.
    #[cfg(feature = "jit")]
    fn jit_bind(&mut self, callee: &Self::Value, caller: &Proto<Self>, pc: usize) -> [u64; CALL_WORDS] {
        let _ = (callee, caller, pc);
        [0; CALL_WORDS]
    }
    /// [`Lang::jit_bind`] for a `callee` whose closure shares its prototype with the one `words`
    /// were bound to at this site.
    #[inline]
    #[cfg(feature = "jit")]
    fn jit_rebind(&mut self, callee: &Self::Value, words: &mut [u64; CALL_WORDS], caller: &Proto<Self>, pc: usize) {
        *words = self.jit_bind(callee, caller, pc);
    }
    /// The address of a counter the language bumps whenever a value [`Lang::callee`] resolved
    /// to a closure may no longer do so (or to another one); null when that never happens.
    /// Call-site caches bound under an older count are rebound.
    #[cfg(feature = "jit")]
    fn jit_call_epoch(&self) -> *const u32 {
        std::ptr::null()
    }
    /// The language has natives that run without what an ordinary call sets up
    /// ([`Lang::native_leaf`]). This is independent of pure math feedback.
    const NATIVE_LEAVES: bool = false;

    /// Try a native that completes without reentering the VM, suspending,
    /// polling or moving the stack: its result, the first one if it has several,
    /// or what the call throws. The call is the instruction at the pc given with
    /// its prototype. The callee and its arguments are live, borrowed slots. The
    /// receiver is supplied for CALL_RECEIVER languages. Check the actual callee and all language entry
    /// conditions on every call. Return None without observable changes for
    /// ordinary dispatch, including on a pending GC or interrupt poll.
    fn native_leaf(
        &mut self,
        at: (&Proto<Self>, usize),
        callee: &Self::Value,
        receiver: Option<&Self::Value>,
        args: &[Self::Value],
    ) -> Option<Result<Self::Value, Self::Value>> {
        let _ = (at, callee, receiver, args);
        None
    }

    /// Natives have several results or none, and [`Lang::native_leaf_all`] gives them all.
    const LEAF_RESULTS: bool = false;

    /// [`Lang::native_leaf`] for a call that wants another number of results than one. When there is not
    /// exactly one, `many` is set and all of them are in `out`, which is empty before.
    fn native_leaf_all(
        &mut self,
        callee: &Self::Value,
        args: &[Self::Value],
        out: &mut Vec<Self::Value>,
        many: &mut bool,
    ) -> Option<Result<Self::Value, Self::Value>> {
        let _ = (callee, args, out, many);
        None
    }

    /// The language names element walks ([`Lang::each_call`]).
    const EACH: bool = false;
    /// The element walk a call of `f` runs, if `f` is one: called with one argument, it calls that
    /// argument as [`EachOp`] says. The answer depends only on `f`. Called for every call of a
    /// value that is no closure and no math function, so it must be quick to decline.
    fn each_call(&self, f: &Self::Value) -> Option<EachOp> {
        let _ = f;
        None
    }
    /// How a function can stand in for a call of the native `f`, which says what it does. The answer depends only on
    /// `f`. Called as seldom as [`Lang::word_call`].
    fn body_call(&self, f: &Self::Value) -> Option<BodyCall> {
        let _ = f;
        None
    }
    /// The words function a call of `f` with a fixed number of arguments runs, if `f` has one. The
    /// answer depends only on `f`; asked where [`Lang::each_call`] is.
    #[cfg(feature = "jit")]
    fn word_call(&self, f: &Self::Value) -> Option<super::jit::WordFn> {
        let _ = f;
        None
    }
    /// The language names natives with an entry on plain words ([`Lang::raw_entry`]).
    const RAW_ENTRIES: bool = false;
    /// Which value of the call window of `f` with `args` is the native it calls: 0 for `f`, 1 for the
    /// first argument, where `f` only says so. None where it calls no native.
    #[cfg(feature = "jit")]
    #[inline]
    fn native_called(&self, f: &Self::Value, args: &[Self::Value]) -> Option<usize> {
        let _ = args;
        matches!(Self::callee(f), super::Callee::Native).then_some(0)
    }
    /// The entry on plain words that native `f` has, if any. The answer depends only on `f`; asked
    /// where [`Lang::each_call`] is. Native code calls it with arguments that are values of its
    /// types as they are (an integer counts as the float it is, and, where floats are all the language
    /// has, a float as the integer it is), and makes the ordinary call with any others.
    #[cfg(feature = "jit")]
    fn raw_entry(&self, f: &Self::Value) -> Option<lumen_common::native::raw::RawEntry> {
        let _ = f;
        None
    }
    /// The exception for the `error` that the native of `call`, called on words, failed with. Its
    /// arguments are gone.
    #[cfg(feature = "jit")]
    fn raw_error(&mut self, th: &mut Thread<Self>, call: NativeCall, error: lumen_common::native::NativeError) -> Self::Value {
        let _ = (th, call, error);
        unreachable!("no native has a raw entry")
    }
    /// The value of integer `n` that the native of `call` returned as a word, one past the signed 64-bit
    /// integers, or, where floats are all the language has, past those that floats hold exactly.
    #[cfg(feature = "jit")]
    fn raw_wide(&mut self, th: &mut Thread<Self>, call: NativeCall, n: i128) -> Result<Self::Value, Self::Value> {
        let _ = (th, call, n);
        unreachable!("no native has a raw entry")
    }
    /// The tag of the value a native returns that returns nothing.
    const UNIT_TAG: u8 = 0;
    /// A byte that is set while [`Lang::raw_after`] has something to do.
    #[cfg(feature = "jit")]
    const RAW_FLAG: Option<fn() -> *const u8> = None;
    /// What the language does when a native returns, asked after a call on words when the byte of
    /// [`Lang::RAW_FLAG`] is set.
    #[cfg(feature = "jit")]
    fn raw_after(&mut self, th: &mut Thread<Self>) -> Result<(), Self::Value> {
        let _ = th;
        Ok(())
    }
    /// The number of elements an element walk visits ([`Lang::each_call`]): `len(fb, obj, miss)`,
    /// `obj` the address of the receiver, returns an `F64` below which [`ElemSpec::get`] reads
    /// every index; misses when the receiver is not such a list.
    #[cfg(feature = "jit")]
    const JIT_EACH: Option<for<'f> fn(&mut lumen_codegen::FunctionBuilder<'f>, lumen_codegen::Value, lumen_codegen::Block) -> lumen_codegen::Value> = None;

    /// How native code joins texts.
    #[cfg(feature = "jit")]
    const JIT_JOIN: Option<super::jit::JoinSpec> = None;

    /// How native code makes the list of a walk that returns one ([`EachOp::lists`]).
    #[cfg(feature = "jit")]
    const JIT_EACH_LIST: Option<super::jit::EachList> = None;

    /// Whether extension `insn` may suspend the thread, which goes on behind it when it is resumed.
    fn ext_suspends(insn: &Insn) -> bool {
        let _ = insn;
        false
    }

    /// Whether extension `insn` always raises: nothing runs behind it.
    fn ext_raises(insn: &Insn) -> bool {
        let _ = insn;
        false
    }

    /// Whether `v` is a view onto raw memory ([`ElemClass::View`]) or something else that is no
    /// ordinary list or object.
    #[cfg(feature = "jit")]
    fn jit_is_view(&self, v: &Self::Value) -> bool {
        let _ = v;
        false
    }

    /// Whether a store at `key` of the list `v` adds an element right behind its last one or where it
    /// has a hole ([`ElemSpec::append`]).
    #[cfg(feature = "jit")]
    fn jit_elem_grows(&self, v: &Self::Value, key: &Self::Value) -> bool {
        let _ = (v, key);
        false
    }

    /// The language names pure math functions ([`Lang::math_call`]).
    const MATH: bool = false;
    /// The pure math function a call of `f` with `args` runs. The answer depends only on `f`, and
    /// on the argument [`MathCall::at`] names, for as long as those values live. Called for every
    /// call of a value that is no closure, so it must be quick to decline.
    fn math_call(&self, f: &Self::Value, args: &[Self::Value]) -> Option<MathCall> {
        let _ = (f, args);
        None
    }
    /// The interpreter records the closure each call instruction entered; native code runs a
    /// short straight-line callee in place of such a call (needs [`Lang::JIT_FRAME`] with
    /// `FrameLeaves::inline` and [`Lang::jit_entry_reg`]).
    #[cfg(feature = "jit")]
    const CALL_FEEDBACK: bool = false;
    /// The container an element access (`GetIndex` / `SetIndex`) found in `v`, sampled while
    /// interpreting so native code emits only the [`ElemSpec`] paths a site needs.
    #[cfg(feature = "jit")]
    fn jit_elem_class(&self, v: &Self::Value) -> ElemClass {
        let _ = v;
        ElemClass::Ordinary
    }
    /// What register `r` of `p` holds when a call with `nargs` arguments enters it (for a
    /// callee run in place of its call).
    #[cfg(feature = "jit")]
    fn jit_entry_reg(p: &Proto<Self>, r: usize, nargs: usize) -> EntryReg {
        let _ = (p, r, nargs);
        EntryReg::Unknown
    }
    /// The list of so many values that register `r` of `p` holds at entry ([`EntryReg::List`]). A call
    /// makes a new one.
    #[cfg(feature = "jit")]
    fn jit_entry_list(p: &Proto<Self>, r: usize, count: usize) -> Option<std::sync::Arc<dyn super::jit::RecordKind>> {
        let _ = (p, r, count);
        None
    }
    /// Whether and when prototypes compile; read at frame entries, so keep it cheap.
    #[inline(always)]
    #[cfg(feature = "jit")]
    fn jit_mode(&self) -> JitMode {
        JitMode::from_env()
    }
    /// The registers `(first, count)` extension instruction `insn` gives new values, all of them
    /// whenever the next instruction runs; `None` (the default): it can leave one as it was.
    #[cfg(feature = "jit")]
    fn jit_ext_sets(insn: &Insn) -> Option<(u8, u8)> {
        let _ = insn;
        None
    }
    /// The registers extension instruction `insn` of `p` reads, as up to two `(first, count)`
    /// ranges; `None` (the default): every register. Native code takes registers outside them
    /// as dead at the instruction.
    #[cfg(feature = "jit")]
    fn jit_ext_reads(p: &Proto<Self>, insn: &Insn) -> Option<[(u8, u8); 2]> {
        let _ = (p, insn);
        None
    }
    /// The memory of the language's own (the alias classes of its `JitSpec` accesses) that the
    /// leaf of extension instruction `insn` ([`super::jit::ExtLeaf`]) may write besides the op's
    /// registers; `None` (the default): any memory.
    #[cfg(feature = "jit")]
    fn jit_leaf_writes(insn: &Insn) -> Option<&'static [lumen_codegen::ir::AliasClass]> {
        let _ = insn;
        None
    }
    /// A call also reads the register below its function (a receiver the language passes there), and
    /// may leave nil in it.
    const CALL_RECEIVER: bool = false;
    /// Describe a memory operation only when tag and header checks suffice
    /// to guarantee valid access, trivial scalar tags and no write barrier.
    fn jit_memory(_insn: &Insn) -> Option<super::MemoryOp> {
        None
    }
    /// The variable an extension instruction copies to or from its `A`, when its address never
    /// changes. Asked once per compile.
    #[cfg(feature = "jit")]
    fn jit_slot(&self, _insn: &Insn) -> Option<super::jit::FixedSlot> {
        None
    }
    /// A nonthrowing extension that transfers one owner into language state
    /// immediately before returning an interior pointer. The JIT may elide the
    /// callee frame only when the pointer derives from this same argument.
    #[cfg(feature = "jit")]
    fn jit_pin_operand(_insn: &Insn) -> Option<u8> {
        None
    }
    /// Perform the transfer identified by `jit_pin_operand` before dropping the
    /// argument. Must not re-enter the VM, collect, or modify the register file.
    #[cfg(feature = "jit")]
    fn jit_transfer_pin(&mut self, _owner: &Self::Value) {
        unreachable!("jit_pin_operand requires a transfer implementation")
    }
    /// Return the destination of a fall-through extension consuming the pins
    /// handed off by a returning method. Only usable with jit_can_adopt_pin.
    #[cfg(feature = "jit")]
    fn jit_adopt_dst(_insn: &Insn) -> Option<u8> {
        None
    }
    /// True if transferring this single owner followed by adoption is exactly
    /// a move into the destination, without throwing or other observable effects.
    /// Must be false if there are already pending pins.
    #[cfg(feature = "jit")]
    fn jit_can_adopt_pin(&self, _owner: &Self::Value) -> bool {
        false
    }
    /// A boxed scalar operation that can replace an extension leaf when
    /// operand tags match. Other inputs still reach the original leaf.
    #[cfg(feature = "jit")]
    fn jit_scalar(_insn: &Insn) -> Option<super::jit::ScalarOp> {
        None
    }
    /// The key that every state in the field cache of `insn`, an [`ExtJit::Own`], is for: its tag and
    /// its payload word. The key lives as long as `p`.
    #[cfg(feature = "jit")]
    fn jit_own_key(p: &Proto<Self>, insn: &Insn) -> Option<(u8, usize)> {
        let _ = (p, insn);
        None
    }
    /// How native code runs extension instruction `insn`; the default exits to the
    /// interpreter at its pc.
    #[cfg(feature = "jit")]
    fn jit_ext(insn: &Insn) -> ExtJit {
        let _ = insn;
        ExtJit::Deopt
    }
    /// The object extension instruction `insn` at `pc` of `p` makes, when all it does is make one of
    /// values it has, or did so far (see [`super::jit::RecordMake`]). `by` is what all of them were made
    /// by ([`super::jit::ProtoJit::note_maker`]). A compile thread asks: only what never changes may be
    /// read of it.
    #[cfg(feature = "jit")]
    fn jit_record(p: &Proto<Self>, pc: usize, insn: &Insn, by: Option<&super::jit::Pin>) -> Option<super::jit::RecordMake<Self>> {
        let _ = (p, pc, insn, by);
        None
    }
    /// The leaf of a [`Lang::jit_record`] that can take its dead inputs in field order.
    #[cfg(feature = "jit")]
    fn jit_moving_leaf(_insn: &Insn) -> Option<super::jit::MovingLeaf> {
        None
    }
    /// What gives the length of a value as [`Lang::len_fast`] does, on words.
    #[cfg(feature = "jit")]
    const JIT_LEN: Option<super::jit::WordFn> = None;
    /// What extension instruction `insn` calls, when that works on words.
    #[cfg(feature = "jit")]
    fn jit_ext_words(insn: &Insn) -> Option<super::jit::ExtWords> {
        let _ = insn;
        None
    }
    /// What extension instruction `insn` does, when it has a value make an object.
    #[cfg(feature = "jit")]
    fn jit_ext_maker(insn: &Insn) -> Option<super::jit::ExtMaker> {
        let _ = insn;
        None
    }
    /// The words function that makes what the native `f` does in such an instruction, `f` being its receiver,
    /// if there is one. The answer depends only on `f`.
    #[cfg(feature = "jit")]
    fn word_make(&self, f: &Self::Value) -> Option<super::jit::WordFn> {
        let _ = f;
        None
    }
    /// Allow a run of non-branching `Call` or `Leaf` extensions to share a
    /// native helper. [`Lang::ext_fast_for`] followed on decline by [`Lang::ext`]
    /// must implement the same operation as the JIT lowering, including all
    /// reads, writes and exceptions. No fast path is required for a slow op.
    #[cfg(feature = "jit")]
    fn jit_ext_fast(_insn: &Insn) -> bool {
        false
    }
    /// Whether the slow paths of core op `op` run as helper calls from native code (the
    /// default) or exit to the interpreter.
    #[cfg(feature = "jit")]
    fn jit_helper(op: Op) -> bool {
        let _ = op;
        true
    }
}
